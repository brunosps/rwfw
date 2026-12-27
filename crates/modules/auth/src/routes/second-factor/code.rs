//! `/auth/second-factor/code`: the second step of a sign-in. The session exists already, owes the
//! code and opens nothing else (`rwfw_core::auth::HalfSession`), for ten minutes.

use axum::Extension;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::{HalfSession, Owes};
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::flash::local_path;
use rwfw_core::view::View;
use sea_orm::TransactionTrait;
use serde_json::json;
use std::collections::HashMap;

use crate::accounts;
use crate::forms::CodeInput;
use crate::pages::{self, Asked};
use crate::second_factor;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
}

type Half = Option<Extension<HalfSession>>;

/// Who came without owing the code: the page asked for, which sends to the login if it has to.
fn onward(return_to: Option<&str>) -> Response {
    let back = return_to.and_then(local_path);
    Redirect::to(back.as_deref().unwrap_or(pages::HOME)).into_response()
}

async fn get(half: Half, Query(query): Query<HashMap<String, String>>, v: View) -> Response {
    let return_to = query.get("return_to").and_then(|page| local_path(page));
    let Some(half) = half.filter(|half| half.owes == Owes::Code) else {
        return onward(return_to.as_deref());
    };
    v.render(
        "auth/second_factor/code",
        json!({
            "email": accounts::masked(&half.user.email),
            "recovery": query.contains_key("recovery"),
            "return_to": return_to,
        }),
    )
}

async fn post(
    State(state): State<AppState>,
    half: Half,
    asked: Asked,
    ip: ClientIp,
    headers: axum::http::HeaderMap,
    input: CodeInput,
) -> Result<Response, AppError> {
    let session = rwfw_core::auth::extract_session_token(&headers);
    let half = half.filter(|half| half.owes == Owes::Code);
    let (Some(half), Some(session)) = (half, session) else {
        return Ok(match asked.json {
            true => pages::sign_in_first(true),
            false => onward(input.return_to.as_deref()),
        });
    };
    let user_id = half.user.id;
    if let Err(refused) = second_factor::check(&state, &ip, user_id, &input.one_time_code).await? {
        return Ok(refused);
    }
    let db_error = |error: sea_orm::DbErr| AppError::Internal(error.into());
    let txn = state.db.begin().await.map_err(db_error)?;
    accounts::lock(&txn, user_id).await.map_err(db_error)?;
    let token = rwfw_core::auth::complete_session(&txn, user_id, &session)
        .await
        .map_err(db_error)?;
    // A new password, or the support, took the session out meanwhile.
    let Some(token) = token else {
        return Ok(pages::sign_in_first(asked.json));
    };
    txn.commit().await.map_err(db_error)?;
    let response = match asked.json {
        true => pages::json(StatusCode::OK, json!({ "status": "signed_in" })),
        false => onward(input.return_to.as_deref()),
    };
    Ok(pages::signed_in(&state, response, &token))
}
