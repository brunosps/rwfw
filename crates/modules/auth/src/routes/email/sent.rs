//! `GET /auth/email/sent`: after a sign-up with the confirmation on. The flash says where the
//! link went; the page asks for another one by email.

use axum::response::Response;
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::view::View;
use serde_json::json;

use crate::config::ConfirmationOn;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(_on: ConfirmationOn, v: View) -> Response {
    v.render("auth/email/sent", json!({}))
}
