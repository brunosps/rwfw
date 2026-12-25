//! `/auth/link`: "Send me a link to sign in" (`auth.login_link`). The request answers the same with
//! and without an account; the worker decides and sends the link (`auth.link_request`).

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

use crate::config::{AuthConfig, LoginLinkOn};
use crate::forms::LoginLinkRequestInput;
use crate::jobs::{LinkRequest, Request};
use crate::limits::{self, Attempts};
use crate::pages::{self, Asked};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

/// GET: the form, with the `email` and the `return_to` of the query.
async fn get(_on: LoginLinkOn, Query(query): Query<HashMap<String, String>>, v: View) -> Response {
    let email = query.get("email").cloned().unwrap_or_default();
    let return_to = query
        .get("return_to")
        .and_then(|value| rwfw_core::flash::local_path(value));
    v.render(
        "auth/link",
        json!({ "email": email, "return_to": return_to }),
    )
}

/// POST: count by address, and by the email typed with the address, with or without an account;
/// enqueue the request; and answer one text, whatever the worker finds. JSON: 202.
async fn post(
    _on: LoginLinkOn,
    State(state): State<AppState>,
    ip: ClientIp,
    asked: Asked,
    locale: Locale,
    input: LoginLinkRequestInput,
) -> Result<Response, AppError> {
    if let Err(refused) = limits::by_ip(&state, &ip, limits::LINK_IP, Attempts::Link, "email").await
    {
        return Ok(refused);
    }
    if let Err(refused) = limits::by_email_ip(
        &state,
        &input.email,
        &ip,
        limits::LINK_EMAIL_IP,
        Attempts::Link,
        "email",
    )
    .await
    {
        return Ok(refused);
    }
    let config = AuthConfig::from_state(&state);
    let return_to = input
        .return_to
        .as_deref()
        .and_then(rwfw_core::flash::local_path);
    let request = LinkRequest::new(
        &state.config,
        Request::Login {
            email: input.email,
            return_to,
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
    let works_for = crate::mail::works_for_in(&locale, config.login_link_ttl as i64).text;
    Ok(
        Redirect::to(&route!("/auth/link")).with_success(locale.t_with(
            i18n::key!("auth.flash.login_link_sent"),
            &[("works_for", &works_for)],
        )),
    )
}
