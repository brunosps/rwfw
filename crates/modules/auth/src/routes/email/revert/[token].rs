//! `/auth/email/revert/{token}`: the undo of a change of email, from the mail to the old
//! address. It needs no session: it gives the account back to the old address whatever its email
//! is now, and takes out what whoever changed it may hold (the password, every session, every
//! token, every SSO identity). Then it asks for a new password. The GET spends nothing.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::{RedirectExt, View};
use sea_orm::TransactionTrait;
use serde_json::json;

use crate::accounts;
use crate::config::{EMAIL_REVERT_TTL, AuthConfig, EmailChangeOn, LinkKind};
use crate::guests;
use crate::limits::RevertCounted;
use crate::pages::{self, Again, Asked};
use crate::tokens::{self, Purpose};

const PURPOSES: &[Purpose] = &[Purpose::EmailRevert];

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(pages::token_page))
}

fn db_error(error: sea_orm::DbErr) -> AppError {
    AppError::Internal(error.into())
}

async fn get(
    _on: EmailChangeOn,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    asked: Asked,
    v: View,
) -> Result<Response, AppError> {
    let found = tokens::find(&state.db, &raw, PURPOSES)
        .await
        .map_err(db_error)?;
    let Some(token) = found.filter(|token| token.user_id.is_some()) else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Nothing));
    };
    let new_email = accounts::masked(token.data_str("new_email").unwrap_or_default());
    if asked.json {
        return Ok(pages::json(StatusCode::OK, json!({ "new_email": new_email })));
    }
    Ok(v.render(
        "auth/email/revert",
        json!({ "action": asked.path, "new_email": new_email }),
    ))
}

async fn post(
    _on: EmailChangeOn,
    _counted: RevertCounted,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    asked: Asked,
    v: View,
    locale: Locale,
) -> Result<Response, AppError> {
    let found = tokens::find(&state.db, &raw, PURPOSES)
        .await
        .map_err(db_error)?;
    let Some((token, user_id)) = found.and_then(|token| token.user_id.map(|id| (token, id))) else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Nothing));
    };
    let internal = |error: anyhow::Error| AppError::Internal(error);
    let config = AuthConfig::from_state(&state);

    let txn = state.db.begin().await.map_err(db_error)?;
    let locked = accounts::lock(&txn, user_id).await.map_err(db_error)?;
    tokens::lock_key(&txn, &token.email_key)
        .await
        .map_err(db_error)?;
    let spent = tokens::spend(&txn, &raw, PURPOSES)
        .await
        .map_err(db_error)?;
    let (Some(account), Some(spent)) = (locked, spent) else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Nothing));
    };
    if spent.user_id != Some(account.id) {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Nothing));
    }
    // The live undo reserves the old address, so no other account holds it; one that does came
    // around the reservation, and its owner keeps it.
    if let Some(other) = accounts::find(&txn, &spent.email)
        .await
        .map_err(internal)?
        .filter(|other| other.id != account.id)
    {
        drop(txn);
        tracing::warn!(user_id = %account.id, other = %other.id, "The undo found its address taken");
        if asked.json {
            return Ok(pages::error(StatusCode::CONFLICT, "email_taken"));
        }
        return Ok(pages::page(
            StatusCode::CONFLICT,
            v,
            "auth/email/revert",
            json!({ "taken": true }),
        ));
    }
    accounts::set_email(&txn, account.id, &spent.email)
        .await
        .map_err(db_error)?;
    accounts::set_password(&txn, account.id, None)
        .await
        .map_err(db_error)?;
    accounts::forget_identities(&txn, account.id)
        .await
        .map_err(db_error)?;
    tokens::forget_all(&txn, account.id)
        .await
        .map_err(db_error)?;
    let changed_at = spent.expires_at
        - chrono::Duration::seconds(i64::try_from(EMAIL_REVERT_TTL).unwrap_or(i64::MAX / 1_000));
    crate::second_factor::undo_since(&txn, account.id, changed_at)
        .await
        .map_err(db_error)?;
    guests::close_account(&txn, account.id)
        .await
        .map_err(db_error)?;
    rwfw_core::auth::revoke_sessions(&txn, account.id, None)
        .await
        .map_err(internal)?;
    rwfw_core::auth::mark_credentials_changed(&txn, account.id)
        .await
        .map_err(internal)?;
    accounts::credentials_changed(&state, &txn, account.id)
        .await
        .map_err(internal)?;
    let issued = tokens::issue(
        &txn,
        Purpose::PasswordReset,
        Some(account.id),
        &spent.email,
        None,
        config.ttl(Purpose::PasswordReset),
    )
    .await
    .map_err(db_error)?;
    txn.commit().await.map_err(db_error)?;
    tracing::info!(user_id = %account.id, "Email change undone");
    let link = config.link(LinkKind::PasswordReset, &issued.token);
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({ "status": "reverted", "set_password": link }),
        ));
    }
    Ok(Redirect::to(&link).with_info(locale.t(i18n::key!("auth.flash.change_undone"))))
}
