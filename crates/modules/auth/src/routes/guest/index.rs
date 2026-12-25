//! `/auth/guest`: where a guest without a live access lands (R34). It says to open the link of the
//! email, and has the way to the login for whoever has an account. A browser whose access ended may
//! ask for a new link here: the cookie knows whose it was.

use axum::extract::{Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::authz::Grant;
use rwfw_core::error::AppError;
use rwfw_core::i18n::Locale;
use rwfw_core::view::View;
use rwfw_macros::route;
use serde_json::{Value, json};
use std::collections::HashMap;

use crate::config::GuestsOn;
use crate::forms::GuestGrantInput;
use crate::guests;
use crate::limits::GuestAsked;
use crate::links::plain;
use crate::pages::{self, Asked};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

fn shown(grants: &[Grant]) -> Vec<Value> {
    grants
        .iter()
        .map(|grant| json!({ "id": grant.id, "title": plain(&grant.title), "opens": grant.opens }))
        .collect()
}

/// GET: what this browser opened, what ended, and where to go. `return_to` goes on to the login.
async fn get(
    _on: GuestsOn,
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    asked: Asked,
    v: View,
) -> Result<Response, AppError> {
    let opened = guests::of_browser(&state, &headers).await?;
    let email = opened
        .live
        .iter()
        .chain(&opened.expired)
        .map(|grant| grant.email.clone())
        .next();
    let page = json!({
        "email": email,
        "live": shown(&opened.live),
        "expired": shown(&opened.expired),
        "return_to": query
            .get("return_to")
            .and_then(|value| rwfw_core::flash::local_path(value)),
    });
    let mut response = if asked.json {
        pages::json(StatusCode::OK, page)
    } else {
        v.render("auth/guest", page).into_response()
    };
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(response)
}

/// POST: a new link for one of the grants of this browser's cookie.
async fn post(
    _on: GuestsOn,
    _counted: GuestAsked,
    State(state): State<AppState>,
    headers: HeaderMap,
    asked: Asked,
    locale: Locale,
    input: GuestGrantInput,
) -> Result<Response, AppError> {
    let opened = guests::of_browser(&state, &headers).await?;
    let page = Redirect::to(&route!("/auth/guest"));
    let grant = opened
        .expired
        .iter()
        .chain(&opened.live)
        .find(|grant| grant.id == input.grant);
    match grant {
        Some(grant) => pages::guest_link_sent(&state, grant, asked.json, &locale, page).await,
        None if asked.json => Ok(pages::error(StatusCode::NOT_FOUND, "not_found")),
        None => Ok(page.into_response()),
    }
}
