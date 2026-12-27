//! `/auth/confirm`: a person already signed in says again that it is them, before a sensitive action
//! (`rwfw_core::auth::Confirmed`), with what the account has: the code of its second factor, its
//! password, or a new sign-in.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::flash::local_path;
use rwfw_core::view::View;
use rwfw_macros::route;
use serde_json::json;
use std::collections::HashMap;

use crate::accounts::{self, Account};
use crate::config::AuthConfig;
use crate::forms::ConfirmAgainInput;
use crate::pages::{self, Asked, Person};
use crate::second_factor;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
}

/// What the page asks.
enum Asks {
    Code,
    Password { account: Account, hash: String },
    /// Only a link or a provider lets the person in: they sign in again.
    SignIn,
}

impl Asks {
    fn name(&self) -> &'static str {
        match self {
            Asks::Code => "code",
            Asks::Password { .. } => "password",
            Asks::SignIn => "sign_in",
        }
    }
}

async fn asks(state: &AppState, person: &Person) -> Result<Asks, AppError> {
    let db_error = |error: sea_orm::DbErr| AppError::Internal(error.into());
    if second_factor::is_on(&state.db, person.user.id)
        .await
        .map_err(db_error)?
    {
        return Ok(Asks::Code);
    }
    let account = accounts::load(&state.db, person.user.id)
        .await
        .map_err(db_error)?;
    let password_login = AuthConfig::from_state(state).password_login;
    Ok(match account {
        Some(account) if password_login => match account.password_hash.clone() {
            Some(hash) => Asks::Password { account, hash },
            None => Asks::SignIn,
        },
        _ => Asks::SignIn,
    })
}

async fn get(
    State(state): State<AppState>,
    person: Person,
    asked: Asked,
    Query(query): Query<HashMap<String, String>>,
    v: View,
) -> Result<Response, AppError> {
    let asks = asks(&state, &person).await?.name();
    if asked.json {
        return Ok(pages::json(StatusCode::OK, json!({ "asks": asks })));
    }
    Ok(v.render(
        "auth/confirm",
        json!({
            "asks": asks,
            "email": person.user.email,
            "recovery": query.contains_key("recovery"),
            "return_to": query.get("return_to").and_then(|page| local_path(page)),
        }),
    ))
}

async fn post(
    State(state): State<AppState>,
    person: Person,
    asked: Asked,
    ip: ClientIp,
    input: ConfirmAgainInput,
) -> Result<Response, AppError> {
    let return_to = input.return_to.as_deref().and_then(local_path);
    let checked = match asks(&state, &person).await? {
        Asks::Code => {
            let typed = input.one_time_code.as_deref().unwrap_or_default();
            second_factor::check(&state, &ip, person.user.id, typed).await?
        }
        Asks::Password { account, hash } => {
            let typed = input.password.as_deref();
            pages::check_password(&state, &ip, &account.email, typed, &hash, asked.json).await?
        }
        Asks::SignIn => {
            crate::entry::end_session(&state, &person.token).await;
            let mut response = match (asked.json, return_to.as_deref()) {
                (true, _) => pages::error(StatusCode::UNAUTHORIZED, "sign_in_again"),
                (false, Some(page)) => {
                    Redirect::to(&route!("/auth/login", return_to = page)).into_response()
                }
                (false, None) => Redirect::to(&route!("/auth/login")).into_response(),
            };
            let gone = rwfw_core::auth::expired_session_cookie();
            rwfw_core::auth::append_set_cookie(&mut response, gone);
            return Ok(response);
        }
    };
    if let Err(refused) = checked {
        return Ok(refused);
    }
    // A new password, or a sign-out, took the session out meanwhile.
    let session = rwfw_core::auth::confirm_session(&state.db, &person.token)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    let Some(session) = session else {
        return Ok(pages::sign_in_first(asked.json));
    };
    let response = match asked.json {
        true => pages::json(StatusCode::OK, json!({ "status": "confirmed" })),
        false => Redirect::to(return_to.as_deref().unwrap_or(pages::HOME)).into_response(),
    };
    Ok(pages::signed_in(&state, response, &session))
}
