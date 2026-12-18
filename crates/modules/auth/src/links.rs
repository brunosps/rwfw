//! Links an app sends itself (R22a): an invite to an account it made, a reset or a confirmation
//! for its own flows. Each makes the token and enqueues the mail in the caller's transaction:
//! a rollback takes both.
//!
//! ```ignore
//! let txn = state.db.begin().await?;
//! let user_id = mod_auth::accounts::create_without_password(&txn, "Ana", "ana@example.com").await?;
//! mod_auth::links::send_invite(&state, &txn, user_id).await?;
//! txn.commit().await?;
//! ```

use rwfw_core::app::AppState;
use rwfw_core::jobs::JobConnection;
use rwfw_core::mail::{Address, Delivery, MailSendError};
use sea_orm::ConnectionTrait;
use uuid::Uuid;

use crate::accounts;
use crate::config::AuthConfig;
use crate::mail;
use crate::tokens::{self, Purpose};

/// Why a link was not sent.
#[derive(Debug)]
#[non_exhaustive]
pub enum LinkError {
    /// The feature is off in this app's config.
    Off,
    /// No account has this id.
    NoAccount,
    /// The account has a password: send it a reset.
    HasPassword,
    /// The account signs in by SSO.
    SsoAccount,
    /// The account's email is confirmed already.
    AlreadyConfirmed,
    /// The stored email is not an address.
    InvalidEmail,
    Mail(MailSendError),
    Db(anyhow::Error),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkError::Off => f.write_str("this link is off in the app's `auth` config"),
            LinkError::NoAccount => f.write_str("no account has this id"),
            LinkError::HasPassword => {
                f.write_str("the account has a password: send it a reset instead")
            }
            LinkError::SsoAccount => f.write_str("the account signs in by SSO"),
            LinkError::AlreadyConfirmed => f.write_str("the account's email is confirmed already"),
            LinkError::InvalidEmail => f.write_str("the account's email is not an address"),
            LinkError::Mail(error) => write!(f, "{error}"),
            LinkError::Db(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for LinkError {}

impl From<MailSendError> for LinkError {
    fn from(error: MailSendError) -> Self {
        LinkError::Mail(error)
    }
}

impl From<sea_orm::DbErr> for LinkError {
    fn from(error: sea_orm::DbErr) -> Self {
        LinkError::Db(error.into())
    }
}

impl From<anyhow::Error> for LinkError {
    fn from(error: anyhow::Error) -> Self {
        match error.downcast::<MailSendError>() {
            Ok(error) => LinkError::Mail(error),
            Err(error) => LinkError::Db(error),
        }
    }
}

/// The dead tokens go, on the pool, after the caller's transaction (SQLite's one connection is
/// the caller's until then).
fn sweep_later(state: &AppState) {
    let db = state.db.clone();
    tokio::spawn(async move {
        if let Err(error) = tokens::sweep(&db).await {
            tracing::warn!(error = %error, "Failed to sweep the dead auth tokens");
        }
    });
}

async fn locked<C: ConnectionTrait>(
    conn: &C,
    user_id: Uuid,
) -> Result<(accounts::Account, Address), LinkError> {
    let account = accounts::lock(conn, user_id)
        .await?
        .ok_or(LinkError::NoAccount)?;
    let to = Address::parse(&account.email).map_err(|_| LinkError::InvalidEmail)?;
    Ok((account, to))
}

/// The link that sets a password, to an account made without one
/// ([`accounts::create_without_password`]): `invite_ttl`, the mail `auth.invite`. Refused with
/// `invites` off, for an account with a password or an SSO identity.
pub async fn send_invite<C>(state: &AppState, conn: &C, user_id: Uuid) -> Result<(), LinkError>
where
    C: JobConnection + ConnectionTrait,
{
    let config = AuthConfig::from_state(state);
    if !config.invites {
        return Err(LinkError::Off);
    }
    let (account, to) = locked(conn, user_id).await?;
    if account.has_password() {
        return Err(LinkError::HasPassword);
    }
    if !accounts::identities(conn, user_id).await?.is_empty() {
        return Err(LinkError::SsoAccount);
    }
    let ttl = config.ttl(Purpose::Invite);
    let issued = tokens::issue(
        conn,
        Purpose::Invite,
        Some(account.id),
        &account.email,
        None,
        ttl,
    )
    .await?;
    let invite = mail::Invite {
        to,
        name: account.name.clone(),
        token: issued.token,
        expires_at: issued.expires_at,
    };
    state
        .mail
        .send_in(
            conn,
            Delivery::new(invite).expire_after(std::time::Duration::from_secs(ttl / 2)),
        )
        .await?;
    sweep_later(state);
    Ok(())
}

/// A reset link to the account, as "Forgot your password?" sends it, without the limits:
/// `auth.password_reset`. Refused with `password_reset` off.
pub async fn send_password_reset<C>(
    state: &AppState,
    conn: &C,
    user_id: Uuid,
) -> Result<(), LinkError>
where
    C: JobConnection + ConnectionTrait,
{
    if !AuthConfig::from_state(state).password_reset {
        return Err(LinkError::Off);
    }
    let (account, to) = locked(conn, user_id).await?;
    crate::jobs::send_reset(state, conn, &account, to).await?;
    sweep_later(state);
    Ok(())
}

/// A confirmation link to the account: `auth.email_confirmation`. Refused with the confirmation
/// off and for an account confirmed already.
pub async fn send_email_confirmation<C>(
    state: &AppState,
    conn: &C,
    user_id: Uuid,
) -> Result<(), LinkError>
where
    C: JobConnection + ConnectionTrait,
{
    if !AuthConfig::from_state(state).confirmation_on() {
        return Err(LinkError::Off);
    }
    let (account, to) = locked(conn, user_id).await?;
    if account.verified {
        return Err(LinkError::AlreadyConfirmed);
    }
    crate::jobs::send_confirmation(state, conn, &account, to).await?;
    sweep_later(state);
    Ok(())
}
