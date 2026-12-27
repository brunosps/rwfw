//! `/auth/blocked`: what a person with a blocked account sees, once they proved who they are. Their
//! session exists and opens nothing else (`rwfw_core::auth::HalfSession`).

use axum::Extension;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::{HalfSession, Owes};
use rwfw_core::view::View;
use serde_json::json;

use crate::pages;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
}

async fn get(half: Option<Extension<HalfSession>>, v: View) -> Response {
    match half.filter(|half| half.owes == Owes::Blocked) {
        Some(_) => v.render("auth/blocked", json!({})),
        None => Redirect::to(pages::HOME).into_response(),
    }
}
