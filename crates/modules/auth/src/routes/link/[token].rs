//! `/auth/link/{token}`: the page of a sign-in link (R34). The GET shows who signs in and spends
//! nothing: a mail client's link reader opens it too. The POST signs in, in the browser that sent it.
//!
//! - An account with the mark, or with no password, is one button.
//! - An account with a password and without the mark may be someone else's making: a stranger signs up
//!   with this email and a password of theirs, and waits. The link alone does not enter: the page asks
//!   for the password, or for a new one in its place. Without `auth.password_login` no password signs
//!   in, so the button says that the old one goes.
//! - The first way in gives the mark and ends the account's invites.
//! - Another account's session signs out first.
//! - An account held to SSO does not enter, and the job never mails it a link.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::mail::{Address, MailSendError};
use rwfw_core::view::{RedirectExt, View};
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde_json::json;
use std::collections::HashMap;

use crate::accounts::{self, Account, Proof};
use crate::config::{AuthConfig, LoginLinkOn};
use crate::entry::{self, Method};
use crate::forms::LoginLinkInput;
use crate::guests;
use crate::limits::{self, LinkOpened};
use crate::pages::{self, Again, Asked, Session};
use crate::tokens::{self, Purpose, Token};

const PURPOSES: &[Purpose] = &[Purpose::Login];

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(pages::token_page))
}

fn db_error(error: sea_orm::DbErr) -> AppError {
    AppError::Internal(error.into())
}

/// What the page asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asks {
    /// One button.
    Nothing,
    /// The account's password, or a new one.
    Password,
    /// One button that says the old password goes.
    Discard,
}

impl Asks {
    fn of(config: &AuthConfig, account: &Account) -> Self {
        if account.verified || !account.has_password() {
            Asks::Nothing
        } else if config.password_login {
            Asks::Password
        } else {
            Asks::Discard
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Asks::Nothing => "nothing",
            Asks::Password => "password",
            Asks::Discard => "discard",
        }
    }
}

/// The account of the token, when it was made for the address the account has now and nothing holds
/// the account to SSO.
async fn owner(
    config: &AuthConfig,
    db: &impl ConnectionTrait,
    token: &Token,
    account: Option<Account>,
) -> Result<Option<Account>, AppError> {
    let Some(account) = account.filter(|account| account.email_key() == token.email_key) else {
        return Ok(None);
    };
    let identities = crate::org_sso::ways_in(db, config, &account)
        .await
        .map_err(db_error)?;
    if !config.held_by_sso(&account, &identities).is_empty() {
        return Ok(None);
    }
    Ok(Some(account))
}

async fn found(
    state: &AppState,
    config: &AuthConfig,
    raw: &str,
) -> Result<Option<(Token, Account)>, AppError> {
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
    let account = owner(config, &state.db, &token, account).await?;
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
        "auth/link_open",
        json!({ "asks": "other", "message": message }),
    )
}

async fn get(
    _on: LoginLinkOn,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    session: Session,
    asked: Asked,
    v: View,
    locale: Locale,
) -> Result<Response, AppError> {
    let config = AuthConfig::from_state(&state);
    let Some((token, account)) = found(&state, &config, &raw).await? else {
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
    let asks = Asks::of(&config, &account);
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({
                "purpose": token.purpose.as_str(),
                "email": account.email,
                "asks": asks.as_str(),
                "expires_at": token.expires_at,
            }),
        ));
    }
    Ok(v.render(
        "auth/link_open",
        json!({ "asks": asks.as_str(), "action": asked.path, "email": account.email }),
    ))
}

/// What the form proved, before the transaction.
enum Proved {
    /// The link is enough.
    Link,
    /// The account's password too.
    Password,
    /// The hash of a new password, in the place of the one nobody proved.
    New(String),
}

/// POST: count; check the password or hash the new one, when the page asks; then, in one transaction
/// with the account locked: spend the link, the mark when the account had none, the password that goes
/// or comes, the other sign-in links out, and the session.
#[allow(clippy::too_many_arguments)]
async fn post(
    _on: LoginLinkOn,
    _counted: LinkOpened,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    ip: ClientIp,
    session: Session,
    asked: Asked,
    v: View,
    locale: Locale,
    input: LoginLinkInput,
) -> Result<Response, AppError> {
    let config = AuthConfig::from_state(&state);
    let Some((_, account)) = found(&state, &config, &raw).await? else {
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
    let asks = Asks::of(&config, &account);
    if asks == Asks::Password && !input.confirmed() {
        return Err(AppError::Validation(HashMap::from([(
            "new_password_confirmation".to_string(),
            vec![i18n::key!("auth.errors.passwords_mismatch").to_string()],
        )])));
    }
    let proved = match (asks, &input.new_password) {
        (Asks::Password, Some(new)) => {
            Proved::New(rwfw_core::auth::hash_password_async(new).await?)
        }
        (Asks::Password, None) => {
            let hash = account.password_hash.clone().unwrap_or_default();
            if let Err(refused) = pages::check_password(
                &state,
                &ip,
                &account.email,
                input.password.as_deref(),
                &hash,
                asked.json,
            )
            .await?
            {
                return Ok(refused);
            }
            Proved::Password
        }
        _ => Proved::Link,
    };

    let internal = |error: anyhow::Error| AppError::Internal(error);
    let txn = state.db.begin().await.map_err(db_error)?;
    let locked = accounts::lock(&txn, account.id).await.map_err(db_error)?;
    let Some(token) = tokens::spend(&txn, &raw, PURPOSES)
        .await
        .map_err(db_error)?
    else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Login));
    };
    let Some(locked) = owner(&config, &txn, &token, locked).await? else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Login));
    };
    if Asks::of(&config, &locked) != asks || locked.password_hash != account.password_hash {
        // The account changed since the page: nothing is spent, and the page asks again.
        drop(txn);
        if asked.json {
            return Ok(pages::error(StatusCode::CONFLICT, "account_changed"));
        }
        return Ok(Redirect::to(&asked.path).into_response());
    }

    if let Proved::New(hash) = &proved {
        accounts::set_password(&txn, locked.id, Some(hash))
            .await
            .map_err(db_error)?;
    }
    let old_password_goes = matches!(proved, Proved::New(_)) || asks == Asks::Discard;
    if old_password_goes {
        // Before the sessions, as whoever signs out to open a guest's link does.
        guests::close_account(&txn, locked.id)
            .await
            .map_err(db_error)?;
    }
    if !locked.verified {
        accounts::proved(
            &txn,
            locked.id,
            Proof {
                other_way_in: true,
                ..Proof::default()
            },
        )
        .await
        .map_err(internal)?;
        accounts::credentials_changed(&state, &txn, locked.id)
            .await
            .map_err(internal)?;
        // An invite lives for days and its mail may be forwarded: the first way in ends it.
        tokens::forget_purpose(&txn, locked.id, Purpose::Invite)
            .await
            .map_err(db_error)?;
    }
    if asks == Asks::Discard {
        accounts::set_password(&txn, locked.id, None)
            .await
            .map_err(db_error)?;
    }
    if old_password_goes {
        // As a reset: a link asked for before does not outlive the old password.
        tokens::forget_account(&txn, locked.id)
            .await
            .map_err(db_error)?;
    } else {
        tokens::forget_purpose(&txn, locked.id, Purpose::Login)
            .await
            .map_err(db_error)?;
    }
    if matches!(proved, Proved::New(_))
        && let Ok(to) = Address::parse(&locked.email)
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
    let new_session = entry::enter(&state, &txn, locked.id, Method::EmailLink)
        .await
        .map_err(internal)?;
    txn.commit().await.map_err(db_error)?;
    limits::reset_sign_in(&state, &ip, &locked.email).await;
    tracing::info!(user_id = %locked.id, "Signed in from a link");

    let response = if asked.json {
        pages::json(StatusCode::OK, json!({ "status": "signed_in" }))
    } else {
        let to = token
            .data_str("return_to")
            .and_then(rwfw_core::flash::local_path)
            .unwrap_or_else(|| pages::HOME.to_string());
        let to = Redirect::to(&to);
        match (&proved, asks) {
            (Proved::New(_), _) => {
                to.with_success(locale.t(i18n::key!("auth.flash.password_replaced")))
            }
            (_, Asks::Discard) => {
                to.with_success(locale.t(i18n::key!("auth.flash.password_removed")))
            }
            _ => to.into_response(),
        }
    };
    Ok(pages::signed_in(&state, response, &new_session))
}
