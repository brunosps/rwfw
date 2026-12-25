//! `POST /auth/guest/{token}/again`: a new link for a guest whose link was used or is late (R34). It
//! goes to the email of the grant, never to one typed here.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::i18n::Locale;
use rwfw_core::view::View;
use serde_json::json;

use crate::config::GuestsOn;
use crate::forms::GuestAgainInput;
use crate::guests;
use crate::limits::GuestAsked;
use crate::pages::{self, Asked};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::post(post).layer(axum::middleware::from_fn(pages::token_page))
}

#[allow(clippy::too_many_arguments)]
async fn post(
    _on: GuestsOn,
    _counted: GuestAsked,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    asked: Asked,
    v: View,
    locale: Locale,
    _input: GuestAgainInput,
) -> Result<Response, AppError> {
    let Some(link) = guests::of_token(&state, &raw).await? else {
        if asked.json {
            return Ok(pages::error(StatusCode::NOT_FOUND, "invalid_token"));
        }
        return Ok(pages::page(
            StatusCode::NOT_FOUND,
            v,
            "auth/guest_open",
            json!({ "shown": "invalid" }),
        ));
    };
    let page = asked
        .path
        .strip_suffix("/again")
        .unwrap_or(&asked.path)
        .to_string();
    pages::guest_link_sent(
        &state,
        &link.grant,
        asked.json,
        &locale,
        Redirect::to(&page),
    )
    .await
}
