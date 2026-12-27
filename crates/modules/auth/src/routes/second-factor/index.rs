//! `/auth/second-factor`: what the account has, and with a code, turn it off or make new recovery
//! codes. To change the phone, a person turns it off and on again.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::{RedirectExt, View};
use rwfw_macros::route;
use serde_json::json;
use std::collections::HashMap;

use crate::forms::SecondFactorInput;
use crate::pages::{self, Asked, Person};
use crate::second_factor;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
}

fn db_error(error: sea_orm::DbErr) -> AppError {
    AppError::Internal(error.into())
}

async fn get(
    State(state): State<AppState>,
    person: Person,
    asked: Asked,
    Query(query): Query<HashMap<String, String>>,
    v: View,
) -> Result<Response, AppError> {
    let on = second_factor::is_on(&state.db, person.user.id)
        .await
        .map_err(db_error)?;
    let rules = state.second_factor();
    if !on && !rules.enabled() {
        return Err(AppError::NotFound("second factor".into()));
    }
    let codes_left = second_factor::recovery_left(&state.db, person.user.id)
        .await
        .map_err(db_error)?;
    let context = json!({
        "on": on,
        "codes_left": codes_left,
        "required": rules.obliges(&person.user.roles),
        "recovery": query.contains_key("recovery"),
    });
    Ok(match asked.json {
        true => pages::json(StatusCode::OK, context),
        false => v.render("auth/second_factor/index", context),
    })
}

async fn post(
    State(state): State<AppState>,
    person: Person,
    asked: Asked,
    ip: ClientIp,
    locale: Locale,
    v: View,
    input: SecondFactorInput,
) -> Result<Response, AppError> {
    let user_id = person.user.id;
    let off = match input.action.as_str() {
        "off" => true,
        "codes" => false,
        _ => return Err(AppError::BadRequest("unknown_action".into())),
    };
    if let Err(refused) = second_factor::check(&state, &ip, user_id, &input.one_time_code).await? {
        return Ok(refused);
    }
    // The session, or the second factor, went away meanwhile: the page says how it is now.
    let gone = || match asked.json {
        true => pages::error(StatusCode::CONFLICT, "account_changed"),
        false => Redirect::to(&route!("/auth/second-factor")).into_response(),
    };
    if !off {
        return Ok(match second_factor::new_codes(&state, user_id).await? {
            Some(codes) => pages::recovery_codes(v, asked.json, &codes, None),
            None => gone(),
        });
    }
    let Some(session) = second_factor::turn_off(&state, user_id, &person.token).await? else {
        return Ok(gone());
    };
    let response = match asked.json {
        true => pages::json(StatusCode::OK, json!({ "status": "off" })),
        false => Redirect::to(&route!("/auth/second-factor"))
            .with_success(locale.t(i18n::key!("auth.flash.second_factor_off"))),
    };
    Ok(pages::signed_in(&state, response, &session))
}
