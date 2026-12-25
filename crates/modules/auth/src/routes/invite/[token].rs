//! `/auth/invite/{token}`: an invite that signs in (R34), for an app without `auth.password_login`.
//! The GET shows the account and who invites, and spends nothing. The POST is the account's first way
//! in: it gives the mark and signs in, and only while the account has no mark, no password and no SSO
//! identity. The first way in, by an invite or by a sign-in link, gives the mark, so the other invites
//! of the account stop working then: an invite lives for days, and its mail may be forwarded.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::{RedirectExt, View};
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde_json::json;

use crate::accounts::{self, Account, Proof};
use crate::config::InvitePageOn;
use crate::entry::{self, Method};
use crate::forms::InviteInput;
use crate::limits::LinkOpened;
use crate::pages::{self, Again, Asked, HOME, Session};
use crate::tokens::{self, Purpose, Token};

const PURPOSES: &[Purpose] = &[Purpose::Invite];

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(pages::token_page))
}

fn db_error(error: sea_orm::DbErr) -> AppError {
    AppError::Internal(error.into())
}

/// The account of the invite while nobody entered it: the address is still the invite's, and it has
/// no mark, no password and no identity.
async fn fresh(
    db: &impl ConnectionTrait,
    token: &Token,
    account: Option<Account>,
) -> Result<Option<Account>, AppError> {
    let Some(account) = account.filter(|account| {
        account.email_key() == token.email_key && !account.verified && !account.has_password()
    }) else {
        return Ok(None);
    };
    let identities = accounts::identities(db, account.id)
        .await
        .map_err(db_error)?;
    Ok(identities.is_empty().then_some(account))
}

async fn found(state: &AppState, raw: &str) -> Result<Option<(Token, Account)>, AppError> {
    let Some(token) = tokens::find(&state.db, raw, PURPOSES)
        .await
        .map_err(db_error)?
    else {
        return Ok(None);
    };
    let Some(user_id) = token.user_id else {
        return Ok(None);
    };
    let account = accounts::load(&state.db, user_id).await.map_err(db_error)?;
    let account = fresh(&state.db, &token, account).await?;
    Ok(account.map(|account| (token, account)))
}

fn other_session(v: View, json: bool, locale: &Locale, session: &str, account: &str) -> Response {
    if json {
        return pages::error(StatusCode::FORBIDDEN, "other_session");
    }
    let message = locale.t_with(
        i18n::key!("auth.errors.other_session.link"),
        &[("email", &session), ("account", &account)],
    );
    pages::page(
        StatusCode::FORBIDDEN,
        v,
        "auth/invite",
        json!({ "shown": "other", "message": message }),
    )
}

async fn get(
    _on: InvitePageOn,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    session: Session,
    asked: Asked,
    v: View,
    locale: Locale,
) -> Result<Response, AppError> {
    let Some((token, account)) = found(&state, &raw).await? else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Login));
    };
    if let Some(user) = session.user().filter(|user| user.id != account.id) {
        return Ok(other_session(
            v,
            asked.json,
            &locale,
            &user.email,
            &account.email,
        ));
    }
    let from = token.data_str("from");
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({
                "purpose": token.purpose.as_str(),
                "name": account.name,
                "email": account.email,
                "from": from,
                "expires_at": token.expires_at,
            }),
        ));
    }
    Ok(v.render(
        "auth/invite",
        json!({
            "shown": "accept",
            "action": asked.path,
            "name": account.name,
            "email": account.email,
            "from": from,
        }),
    ))
}

#[allow(clippy::too_many_arguments)]
async fn post(
    _on: InvitePageOn,
    _counted: LinkOpened,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    session: Session,
    asked: Asked,
    v: View,
    locale: Locale,
    _input: InviteInput,
) -> Result<Response, AppError> {
    let Some((_, account)) = found(&state, &raw).await? else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Login));
    };
    if let Some(user) = session.user().filter(|user| user.id != account.id) {
        return Ok(other_session(
            v,
            asked.json,
            &locale,
            &user.email,
            &account.email,
        ));
    }

    let internal = |error: anyhow::Error| AppError::Internal(error);
    let txn = state.db.begin().await.map_err(db_error)?;
    let locked = accounts::lock(&txn, account.id).await.map_err(db_error)?;
    let Some(token) = tokens::spend(&txn, &raw, PURPOSES)
        .await
        .map_err(db_error)?
    else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Login));
    };
    let Some(account) = fresh(&txn, &token, locked).await? else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Login));
    };
    accounts::proved(
        &txn,
        account.id,
        Proof {
            other_way_in: true,
            ..Proof::default()
        },
    )
    .await
    .map_err(internal)?;
    accounts::sessions_revoked(&state.bus, &txn, account.id)
        .await
        .map_err(internal)?;
    tokens::forget_purpose(&txn, account.id, Purpose::Invite)
        .await
        .map_err(db_error)?;
    let new_session = entry::enter(&state, &txn, account.id, Method::Invite)
        .await
        .map_err(internal)?;
    txn.commit().await.map_err(db_error)?;
    tracing::info!(user_id = %account.id, "Invite accepted");

    let response = if asked.json {
        pages::json(StatusCode::OK, json!({ "status": "signed_in" }))
    } else {
        Redirect::to(HOME).with_success(locale.t(i18n::key!("auth.flash.account_ready")))
    };
    Ok(pages::signed_in(&state, response, &new_session))
}
