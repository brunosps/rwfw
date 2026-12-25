//! `/auth/email/confirm/{token}`: the link of a sign-up in `required` (the account is made here)
//! and the link that confirms an account's email. The GET spends nothing.
//!
//! - A sign-up asks for the password chosen at the sign-up.
//! - A confirmation, signed in as the owner, is one button. Without a session, an account with
//!   a password asks for it: whoever has only the mailbox does not confirm an account whose
//!   password someone else chose, and a mail client's link reader confirms nothing. An account
//!   without a password asks to sign in first. Another account's session never confirms this
//!   one.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::{RedirectExt, View};
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde_json::json;
use std::collections::HashMap;

use crate::accounts::{self, Account, Proof};
use crate::config::{AuthConfig, ConfirmationOn};
use crate::forms::ConfirmInput;
use crate::limits::{ConfirmCounted, SignIn};
use crate::pages::{self, Again, Asked, Session};
use crate::tokens::{self, Purpose, Token};

const PURPOSES: &[Purpose] = &[Purpose::Signup, Purpose::EmailConfirmation];

/// Where an account goes once it is made or confirmed.
const HOME: &str = "/home";

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(pages::token_page))
}

fn db_error(error: sea_orm::DbErr) -> AppError {
    AppError::Internal(error.into())
}

/// The account of a confirmation token, when the token was made for its address of now.
async fn owner(db: &impl ConnectionTrait, token: &Token) -> Result<Option<Account>, AppError> {
    let Some(user_id) = token.user_id else {
        return Ok(None);
    };
    let account = accounts::load(db, user_id).await.map_err(db_error)?;
    Ok(account.filter(|account| account.email_key() == token.email_key))
}

/// What the page shows for a token and a session.
enum Shown {
    /// A sign-up: the password chosen at the sign-up.
    Signup,
    /// Signed in as the account: one button.
    Confirm,
    /// No session, an account with a password: the password.
    Password,
    /// No session, an account without a password: sign in first.
    SignInFirst,
    /// The account is confirmed already.
    Confirmed,
    /// Signed in as someone else.
    Other(String),
}

fn shown(token: &Token, account: Option<&Account>, session: &Session) -> Shown {
    let signed = session.user();
    match (token.purpose, account) {
        (Purpose::Signup, _) => match signed {
            Some(user) => Shown::Other(user.email.clone()),
            None => Shown::Signup,
        },
        (_, Some(account)) => match signed {
            Some(user) if user.id != account.id => Shown::Other(user.email.clone()),
            _ if account.verified => Shown::Confirmed,
            Some(_) => Shown::Confirm,
            None if account.has_password() => Shown::Password,
            None => Shown::SignInFirst,
        },
        (_, None) => Shown::SignInFirst,
    }
}

fn other_session(v: View, json: bool, locale: &Locale, email: &str, signup: bool) -> Response {
    if json {
        return pages::error(StatusCode::FORBIDDEN, "other_session");
    }
    let key = if signup {
        i18n::key!("auth.errors.other_session.create")
    } else {
        i18n::key!("auth.errors.other_session.confirm")
    };
    pages::page(
        StatusCode::FORBIDDEN,
        v,
        "auth/email/confirm",
        json!({ "shown": "other", "message": locale.t_with(key, &[("email", &email)]) }),
    )
}

async fn get(
    _on: ConfirmationOn,
    State(state): State<AppState>,
    Path(token): Path<String>,
    session: Session,
    asked: Asked,
    v: View,
    locale: Locale,
) -> Result<Response, AppError> {
    let found = tokens::find(&state.db, &token, PURPOSES)
        .await
        .map_err(db_error)?;
    let Some(token) = found else {
        return Ok(pages::invalid_link(
            &state,
            v,
            asked.json,
            Again::Confirmation,
        ));
    };
    let account = owner(&state.db, &token).await?;
    if token.purpose == Purpose::EmailConfirmation && account.is_none() {
        return Ok(pages::invalid_link(
            &state,
            v,
            asked.json,
            Again::Confirmation,
        ));
    }
    let shown = shown(&token, account.as_ref(), &session);
    let signup = token.purpose == Purpose::Signup;
    if let Shown::Other(email) = &shown {
        return Ok(other_session(v, asked.json, &locale, email, signup));
    }
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({
                "purpose": token.purpose.as_str(),
                "needs_password": matches!(shown, Shown::Signup | Shown::Password),
                "needs_sign_in": matches!(shown, Shown::SignInFirst),
                "confirmed": matches!(shown, Shown::Confirmed),
            }),
        ));
    }
    let name = match shown {
        Shown::Signup => "signup",
        Shown::Confirm => "confirm",
        Shown::Password => "password",
        Shown::SignInFirst => "sign_in",
        Shown::Confirmed => "confirmed",
        Shown::Other(_) => unreachable!("answered above"),
    };
    Ok(v.render(
        "auth/email/confirm",
        json!({ "shown": name, "action": asked.path, "email": token.email }),
    ))
}

fn wrong_password(json: bool) -> AppError {
    let errors = HashMap::from([(
        "password".to_string(),
        vec![i18n::key!("auth.errors.invalid_password").to_string()],
    )]);
    if json {
        AppError::Unauthorized("invalid_password".into())
    } else {
        AppError::Validation(errors)
    }
}

/// Check `password` against `hash`, counted in the sign-in limits of `email`: a wrong one
/// keeps its slots and leaves the token alive.
async fn check_password(
    state: &AppState,
    ip: &ClientIp,
    email: &str,
    password: Option<&str>,
    hash: &str,
    json: bool,
) -> Result<Result<(), Response>, AppError> {
    let attempt = match SignIn::for_account(state, ip, email).await {
        Ok(attempt) => attempt,
        Err(refused) => return Ok(Err(refused)),
    };
    let password = password.unwrap_or_default();
    match rwfw_core::auth::verify_password_async(password, hash).await {
        Ok(true) => {
            attempt.succeeded().await;
            Ok(Ok(()))
        }
        Ok(false) => Err(wrong_password(json)),
        Err(error) => {
            attempt.undo().await;
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn post(
    _on: ConfirmationOn,
    _counted: ConfirmCounted,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    ip: ClientIp,
    session: Session,
    asked: Asked,
    v: View,
    locale: Locale,
    input: ConfirmInput,
) -> Result<Response, AppError> {
    let found = tokens::find(&state.db, &raw, PURPOSES)
        .await
        .map_err(db_error)?;
    let Some(token) = found else {
        return Ok(pages::invalid_link(
            &state,
            v,
            asked.json,
            Again::Confirmation,
        ));
    };
    let account = owner(&state.db, &token).await?;
    let shown = shown(&token, account.as_ref(), &session);
    match shown {
        Shown::Other(email) => {
            return Ok(other_session(
                v,
                asked.json,
                &locale,
                &email,
                token.purpose == Purpose::Signup,
            ));
        }
        Shown::SignInFirst if token.purpose == Purpose::EmailConfirmation && account.is_none() => {
            return Ok(pages::invalid_link(
                &state,
                v,
                asked.json,
                Again::Confirmation,
            ));
        }
        Shown::SignInFirst => {
            if asked.json {
                return Ok(pages::error(StatusCode::UNAUTHORIZED, "sign_in_first"));
            }
            return Ok(Redirect::to(&asked.path)
                .with_info(locale.t(i18n::key!("auth.flash.sign_in_then_open"))));
        }
        _ => {}
    }
    if token.purpose == Purpose::Signup {
        return signup(&state, &raw, &token, &ip, v, asked, &locale, input).await;
    }
    if let Shown::Confirmed = shown {
        if asked.json {
            return Ok(pages::json(StatusCode::OK, json!({ "status": "confirmed" })));
        }
        return Ok(Redirect::to(HOME).with_info(locale.t(i18n::key!("auth.flash.already_confirmed"))));
    }
    let account = account.expect("a confirmation token has its account here");
    if let Shown::Password = shown {
        let hash = account.password_hash.clone().unwrap_or_default();
        if let Err(refused) = check_password(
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
    }
    confirm(&state, &raw, &account, &session, v, asked, &locale).await
}

/// A sign-up: the password chosen then, the account made with the mark, a session.
#[allow(clippy::too_many_arguments)]
async fn signup(
    state: &AppState,
    raw: &str,
    token: &Token,
    ip: &ClientIp,
    v: View,
    asked: Asked,
    locale: &Locale,
    input: ConfirmInput,
) -> Result<Response, AppError> {
    let hash = token.data_str("password_hash").unwrap_or_default().to_string();
    let name = token.data_str("name").unwrap_or_default().to_string();
    if let Err(refused) = check_password(
        state,
        ip,
        &token.email,
        input.password.as_deref(),
        &hash,
        asked.json,
    )
    .await?
    {
        return Ok(refused);
    }
    let txn = state.db.begin().await.map_err(db_error)?;
    tokens::lock_key(&txn, &token.email_key)
        .await
        .map_err(db_error)?;
    let Some(spent) = tokens::spend(&txn, raw, &[Purpose::Signup])
        .await
        .map_err(db_error)?
    else {
        return Ok(pages::invalid_link(
            state,
            v,
            asked.json,
            Again::Confirmation,
        ));
    };
    if accounts::key_taken(&txn, &spent.email_key)
        .await
        .map_err(AppError::Internal)?
    {
        txn.commit().await.map_err(db_error)?;
        if asked.json {
            return Ok(pages::error(StatusCode::CONFLICT, "account_exists"));
        }
        return Ok(Redirect::to(&rwfw_macros::route!("/auth/login"))
            .with_info(locale.t(i18n::key!("auth.flash.account_exists"))));
    }
    tokens::forget_signups(&txn, &spent.email_key)
        .await
        .map_err(db_error)?;
    let user_id = accounts::insert(&txn, &name, &spent.email, Some(&hash), true)
        .await
        .map_err(AppError::Internal)?;
    let ttl = AuthConfig::from_state(state).session_ttl;
    let session = rwfw_core::auth::create_session(&txn, user_id, ttl, None, None)
        .await
        .map_err(AppError::Internal)?;
    txn.commit().await.map_err(db_error)?;
    let response = if asked.json {
        pages::json(StatusCode::OK, json!({ "status": "created" }))
    } else {
        Redirect::to(HOME).with_success(locale.t(i18n::key!("auth.flash.account_ready")))
    };
    Ok(pages::signed_in(state, response, &session))
}

/// A confirmation: the mark, the rule of the identities and of the sessions, and a session
/// when there was none.
async fn confirm(
    state: &AppState,
    raw: &str,
    account: &Account,
    session: &Session,
    v: View,
    asked: Asked,
    locale: &Locale,
) -> Result<Response, AppError> {
    let txn = state.db.begin().await.map_err(db_error)?;
    let locked = accounts::lock(&txn, account.id).await.map_err(db_error)?;
    let spent = tokens::spend(&txn, raw, &[Purpose::EmailConfirmation])
        .await
        .map_err(db_error)?;
    let (Some(locked), Some(spent)) = (locked, spent) else {
        return Ok(pages::invalid_link(
            state,
            v,
            asked.json,
            Again::Confirmation,
        ));
    };
    if locked.email_key() != spent.email_key {
        return Ok(pages::invalid_link(
            state,
            v,
            asked.json,
            Again::Confirmation,
        ));
    }
    tokens::forget_purpose(&txn, locked.id, Purpose::EmailConfirmation)
        .await
        .map_err(db_error)?;
    let keep = session.token();
    accounts::proved(
        &txn,
        locked.id,
        Proof {
            keep_session: keep,
            keep_provider: None,
        },
    )
    .await
    .map_err(AppError::Internal)?;
    accounts::sessions_revoked(&state.bus, &txn, locked.id)
        .await
        .map_err(AppError::Internal)?;
    let new_session = match keep {
        Some(_) => None,
        None => {
            let ttl = AuthConfig::from_state(state).session_ttl;
            Some(
                rwfw_core::auth::create_session(&txn, locked.id, ttl, None, None)
                    .await
                    .map_err(AppError::Internal)?,
            )
        }
    };
    txn.commit().await.map_err(db_error)?;
    tracing::info!(user_id = %locked.id, "Email confirmed");
    let response = if asked.json {
        pages::json(StatusCode::OK, json!({ "status": "confirmed" }))
    } else {
        Redirect::to(HOME).with_success(locale.t(i18n::key!("auth.flash.email_confirmed")))
    };
    Ok(match new_session {
        Some(token) => pages::signed_in(state, response, &token),
        None => response,
    })
}
