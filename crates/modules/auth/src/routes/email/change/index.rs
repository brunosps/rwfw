//! `/auth/email/change`: the account's new email and its current password. The change asks for
//! the mark: an account nobody proved would send links to any address, and accounts are free.
//! The worker mails the new address either way (a link, or "you already have an account"), so
//! neither the time nor the mailbox of who asked tells whether it is in use.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::{RedirectExt, View};
use rwfw_macros::route;
use serde_json::json;
use std::collections::HashMap;

use crate::accounts::{self, Account};
use crate::config::{AuthConfig, EmailChangeOn};
use crate::forms::ChangeEmailInput;
use crate::jobs::{LinkRequest, Request};
use crate::limits::{self, Attempts};
use crate::pages::{self, Asked, Session};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
}

/// What the page offers to an account.
enum Offer {
    /// The form.
    Form,
    /// No mark yet: confirm the email first.
    ConfirmFirst,
    /// Signs in only by SSO: the provider owns the email.
    Sso,
    /// No password and no identity (an invite not used yet): set the password first.
    PasswordFirst,
}

impl Offer {
    fn name(&self) -> &'static str {
        match self {
            Offer::Form => "form",
            Offer::ConfirmFirst => "confirm_first",
            Offer::Sso => "sso",
            Offer::PasswordFirst => "password_first",
        }
    }
}

async fn offer(state: &AppState, account: &Account) -> Result<Offer, AppError> {
    if !account.verified {
        return Ok(Offer::ConfirmFirst);
    }
    if account.has_password() {
        return Ok(Offer::Form);
    }
    let config = AuthConfig::from_state(state);
    let identities = crate::org_sso::ways_in(&state.db, &config, account)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    Ok(if identities.is_empty() {
        Offer::PasswordFirst
    } else {
        Offer::Sso
    })
}

async fn account_of(state: &AppState, session: &Session) -> Result<Option<Account>, AppError> {
    let Some(user) = session.user() else {
        return Ok(None);
    };
    accounts::load(&state.db, user.id)
        .await
        .map_err(|error| AppError::Internal(error.into()))
}

async fn get(
    _on: EmailChangeOn,
    State(state): State<AppState>,
    session: Session,
    asked: Asked,
    v: View,
) -> Result<Response, AppError> {
    let Some(account) = account_of(&state, &session).await? else {
        return Ok(pages::sign_in_first(asked.json));
    };
    let offer = offer(&state, &account).await?;
    let config = AuthConfig::from_state(&state);
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({ "email": account.email, "offer": offer.name() }),
        ));
    }
    Ok(v.render(
        "auth/email/change",
        json!({
            "offer": offer.name(),
            "email": account.email,
            "pending": config.confirmation_on(),
            "reset": config.password_reset,
        }),
    ))
}

fn field_error(field: &str, message: &str) -> AppError {
    AppError::Validation(HashMap::from([(
        field.to_string(),
        vec![message.to_string()],
    )]))
}

async fn post(
    _on: EmailChangeOn,
    State(state): State<AppState>,
    session: Session,
    asked: Asked,
    locale: Locale,
    input: ChangeEmailInput,
) -> Result<Response, AppError> {
    let Some(account) = account_of(&state, &session).await? else {
        return Ok(pages::sign_in_first(asked.json));
    };
    // Closed: it checks the password, so it does not run without its limit.
    if let Err(limited) = state
        .limits
        .rate(limits::CHANGE_USER)
        .hit(&account.id.to_string())
        .await
    {
        return Ok(limits::refused_on(&state, limited, Attempts::Change, "email"));
    }
    match offer(&state, &account).await? {
        Offer::Form => {}
        refused => {
            if asked.json {
                let code = match refused {
                    Offer::ConfirmFirst => "email_not_confirmed",
                    _ => "no_password",
                };
                return Ok(pages::error(StatusCode::FORBIDDEN, code));
            }
            return Ok(Redirect::to(&route!("/auth/email/change")).into_response());
        }
    }
    let hash = account.password_hash.clone().unwrap_or_default();
    if !rwfw_core::auth::verify_password_async(&input.password, &hash).await? {
        if asked.json {
            return Err(AppError::Unauthorized("invalid_password".into()));
        }
        return Err(field_error(
            "password",
            i18n::key!("auth.errors.invalid_password"),
        ));
    }
    if rwfw_core::auth::email_key(&input.email) == account.email_key() {
        return Err(field_error(
            "email",
            i18n::key!("auth.errors.same_email"),
        ));
    }
    let request = LinkRequest::new(
        &state.config,
        Request::EmailChange {
            user_id: account.id,
            new_email: input.email.trim().to_string(),
        },
    );
    state
        .jobs
        .enqueue(request)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    if asked.json {
        return Ok(pages::json(
            StatusCode::ACCEPTED,
            json!({ "status": "accepted" }),
        ));
    }
    Ok(Redirect::to(&route!("/auth/email/change"))
        .with_success(locale.t(i18n::key!("auth.flash.change_link_sent"))))
}
