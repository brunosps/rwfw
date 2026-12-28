//! `/auth/password/reset/{token}`: the page of a new password, for a reset, an invite and the
//! end of an undo. The GET does not spend the token: mail clients open links to look at them.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::mail::{Address, MailSendError};
use rwfw_core::view::{RedirectExt, View};
use rwfw_macros::route;
use sea_orm::TransactionTrait;
use serde_json::json;

use crate::accounts::{self, Proof};
use crate::config::PasswordPageOn;
use crate::forms::NewPasswordInput;
use crate::guests;
use crate::limits::{self, NewPasswordCounted};
use crate::pages::{self, Again, Asked};
use crate::tokens::{self, Purpose, Token};

const PURPOSES: &[Purpose] = &[Purpose::PasswordReset, Purpose::Invite];

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(pages::token_page))
}

/// The live token, when it was made for the address the account has now, and nobody blocked it.
async fn valid(
    db: &impl sea_orm::ConnectionTrait,
    token: Option<Token>,
) -> Result<Option<(Token, accounts::Account)>, AppError> {
    let Some(token) = token else {
        return Ok(None);
    };
    let Some(user_id) = token.user_id else {
        return Ok(None);
    };
    let Some(account) = accounts::lock(db, user_id)
        .await
        .map_err(|error| AppError::Internal(error.into()))?
    else {
        return Ok(None);
    };
    if account.blocked || account.email_key() != token.email_key {
        return Ok(None);
    }
    Ok(Some((token, account)))
}

/// GET: the form, or the page of a link that does not work. JSON: the purpose, the account's
/// email and when the link dies.
async fn get(
    _on: PasswordPageOn,
    State(state): State<AppState>,
    Path(token): Path<String>,
    asked: Asked,
    v: View,
) -> Result<Response, AppError> {
    let found = tokens::find(&state.db, &token, PURPOSES)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    let Some((token, account)) = valid(&state.db, found).await? else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Reset));
    };
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({
                "purpose": token.purpose.as_str(),
                "email": account.email,
                "expires_at": token.expires_at,
            }),
        ));
    }
    Ok(v.render(
        "auth/password/reset",
        json!({
            "email": account.email,
            "set": !account.has_password(),
            "action": asked.path,
        }),
    ))
}

/// POST: count, check the password (before the token is spent), then, in one transaction with
/// the account locked: spend the token, set the password, the mark when it had none, the SSO
/// identities whose provider did not confirm the email out, every session and every token of the
/// account out (not its undo), `credentials_changed_at`, the event, and the notice to an account
/// that had a password. Then to the login page.
#[allow(clippy::too_many_arguments)]
async fn post(
    _on: PasswordPageOn,
    _counted: NewPasswordCounted,
    State(state): State<AppState>,
    Path(token): Path<String>,
    ip: ClientIp,
    asked: Asked,
    v: View,
    locale: Locale,
    input: NewPasswordInput,
) -> Result<Response, AppError> {
    let hash = rwfw_core::auth::hash_password_async(&input.password).await?;
    let txn = state
        .db
        .begin()
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    // The account's lock comes before the token's row, as in every flow that takes both.
    let found = tokens::find(&txn, &token, PURPOSES)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    let found = valid(&txn, found).await?;
    let spent = tokens::spend(&txn, &token, PURPOSES)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    let (Some((_, account)), Some(_)) = (found, spent) else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Reset));
    };
    let internal = |error: anyhow::Error| AppError::Internal(error);
    accounts::set_password(&txn, account.id, Some(&hash))
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    // Before the sessions, as whoever signs out to open a guest's link does.
    guests::close_account(&txn, account.id)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    // The link proved the mailbox. Also in an account that had the mark: whoever resets the
    // password may be closing the door to someone who linked a provider to it.
    accounts::proved(&txn, account.id, Proof::default())
        .await
        .map_err(internal)?;
    rwfw_core::auth::revoke_sessions(&txn, account.id, None)
        .await
        .map_err(internal)?;
    tokens::forget_account(&txn, account.id)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    rwfw_core::auth::mark_credentials_changed(&txn, account.id)
        .await
        .map_err(internal)?;
    accounts::credentials_changed(&state, &txn, account.id)
        .await
        .map_err(internal)?;
    if account.has_password()
        && let Ok(to) = Address::parse(&account.email)
    {
        let changed = crate::mail::PasswordChanged {
            to,
            at: rwfw_core::clock::now(),
        };
        match state.mail.send_in(&txn, changed).await {
            Ok(_) | Err(MailSendError::Off { .. }) => {}
            Err(error) => return Err(AppError::Internal(error.into())),
        }
    }
    txn.commit()
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    limits::reset_sign_in(&state, &ip, &account.email).await;
    tracing::info!(user_id = %account.id, "Password set from a link");
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({ "status": "password_changed" }),
        ));
    }
    let message = locale.t(if account.has_password() {
        i18n::key!("auth.flash.password_changed")
    } else {
        i18n::key!("auth.flash.password_set")
    });
    Ok(Redirect::to(&route!("/auth/login")).with_success(message))
}
