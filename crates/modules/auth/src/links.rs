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
    /// The account is blocked ([`accounts::block`]).
    Blocked,
    /// The stored email is not an address.
    InvalidEmail,
    /// The account got as many invites as a day takes (three): the ones it has still work.
    TooMany,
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
            LinkError::Blocked => f.write_str("the account is blocked"),
            LinkError::InvalidEmail => f.write_str("the account's email is not an address"),
            LinkError::TooMany => {
                f.write_str("the account got three invites in a day, and they still work")
            }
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
    if account.blocked {
        return Err(LinkError::Blocked);
    }
    let to = Address::parse(&account.email).map_err(|_| LinkError::InvalidEmail)?;
    Ok((account, to))
}

/// The link of an account the app made ([`accounts::create_without_password`]): `invite_ttl`, the
/// mail `auth.invite`. It sets the account's password; in an app without `password_login` it signs
/// in, and then it is the account's first way in: refused once the account is confirmed. Refused
/// with `invites` off, for an account with a password or an SSO identity, and for the fourth invite
/// in 24 hours.
pub async fn send_invite<C>(state: &AppState, conn: &C, user_id: Uuid) -> Result<(), LinkError>
where
    C: JobConnection + ConnectionTrait,
{
    invite(state, conn, user_id, None).await
}

/// [`send_invite`], saying who invites: "Marina, of Studio North". The mail and the page of an
/// invite that signs in show it, as plain text of up to 120 characters; a text with the address of a
/// site is left out.
pub async fn send_invite_from<C>(
    state: &AppState,
    conn: &C,
    user_id: Uuid,
    from: &str,
) -> Result<(), LinkError>
where
    C: JobConnection + ConnectionTrait,
{
    invite(state, conn, user_id, plain(from)).await
}

/// A text someone typed, for a mail to an address nobody proved: one line, short, and no address of
/// a site (`https://a.test`, `a.test/b`, `x@a.test`), which a mail client would turn into a link.
pub(crate) fn plain(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let address = |word: &str| {
        word.contains("://")
            || word
                .split('.')
                .skip(1)
                .any(|after| after.chars().take_while(|c| c.is_alphabetic()).count() >= 2)
    };
    if text.is_empty() || text.split(' ').any(address) {
        return None;
    }
    Some(text.chars().take(120).collect())
}

async fn invite<C>(
    state: &AppState,
    conn: &C,
    user_id: Uuid,
    from: Option<String>,
) -> Result<(), LinkError>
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
    let signs_in = config.invite_page_on();
    if signs_in && account.verified {
        return Err(LinkError::AlreadyConfirmed);
    }
    let day = rwfw_core::clock::now() - chrono::Duration::hours(24);
    if tokens::live(conn, account.id, Purpose::Invite, Some(day)).await? >= tokens::LIVE {
        return Err(LinkError::TooMany);
    }
    let ttl = config.ttl(Purpose::Invite);
    let issued = tokens::issue(
        conn,
        Purpose::Invite,
        Some(account.id),
        &account.email,
        from.as_ref()
            .map(|from| serde_json::json!({ "from": from })),
        ttl,
    )
    .await?;
    let invite = mail::Invite {
        to,
        name: account.name.clone(),
        token: issued.token,
        expires_at: issued.expires_at,
        signs_in,
        from,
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

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn a_text_becomes_one_line() {
        assert_eq!(
            plain("  Marina,\r\nof\n\tStudio   North ").as_deref(),
            Some("Marina, of Studio North")
        );
    }

    #[test]
    fn an_empty_text_or_one_with_a_site_is_left_out() {
        for text in [
            "",
            " \n\t ",
            "https://evil.test",
            "go to HTTP://evil.test now",
            "ftp://evil.test",
            "www.evil.test",
            "see WWW.evil.test",
            "evil.test",
            "go to evil.test/b",
            "write to x@evil.test",
        ] {
            assert_eq!(plain(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_dot_of_an_abbreviation_is_not_a_site() {
        assert_eq!(
            plain("Dr. J.R. Silva, 2.5 km away.").as_deref(),
            Some("Dr. J.R. Silva, 2.5 km away.")
        );
    }

    #[test]
    fn a_long_text_is_cut_at_120_characters_and_not_bytes() {
        assert_eq!(plain(&"é".repeat(500)), Some("é".repeat(120)));
        assert_eq!(plain(&"a".repeat(120)), Some("a".repeat(120)));
    }

    #[test]
    fn markup_is_kept_for_the_template_to_escape() {
        assert_eq!(plain("<script>").as_deref(), Some("<script>"));
    }
}
