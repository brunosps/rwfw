//! The confirmation before a sensitive action (R39): a person already signed in says again that
//! it is them, on `/auth/confirm` of mod-auth, and it is worth `auth.confirm_ttl` (15 minutes).
//!
//! ```ignore
//! async fn refund(confirmed: Confirmed, db: ScopedDb, input: Refund) -> Result<Response, AppError> {
//!     confirmed.within(5.minutes())?;   // less time for this action
//!     confirmed.spend(&db).await?;      // it is worth this action and no other
//!     // ..
//! }
//! ```
//!
//! A sign-in by mod-auth is a confirmation too: who has just come in is not asked again.

use std::time::Duration;

use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr};

use super::second_factor::{SecondFactorRules, within};
use super::{CurrentUser, PendingUser, session_token_hash};
use crate::error::AppError;
use crate::sql::{Sql, sql};

/// The page that asks.
pub const CONFIRM_PATH: &str = "/auth/confirm";

/// Response extension of [`AppError::ConfirmationRequired`]: the shared-props layer sends a
/// browser to the page.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AskConfirmation;

/// A signed-in person who said a moment ago that it is them. As an extractor it refuses who did
/// not: a browser goes to `/auth/confirm` and comes back to the page (nothing is sent again by
/// itself), and JSON gets a 403 `confirmation_required`. An API token, a guest and a user the code
/// built get a 403 `confirmation_unavailable`: there is no session to confirm.
#[derive(Debug, Clone)]
pub struct Confirmed {
    user: CurrentUser,
    at: DateTime<Utc>,
    session: String,
}

impl Confirmed {
    pub fn user(&self) -> &CurrentUser {
        &self.user
    }

    /// When the person confirmed.
    pub fn at(&self) -> DateTime<Utc> {
        self.at
    }

    /// Ask for a confirmation of the last `ttl`, for an action that wants less than
    /// `auth.confirm_ttl`.
    pub fn within(&self, ttl: Duration) -> Result<(), AppError> {
        if within(self.at, crate::clock::now(), ttl) {
            Ok(())
        } else {
            Err(AppError::ConfirmationRequired)
        }
    }

    /// Use the confirmation up: "ask every time". Of two requests at once, one gets it. In the
    /// transaction of the action, one that rolls back gives it back; on SQLite a request has no
    /// transaction of its own, so the action begins one.
    pub async fn spend(&self, db: &impl ConnectionTrait) -> Result<(), AppError> {
        let (user, session) = (self.user.id, &self.session);
        // The account first, as whoever signs it out does: with the session locked alone, a
        // foreign key of the action to the account and a change of password would wait for each
        // other. A second request waits here, with nothing locked.
        if db.get_database_backend() == DatabaseBackend::Postgres {
            sql!("SELECT 1 AS held FROM auth_users WHERE id = {user} FOR NO KEY UPDATE")
                .optional(db)
                .await?;
        }
        let spent = sql!(
            "UPDATE auth_sessions SET confirmed_at = NULL \
             WHERE token = {session} AND user_id = {user} AND confirmed_at IS NOT NULL"
        )
        .execute(db)
        .await?;
        if spent == 1 {
            Ok(())
        } else {
            Err(AppError::ConfirmationRequired)
        }
    }
}

impl<S> FromRequestParts<S> for Confirmed
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let Some(user) = parts.extensions.get::<CurrentUser>().cloned() else {
            if let Some(pending) = parts.extensions.get::<PendingUser>() {
                return Err(pending.refusal(parts.uri.path(), &parts.headers, false));
            }
            if crate::authz::guests::is_guest(&parts.extensions) {
                return Err(nothing_to_confirm());
            }
            return Err(AppError::Unauthenticated { pending: false }.into_response());
        };
        let Some(session) = user.session().cloned() else {
            return Err(nothing_to_confirm());
        };
        let ttl = parts.extensions.get::<SecondFactorRules>().map_or_else(
            || SecondFactorRules::default().confirm_ttl(),
            |rules| rules.confirm_ttl(),
        );
        match session.steps().and_then(|steps| steps.confirmed_at) {
            Some(at) if within(at, crate::clock::now(), ttl) => Ok(Confirmed {
                user,
                at,
                session: session.hash().to_string(),
            }),
            _ => Err(AppError::ConfirmationRequired.into_response()),
        }
    }
}

fn nothing_to_confirm() -> Response {
    AppError::public(StatusCode::FORBIDDEN, "confirmation_unavailable").into_response()
}

/// Write that the person of the session `token` confirmed now, and give the session a new value, the one
/// returned: a copy of the old cookie does not get the confirmation. `None` when the session went away.
///
/// mod-auth's page calls it after the proof. An app with a page of its own does the same, and puts the
/// [`session_cookie`](super::session_cookie) of the new value on the answer.
pub async fn confirm_session(
    db: &impl ConnectionTrait,
    token: &str,
) -> Result<Option<String>, DbErr> {
    let old = session_token_hash(token);
    let new = super::generate_session_token();
    let new_hash = session_token_hash(&new);
    let (now, at) = (Sql::now(), Sql::now());
    let written = sql!(
        "UPDATE auth_sessions SET token = {new_hash}, confirmed_at = {at} \
         WHERE token = {old} AND expires_at > {now}"
    )
    .execute(db)
    .await?;
    Ok((written == 1).then_some(new))
}
