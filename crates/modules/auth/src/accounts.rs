//! The accounts of mod-auth as its flows see them, and the public API to make one without a
//! password (`create_without_password`, for an invite).
//!
//! Every flow that changes an account starts with [`lock`]: `SELECT .. FOR UPDATE` on Postgres,
//! then it reads the email, the password and the mark again. Making an account and changing an
//! email take the lock of the email's key too ([`crate::tokens::lock_key`]).

use rwfw_core::app::AppState;
use rwfw_core::auth::{email_key, email_to_store};
use rwfw_core::jobs::JobConnection;
use rwfw_core::sql::{Sql, get_bool, sql};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, QueryResult};
use uuid::Uuid;

pub use crate::blocking::{Block, BlockError, block, unblock};

/// An account, as a flow reads it.
#[derive(Debug, Clone)]
pub struct Account {
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub password_hash: Option<String>,
    /// `email_verified_at` is set.
    pub verified: bool,
    /// `blocked_at` is set ([`block`]).
    pub blocked: bool,
}

impl Account {
    pub fn has_password(&self) -> bool {
        self.password_hash.is_some()
    }

    pub fn email_key(&self) -> String {
        email_key(&self.email)
    }
}

/// Why `create_without_password` refused.
#[derive(Debug)]
#[non_exhaustive]
pub enum AccountError {
    /// An account has this email (by its canonical form), or the undo of a change holds it.
    EmailTaken,
    /// Not an email address.
    InvalidEmail,
    Db(anyhow::Error),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccountError::EmailTaken => f.write_str("an account already uses this email"),
            AccountError::InvalidEmail => f.write_str("not an email address"),
            AccountError::Db(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for AccountError {}

impl From<DbErr> for AccountError {
    fn from(error: DbErr) -> Self {
        AccountError::Db(error.into())
    }
}

impl From<anyhow::Error> for AccountError {
    fn from(error: anyhow::Error) -> Self {
        AccountError::Db(error)
    }
}

/// Make an account with no password, no SSO identity and no mark: the account an admin or an
/// invite makes for someone else. Send it [`crate::links::send_invite`] in the same
/// transaction.
///
/// ```ignore
/// let txn = state.db.begin().await?;
/// let user_id = mod_auth::accounts::create_without_password(&txn, "Ana", "ana@example.com").await?;
/// mod_auth::links::send_invite(&state, &txn, user_id).await?;
/// txn.commit().await?;
/// ```
pub async fn create_without_password(
    conn: &impl ConnectionTrait,
    name: &str,
    email: &str,
) -> Result<Uuid, AccountError> {
    if !validator::ValidateEmail::validate_email(&email.trim()) {
        return Err(AccountError::InvalidEmail);
    }
    let key = email_key(email);
    crate::tokens::lock_key(conn, &key).await?;
    if key_taken(conn, &key).await? {
        return Err(AccountError::EmailTaken);
    }
    Ok(insert(conn, name, email, None, false).await?)
}

const COLUMNS: &str = "id, name, email, password_hash, email_verified_at IS NOT NULL AS email_verified, \
     blocked_at IS NOT NULL AS blocked";

fn account_of(row: &QueryResult) -> Result<Account, DbErr> {
    Ok(Account {
        id: row.try_get("", "id")?,
        name: row.try_get("", "name")?,
        email: row.try_get("", "email")?,
        password_hash: row.try_get("", "password_hash")?,
        verified: get_bool(row, "email_verified")?,
        blocked: get_bool(row, "blocked")?,
    })
}

/// The account, without a lock.
pub async fn load(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Account>, DbErr> {
    let row = sql!("SELECT {COLUMNS:raw} FROM auth_users WHERE id = {id}")
        .optional(db)
        .await?;
    row.as_ref().map(account_of).transpose()
}

/// The account, locked until the transaction ends (Postgres; SQLite's one connection already
/// runs the transactions one at a time).
pub async fn lock(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Account>, DbErr> {
    let row = match db.get_database_backend() {
        DatabaseBackend::Postgres => {
            sql!("SELECT {COLUMNS:raw} FROM auth_users WHERE id = {id} FOR UPDATE")
                .optional(db)
                .await?
        }
        _ => {
            sql!("SELECT {COLUMNS:raw} FROM auth_users WHERE id = {id}")
                .optional(db)
                .await?
        }
    };
    row.as_ref().map(account_of).transpose()
}

/// The account of a typed email, by its canonical form (`rwfw_core::auth::email_key`).
pub async fn find(db: &impl ConnectionTrait, email: &str) -> anyhow::Result<Option<Account>> {
    match rwfw_core::auth::find_user_id_by_email_key(db, email).await? {
        Some(id) => Ok(load(db, id).await?),
        None => Ok(None),
    }
}

/// Whether an account has the email `key`, or the undo of a change holds it.
pub async fn key_taken(db: &impl ConnectionTrait, key: &str) -> anyhow::Result<bool> {
    Ok(!rwfw_core::auth::users_with_email_key(db, key)
        .await?
        .is_empty()
        || crate::tokens::reserved(db, key).await?)
}

/// Whether the first account of the app gets the role `admin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum First {
    IsAdmin,
    IsAsTheOthers,
}

/// Make an account: the email with its domain in the canonical form, the mark when `verified`.
/// The first account of the app gets the role `admin`.
pub async fn insert(
    db: &impl ConnectionTrait,
    name: &str,
    email: &str,
    password_hash: Option<&str>,
    verified: bool,
) -> anyhow::Result<Uuid> {
    insert_with(db, name, email, password_hash, verified, First::IsAdmin).await
}

/// [`insert`], which says what the first account of the app gets.
pub(crate) async fn insert_with(
    db: &impl ConnectionTrait,
    name: &str,
    email: &str,
    password_hash: Option<&str>,
    verified: bool,
    first: First,
) -> anyhow::Result<Uuid> {
    let first = first == First::IsAdmin && rwfw_core::auth::user_count(db).await? == 0;
    let id = Uuid::new_v4();
    let email = email_to_store(email);
    let name = name.trim().to_string();
    let password_hash = password_hash.map(str::to_string);
    let now = rwfw_core::clock::now();
    let verified_at = verified.then_some(now);
    let created = Sql::time(now);
    let verified_at = match verified_at {
        Some(at) => Sql::time(at),
        None => sql!("NULL"),
    };
    sql!(
        "INSERT INTO auth_users \
         (id, name, email, password_hash, email_verified_at, created_at, updated_at) \
         VALUES ({id}, {name}, {email}, {password_hash}, {verified_at}, {created}, {created})"
    )
    .execute(db)
    .await?;
    if first {
        rwfw_core::auth::assign_role(db, id, "admin").await?;
    }
    tracing::info!(user_id = %id, "User registered");
    Ok(id)
}

/// An SSO identity of an account.
#[derive(Debug, Clone)]
pub struct Identity {
    pub id: Uuid,
    pub provider: String,
    /// The email the provider gave at the last sign-in, and whether it confirmed it.
    pub email: Option<String>,
    pub email_verified: bool,
}

impl Identity {
    /// The provider confirmed this identity for `account`. While nobody proved the account's
    /// mailbox, only the account's own address counts: a stranger who made the account by SSO may
    /// change the email at the provider for one of theirs, which it confirms.
    pub fn confirms(&self, account: &Account) -> bool {
        self.email_verified
            && (account.verified
                || self.email.as_deref().map(email_key) == Some(account.email_key()))
    }
}

pub async fn identities(db: &impl ConnectionTrait, user_id: Uuid) -> Result<Vec<Identity>, DbErr> {
    let rows = sql!(
        "SELECT id, provider, email, email_verified FROM auth_oauth_identities \
         WHERE user_id = {user_id} ORDER BY provider"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(Identity {
                id: row.try_get("", "id")?,
                provider: row.try_get("", "provider")?,
                email: row.try_get("", "email")?,
                email_verified: get_bool(row, "email_verified")?,
            })
        })
        .collect()
}

/// Set the account's password hash (`None` takes it out).
pub async fn set_password(
    db: &impl ConnectionTrait,
    user_id: Uuid,
    password_hash: Option<&str>,
) -> Result<(), DbErr> {
    let password_hash = password_hash.map(str::to_string);
    let now = Sql::now();
    sql!(
        "UPDATE auth_users SET password_hash = {password_hash}, updated_at = {now} \
         WHERE id = {user_id}"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Give the account `email` (its domain in the canonical form), proved now: a change of email,
/// or the undo of one. Who calls holds the account's lock and the key's.
///
/// On a blocked account, the guest accesses given to that email end, as the block does with the
/// ones of the email it finds.
pub async fn set_email(db: &impl ConnectionTrait, user_id: Uuid, email: &str) -> Result<(), DbErr> {
    let email = email_to_store(email);
    let now = Sql::now();
    sql!(
        "UPDATE auth_users SET email = {email}, email_verified_at = {now}, updated_at = {now} \
         WHERE id = {user_id}"
    )
    .execute(db)
    .await?;
    if let Some(account) = load(db, user_id).await?.filter(|account| account.blocked) {
        crate::guests::revoke_account(db, &account).await?;
    }
    Ok(())
}

/// Take every SSO identity of the account out: the undo of a change of email, since who changed
/// it may have linked a provider of their own.
pub async fn forget_identities(db: &impl ConnectionTrait, user_id: Uuid) -> Result<(), DbErr> {
    sql!("DELETE FROM auth_oauth_identities WHERE user_id = {user_id}")
        .execute(db)
        .await?;
    Ok(())
}

/// What else goes when an account proves its mailbox: the identities whose provider did not
/// confirm the email, and the other sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct Proof<'a> {
    /// The session that stays: the one of the request that proved it.
    pub keep_session: Option<&'a str>,
    /// The account signs in another way from now on (a link to its mailbox): the unconfirmed
    /// identities go even when they are all it has.
    pub other_way_in: bool,
}

/// The account proved its mailbox (a link, an SSO provider that confirmed the email, a change of
/// email, a support command), in the caller's transaction, with the account locked:
///
/// - the mark, when it had none;
/// - the identities whose provider did not confirm the email ([`Identity::confirms`]) go, also the
///   ones of the provider that proved it: a stranger may have planted one there. When they are the
///   only way in (no password, no other identity and no `proof.other_way_in`), they stay and become
///   confirmed: the mailbox was proved another way;
/// - every other session goes and `credentials_changed_at` is written: the session of whoever
///   planted an identity does not outlive it;
/// - on a blocked account, the guest accesses given to the email end: the block left them, since
///   nobody had confirmed it.
///
/// The caller calls [`credentials_changed`] after it.
pub async fn proved(
    db: &impl ConnectionTrait,
    user_id: Uuid,
    proof: Proof<'_>,
) -> anyhow::Result<()> {
    let Some(account) = load(db, user_id).await? else {
        return Ok(());
    };
    let now = Sql::now();
    sql!(
        "UPDATE auth_users SET email_verified_at = COALESCE(email_verified_at, {now}) \
         WHERE id = {user_id}"
    )
    .execute(db)
    .await?;
    if account.blocked {
        // A copy: what follows compares with the account as it was before the proof.
        let proved = Account {
            verified: true,
            ..account.clone()
        };
        crate::guests::revoke_account(db, &proved).await?;
    }
    let identities = identities(db, user_id).await?;
    let unconfirmed: Vec<&Identity> = identities
        .iter()
        .filter(|identity| !identity.confirms(&account))
        .collect();
    // Without a password and without an identity that stays, the unconfirmed ones are the only
    // way in: they stay, confirmed.
    let only_way_in =
        !proof.other_way_in && !account.has_password() && unconfirmed.len() == identities.len();
    for identity in unconfirmed {
        let id = identity.id;
        if only_way_in {
            let yes = true;
            sql!("UPDATE auth_oauth_identities SET email_verified = {yes} WHERE id = {id}")
                .execute(db)
                .await?;
        } else {
            sql!("DELETE FROM auth_oauth_identities WHERE id = {id}")
                .execute(db)
                .await?;
        }
    }
    rwfw_core::auth::revoke_sessions(db, user_id, proof.keep_session).await?;
    rwfw_core::auth::mark_credentials_changed(db, user_id).await?;
    Ok(())
}

/// What follows a change of credentials (`credentials_changed_at`), in its transaction:
/// [`sessions_revoked`], and the notice of the API tokens the account saw (R35).
pub async fn credentials_changed<C>(state: &AppState, db: &C, user_id: Uuid) -> anyhow::Result<()>
where
    C: JobConnection + ConnectionTrait,
{
    sessions_revoked(&state.bus, db, user_id).await?;
    rwfw_core::api_tokens::notify_review(state, db, user_id).await;
    Ok(())
}

/// `auth.sessions_revoked`, in the transaction that signed the account out: a hint for the open
/// connections. The truth is `credentials_changed_at`.
pub async fn sessions_revoked(
    bus: &rwfw_core::bus::Bus,
    db: &impl ConnectionTrait,
    user_id: Uuid,
) -> anyhow::Result<()> {
    bus.publish_in(
        db,
        rwfw_core::bus::Message::new("auth.sessions_revoked", user_id),
    )
    .await?;
    Ok(())
}

/// `n***@x.com`: the first letter and the domain.
pub fn masked(email: &str) -> String {
    match email.rsplit_once('@') {
        Some((local, domain)) => {
            let first: String = local.chars().take(1).collect();
            format!("{first}***@{domain}")
        }
        None => "***".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::masked;

    #[test]
    fn a_masked_email_keeps_the_first_letter_and_the_domain() {
        assert_eq!(masked("nina@example.com"), "n***@example.com");
        assert_eq!(masked("Ána@x.com"), "Á***@x.com");
        assert_eq!(masked("plain"), "***");
    }
}
