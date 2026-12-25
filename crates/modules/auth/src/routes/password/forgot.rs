//! `/auth/password/forgot`: "Forgot your password?" (`auth.password_reset`). The request answers
//! the same with and without an account; the worker sends the link (`auth.link_request`).

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::{RedirectExt, View};
use rwfw_macros::route;
use serde_json::json;
use std::collections::HashMap;

use crate::config::{AuthConfig, PasswordResetOn};
use crate::forms::ForgotPasswordInput;
use crate::jobs::{LinkRequest, Request};
use crate::limits::{self, Attempts};
use crate::pages::{self, Asked};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

/// GET: the form, with the email typed on the login page.
async fn get(
    _on: PasswordResetOn,
    Query(query): Query<HashMap<String, String>>,
    v: View,
) -> Response {
    let email = query.get("email").cloned().unwrap_or_default();
    v.render("auth/password/forgot", json!({ "email": email }))
}

/// POST: count by address and by the email typed, with or without an account, enqueue the
/// request, and answer "If an account uses this email, we sent a link". JSON: 202.
async fn post(
    _on: PasswordResetOn,
    State(state): State<AppState>,
    ip: ClientIp,
    asked: Asked,
    locale: Locale,
    input: ForgotPasswordInput,
) -> Result<Response, AppError> {
    if let Err(refused) =
        limits::by_ip(&state, &ip, limits::FORGOT_IP, Attempts::Reset, "email").await
    {
        return Ok(refused);
    }
    if let Err(refused) = limits::by_email(
        &state,
        &input.email,
        limits::FORGOT_EMAIL,
        Attempts::Reset,
        "email",
    )
    .await
    {
        return Ok(refused);
    }
    let config = AuthConfig::from_state(&state);
    let request = LinkRequest::new(
        &state.config,
        Request::PasswordReset {
            email: input.email,
            support: false,
        },
    );
    state
        .jobs
        .enqueue(request)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    if asked.json {
        return Ok(pages::json(
            StatusCode::ACCEPTED,
            json!({ "status": "accepted" }),
        ));
    }
    let works_for = crate::mail::works_for_in(&locale, config.password_reset_ttl as i64).text;
    Ok(
        Redirect::to(&route!("/auth/password/forgot")).with_success(locale.t_with(
            i18n::key!("auth.flash.reset_sent"),
            &[("works_for", &works_for)],
        )),
    )
}
