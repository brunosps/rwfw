//! `/auth/second-factor/setup`: turn the second factor on. The page proposes a secret, which stays
//! in an encrypted cookie of this person and this session, and only a code of it turns it on.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::flash::local_path;
use rwfw_core::view::View;
use rwfw_macros::route;
use serde_json::json;
use std::collections::HashMap;

use crate::config::AuthConfig;
use crate::forms::CodeInput;
use crate::pages::{self, Asked, Person};
use crate::second_factor::{self, totp::Secret};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
}

/// The cookie of the secret the page proposes, and how long it waits.
const COOKIE: &str = "rwfw_second_factor";
const COOKIE_SECS: u32 = 30 * 60;

fn cookie(state: &AppState, value: &str, seconds: u32) -> String {
    let secure = if state.config.is_development() {
        ""
    } else {
        "; Secure"
    };
    format!(
        "{COOKIE}={value}; Path=/auth/second-factor; HttpOnly; SameSite=Lax; Max-Age={seconds}{secure}"
    )
}

/// The secret this browser was shown, for this person in this session.
fn proposed(state: &AppState, headers: &HeaderMap, person: &Person) -> Option<Secret> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .filter(|(name, _)| *name == COOKIE)
        .find_map(|(_, sealed)| {
            second_factor::open_proposal(state, person.user.id, &person.token, sealed)
        })
}

/// Why this person does not set one up here, as the answer.
async fn stopped(
    state: &AppState,
    person: &Person,
    asked: &Asked,
    return_to: Option<&str>,
) -> Result<Option<Response>, AppError> {
    let rules = state.second_factor();
    if !rules.enabled() {
        return Ok(Some(AppError::NotFound("second factor".into()).into_response()));
    }
    let on = second_factor::is_on(&state.db, person.user.id)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    let (code, page) = if on {
        ("second_factor_on", route!("/auth/second-factor"))
    } else if AuthConfig::from_state(state).confirmation_on() && !person.user.email_verified {
        // Someone else's address would lock its owner out of the account for good.
        ("email_not_confirmed", route!("/auth/email/pending"))
    } else if !person.user.confirmed_within(rules.confirm_ttl()) {
        let here = match return_to {
            Some(page) => route!("/auth/second-factor/setup", return_to = page),
            None => route!("/auth/second-factor/setup"),
        };
        (
            "confirmation_required",
            route!("/auth/confirm", return_to = here.as_str()),
        )
    } else {
        return Ok(None);
    };
    Ok(Some(match asked.json {
        true => pages::error(StatusCode::FORBIDDEN, code),
        false => Redirect::to(&page).into_response(),
    }))
}

async fn get(
    State(state): State<AppState>,
    person: Person,
    asked: Asked,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    v: View,
) -> Result<Response, AppError> {
    let return_to = query.get("return_to").and_then(|page| local_path(page));
    if let Some(answer) = stopped(&state, &person, &asked, return_to.as_deref()).await? {
        return Ok(answer);
    }
    let (secret, new) = match proposed(&state, &headers, &person) {
        Some(secret) => (secret, false),
        None => (Secret::generate(), true),
    };
    let issuer = AuthConfig::from_state(&state)
        .second_factor
        .issuer
        .clone()
        .unwrap_or_else(|| state.config.app_title());
    let uri = secret.uri(&issuer, &person.user.email);
    let (side, path) = second_factor::qr(&uri)?;
    let context = json!({
        "uri": uri,
        // In groups of four, to type.
        "secret": secret
            .reveal()
            .as_bytes()
            .chunks(4)
            .map(String::from_utf8_lossy)
            .collect::<Vec<_>>()
            .join(" "),
        "qr": { "side": side, "path": path },
        "required": state.second_factor().obliges(&person.user.roles),
        "return_to": return_to,
    });
    let mut response = match asked.json {
        true => pages::json(StatusCode::OK, context),
        false => v.render("auth/second_factor/setup", context),
    };
    if new {
        let sealed = second_factor::seal_proposal(&state, person.user.id, &person.token, &secret)?;
        rwfw_core::auth::append_set_cookie(&mut response, cookie(&state, &sealed, COOKIE_SECS));
    }
    Ok(response)
}

async fn post(
    State(state): State<AppState>,
    person: Person,
    asked: Asked,
    headers: HeaderMap,
    v: View,
    input: CodeInput,
) -> Result<Response, AppError> {
    let return_to = input.return_to.as_deref().and_then(local_path);
    if let Some(answer) = stopped(&state, &person, &asked, return_to.as_deref()).await? {
        return Ok(answer);
    }
    let again = || Redirect::to(&route!("/auth/second-factor/setup")).into_response();
    // Half an hour went by: the page proposes another.
    let Some(secret) = proposed(&state, &headers, &person) else {
        return Ok(match asked.json {
            true => pages::error(StatusCode::CONFLICT, "setup_expired"),
            false => again(),
        });
    };
    let Some(step) = secret.check(&input.one_time_code, rwfw_core::clock::now()) else {
        return Err(second_factor::wrong_code());
    };
    let codes = second_factor::turn_on(&state, person.user.id, &person.token, &secret, step).await?;
    let Some((codes, session)) = codes else {
        return Ok(match asked.json {
            true => pages::error(StatusCode::CONFLICT, "second_factor_on"),
            false => again(),
        });
    };
    let response = pages::recovery_codes(v, asked.json, &codes, return_to.as_deref());
    let mut response = pages::signed_in(&state, response, &session);
    rwfw_core::auth::append_set_cookie(&mut response, cookie(&state, "", 0));
    Ok(response)
}
