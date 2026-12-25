//! `POST /auth/guest/leave`: a guest leaves this browser (R34). The grant stays: a new link opens it
//! again.

use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::RedirectExt;
use rwfw_macros::route;
use serde_json::json;

use crate::config::GuestsOn;
use crate::forms::GuestLeaveInput;
use crate::guests;
use crate::pages::{self, Asked};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::post(post)
}

async fn post(
    _on: GuestsOn,
    State(state): State<AppState>,
    headers: HeaderMap,
    asked: Asked,
    locale: Locale,
    _input: GuestLeaveInput,
) -> Response {
    let mut response = if asked.json {
        pages::json(StatusCode::OK, json!({ "status": "left" }))
    } else {
        Redirect::to(&route!("/auth/guest"))
            .with_info(locale.t(i18n::key!("auth.flash.guest_left")))
    };
    guests::leave(&state, &headers, &mut response).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
