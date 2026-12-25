//! `/auth/email/change/{token}`: the link to the new address. It asks for the session of the
//! token's account: without one, "sign in, then open the link again", with no `return_to` (the
//! token would go in the flash's `old` and in the login page's `Referer`). The GET spends
//! nothing.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::mail::Address;
use rwfw_core::view::{RedirectExt, View};
use sea_orm::TransactionTrait;
use serde_json::json;

use crate::accounts::{self, Proof};
use crate::config::{EMAIL_REVERT_TTL, EmailChangeOn};
use crate::guests;
use crate::mail::EmailChanged;
use crate::pages::{self, Again, Asked, Session};
use crate::tokens::{self, Purpose, Token};

const PURPOSES: &[Purpose] = &[Purpose::EmailChange];

/// Where the account goes once its email changed.
const HOME: &str = "/home";

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(pages::token_page))
}

fn db_error(error: sea_orm::DbErr) -> AppError {
    AppError::Internal(error.into())
}

/// Who may use the token: its account's session only.
enum Who {
    Owner,
    Nobody,
    Other(String),
}

fn who(token: &Token, session: &Session) -> Who {
    match session.user() {
        None => Who::Nobody,
        Some(user) if Some(user.id) == token.user_id => Who::Owner,
        Some(user) => Who::Other(user.email.clone()),
    }
}

/// The answer to a session that is not the owner's, `None` for the owner.
fn not_the_owner(
    who: Who,
    v: View,
    asked: &Asked,
    locale: &Locale,
    post: bool,
) -> Option<Response> {
    match who {
        Who::Owner => None,
        Who::Nobody if asked.json => Some(pages::error(StatusCode::UNAUTHORIZED, "sign_in_first")),
        Who::Nobody if post => Some(
            Redirect::to(&asked.path)
                .with_info(locale.t(i18n::key!("auth.flash.sign_in_then_open"))),
        ),
        Who::Nobody => Some(v.render("auth/email/change_link", json!({ "shown": "sign_in" }))),
        Who::Other(_) if asked.json => Some(pages::error(StatusCode::FORBIDDEN, "other_session")),
        Who::Other(email) => Some(pages::page(
            StatusCode::FORBIDDEN,
            v,
            "auth/email/change_link",
            json!({
                "shown": "other",
                "message": locale.t_with(
                    i18n::key!("auth.errors.other_session.change"),
                    &[("email", &email)],
                ),
            }),
        )),
    }
}

/// The token, when it is alive and made for its account's address of now.
async fn usable(state: &AppState, raw: &str) -> Result<Option<Token>, AppError> {
    let Some(token) = tokens::find(&state.db, raw, PURPOSES)
        .await
        .map_err(db_error)?
    else {
        return Ok(None);
    };
    let Some(user_id) = token.user_id else {
        return Ok(None);
    };
    let account = accounts::load(&state.db, user_id)
        .await
        .map_err(db_error)?;
    Ok(account
        .filter(|account| account.email_key() == token.email_key)
        .map(|_| token))
}

async fn get(
    _on: EmailChangeOn,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    session: Session,
    asked: Asked,
    v: View,
    locale: Locale,
) -> Result<Response, AppError> {
    let Some(token) = usable(&state, &raw).await? else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Nothing));
    };
    if let Some(refused) = not_the_owner(who(&token, &session), v.clone(), &asked, &locale, false) {
        return Ok(refused);
    }
    let new_email = accounts::masked(token.data_str("new_email").unwrap_or_default());
    if asked.json {
        return Ok(pages::json(StatusCode::OK, json!({ "new_email": new_email })));
    }
    Ok(v.render(
        "auth/email/change_link",
        json!({ "shown": "confirm", "action": asked.path, "new_email": new_email }),
    ))
}

async fn post(
    _on: EmailChangeOn,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    session: Session,
    asked: Asked,
    v: View,
    locale: Locale,
) -> Result<Response, AppError> {
    let Some(token) = usable(&state, &raw).await? else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Nothing));
    };
    if let Some(refused) = not_the_owner(who(&token, &session), v.clone(), &asked, &locale, true) {
        return Ok(refused);
    }
    let user_id = token.user_id.expect("a usable token has its account");
    let new_email = rwfw_core::auth::email_to_store(token.data_str("new_email").unwrap_or_default());
    let new_key = rwfw_core::auth::email_key(&new_email);
    let internal = |error: anyhow::Error| AppError::Internal(error);

    let txn = state.db.begin().await.map_err(db_error)?;
    let locked = accounts::lock(&txn, user_id).await.map_err(db_error)?;
    tokens::lock_key(&txn, &new_key).await.map_err(db_error)?;
    let spent = tokens::spend(&txn, &raw, PURPOSES)
        .await
        .map_err(db_error)?;
    let (Some(account), Some(spent)) = (locked, spent) else {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Nothing));
    };
    if spent.user_id != Some(account.id) || account.email_key() != spent.email_key {
        return Ok(pages::invalid_link(&state, v, asked.json, Again::Nothing));
    }
    // Here the person proved the new address: saying it is in use tells them nothing new.
    if accounts::key_taken(&txn, &new_key).await.map_err(internal)? {
        drop(txn);
        if asked.json {
            return Ok(pages::error(StatusCode::CONFLICT, "email_taken"));
        }
        return Ok(pages::page(
            StatusCode::CONFLICT,
            v,
            "auth/email/change_link",
            json!({ "shown": "taken" }),
        ));
    }
    let old_email = account.email.clone();
    accounts::set_email(&txn, account.id, &new_email)
        .await
        .map_err(db_error)?;
    tokens::forget_account(&txn, account.id)
        .await
        .map_err(db_error)?;
    guests::close_account(&txn, account.id)
        .await
        .map_err(db_error)?;
    accounts::proved(
        &txn,
        account.id,
        Proof {
            keep_session: session.token(),
            ..Proof::default()
        },
    )
    .await
    .map_err(internal)?;
    accounts::sessions_revoked(&state.bus, &txn, account.id)
        .await
        .map_err(internal)?;
    // The undo belongs to the first address: a second change while one is alive makes none.
    let undo = if tokens::has_live(&txn, account.id, Purpose::EmailRevert)
        .await
        .map_err(db_error)?
    {
        None
    } else {
        Some(
            tokens::issue(
                &txn,
                Purpose::EmailRevert,
                Some(account.id),
                &old_email,
                Some(json!({ "old_email": old_email, "new_email": new_email })),
                EMAIL_REVERT_TTL,
            )
            .await
            .map_err(db_error)?,
        )
    };
    if let Ok(to) = Address::parse(&old_email) {
        let changed = EmailChanged {
            to,
            new_email: accounts::masked(&new_email),
            token: undo.as_ref().map(|issued| issued.token.clone()),
            expires_at: undo.as_ref().map(|issued| issued.expires_at),
        };
        state
            .mail
            .send_in(&txn, changed)
            .await
            .map_err(|error| AppError::Internal(error.into()))?;
    }
    txn.commit().await.map_err(db_error)?;
    tracing::info!(user_id = %account.id, "Email changed");
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({ "status": "changed", "email": new_email }),
        ));
    }
    Ok(Redirect::to(HOME).with_success(locale.t_with(
        i18n::key!("auth.flash.email_is_now"),
        &[("email", &new_email)],
    )))
}
