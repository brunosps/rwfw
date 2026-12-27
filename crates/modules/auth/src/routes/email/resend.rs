//! `POST /auth/email/resend`: "Send me a link" of the confirmation. Signed in, the email is the
//! session's, never a field's; without a session (the page `/auth/email/sent`), it is the
//! field's. The answer is the same with and without an account.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::RedirectExt;
use rwfw_macros::route;
use serde_json::json;
use std::collections::HashMap;

use crate::config::ConfirmationOn;
use crate::forms::ResendInput;
use crate::jobs::{LinkRequest, Request};
use crate::limits::{self, Attempts};
use crate::pages::{self, Asked, Confirming};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::post(post)
}

async fn post(
    _on: ConfirmationOn,
    State(state): State<AppState>,
    ip: ClientIp,
    Confirming(session): Confirming,
    asked: Asked,
    locale: Locale,
    input: ResendInput,
) -> Result<Response, AppError> {
    let email = match (session.user(), input.email) {
        (Some(user), _) => user.email.clone(),
        (None, Some(email)) => email,
        (None, None) => {
            return Err(AppError::Validation(HashMap::from([(
                "email".to_string(),
                vec![i18n::key!("auth.errors.email_required").to_string()],
            )])));
        }
    };
    if let Err(refused) =
        limits::by_ip(&state, &ip, limits::RESEND_IP, Attempts::Resend, "email").await
    {
        return Ok(refused);
    }
    if let Err(refused) =
        limits::by_email(&state, &email, limits::RESEND_EMAIL, Attempts::Resend, "email").await
    {
        return Ok(refused);
    }
    let request = LinkRequest::new(&state.config, Request::EmailConfirmation { email });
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
    let back = if session.user().is_some() {
        route!("/auth/email/pending")
    } else {
        route!("/auth/email/sent")
    };
    Ok(Redirect::to(&back).with_success(locale.t(i18n::key!("auth.flash.confirmation_resent"))))
}
