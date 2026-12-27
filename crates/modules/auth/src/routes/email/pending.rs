//! `GET /auth/email/pending`: where a user without a confirmed email lands in `required`, and
//! `Verified` in `optional`. It never sends anything: the prefetch of a link would.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use serde_json::json;

use crate::accounts;
use crate::config::ConfirmationOn;
use crate::pages::{self, Asked, Confirming};
use crate::tokens::{self, Purpose};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
}

async fn get(
    _on: ConfirmationOn,
    State(state): State<AppState>,
    Confirming(session): Confirming,
    asked: Asked,
    v: View,
) -> Result<Response, AppError> {
    let Some(user) = session.user() else {
        return Ok(pages::sign_in_first(asked.json));
    };
    let internal = |error: sea_orm::DbErr| AppError::Internal(error.into());
    let account = accounts::load(&state.db, user.id)
        .await
        .map_err(internal)?
        .ok_or_else(|| AppError::NotFound("account".into()))?;
    let link_sent = tokens::has_live(&state.db, account.id, Purpose::EmailConfirmation)
        .await
        .map_err(internal)?;
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({
                "email": account.email,
                "confirmed": account.verified,
                "link_sent": link_sent,
            }),
        ));
    }
    Ok(v.render(
        "auth/email/pending",
        json!({
            "masked": accounts::masked(&account.email),
            "confirmed": account.verified,
            "link_sent": link_sent,
        }),
    ))
}
