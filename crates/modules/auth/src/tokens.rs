//! The tokens of the links mod-auth mails (R22a): one table, `auth_tokens`, for six purposes.
//!
//! - The raw token has 32 random bytes (43 characters of base64url); the table keeps only its
//!   SHA-256.
//! - At most [`LIVE`] tokens of a purpose are alive for an owner (the account, or the email of a
//!   sign-up): a fourth one takes the oldest out.
//! - Spending one is a single `DELETE .. RETURNING`: two clicks at once spend it once.
//! - A token works for the address the account has now; the undo of a change of email
//!   (`email_revert`) is the exception, and belongs to the old address: no cleanup of "every
//!   token of the account" takes it.

use chrono::{DateTime, Utc};
use rwfw_core::auth::{email_key, random_token, token_hash};
use rwfw_core::sql::{Sql, get_time, sql};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, QueryResult};
use uuid::Uuid;

/// The live tokens a purpose keeps for one owner.
pub const LIVE: usize = 3;

/// What a token opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Purpose {
    /// "Forgot your password?", and the end of an undo.
    PasswordReset,
    /// A link the app sends to an account it made: it sets the password, or signs in when the
    /// app has no `password_login`.
    Invite,
    /// A sign-up in `required`: the account is made when the link is opened.
    Signup,
    /// The link that confirms the account's email.
    EmailConfirmation,
    /// The link to the new address of a change.
    EmailChange,
    /// The undo of a change, to the old address.
    EmailRevert,
    /// "Send me a link to sign in".
    Login,
}

impl Purpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Purpose::PasswordReset => "password_reset",
            Purpose::Invite => "invite",
            Purpose::Signup => "signup",
            Purpose::EmailConfirmation => "email_confirmation",
            Purpose::EmailChange => "email_change",
            Purpose::EmailRevert => "email_revert",
            Purpose::Login => "login",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "password_reset" => Purpose::PasswordReset,
            "invite" => Purpose::Invite,
            "signup" => Purpose::Signup,
            "email_confirmation" => Purpose::EmailConfirmation,
            "email_change" => Purpose::EmailChange,
            "email_revert" => Purpose::EmailRevert,
            "login" => Purpose::Login,
            _ => return None,
        })
    }
}

/// A token as stored.
#[derive(Debug, Clone)]
pub struct Token {
    pub id: Uuid,
    pub purpose: Purpose,
    /// Empty only for a sign-up.
    pub user_id: Option<Uuid>,
    /// The account's email when the token was made; a sign-up's email; the old address of an
    /// undo.
    pub email: String,
    pub email_key: String,
    /// A sign-up's `{name, password_hash}`, a change's `{new_email}`, an undo's
    /// `{old_email, new_email}`, a sign-in's `{return_to}`, an invite's `{from}`.
    pub data: serde_json::Value,
    pub expires_at: DateTime<Utc>,
}

impl Token {
    /// A text field of `data`.
    pub fn data_str(&self, field: &str) -> Option<&str> {
        self.data.get(field).and_then(serde_json::Value::as_str)
    }
}

/// A token just made: the raw value goes in the link, never in the table.
#[derive(Debug, Clone)]
pub struct Issued {
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

/// Make a token of `purpose` for `email` (and the account `user_id`), alive `ttl` seconds, and
/// keep the [`LIVE`] newest of its owner.
pub async fn issue(
    db: &impl ConnectionTrait,
    purpose: Purpose,
    user_id: Option<Uuid>,
    email: &str,
    data: Option<serde_json::Value>,
    ttl: u64,
) -> Result<Issued, DbErr> {
    let now = rwfw_core::clock::now();
    let expires_at = now + chrono::Duration::seconds(ttl as i64);
    let token = random_token();
    let hash = token_hash(&token);
    let id = Uuid::now_v7();
    let key = email_key(email);
    let email = email.to_string();
    let data = data.map(|data| data.to_string());
    let purpose_name = purpose.as_str();
    let created = Sql::time(now);
    let expires = Sql::time(expires_at);
    sql!(
        "INSERT INTO auth_tokens \
         (id, purpose, token_hash, user_id, email, email_key, data, created_at, expires_at) \
         VALUES ({id}, {purpose_name}, {hash}, {user_id}, {email}, {key}, {data}, {created}, \
         {expires})"
    )
    .execute(db)
    .await?;
    keep_newest(db, purpose, user_id, &key).await?;
    Ok(Issued { token, expires_at })
}

/// The owner's tokens of `purpose` past the [`LIVE`] newest go.
async fn keep_newest(
    db: &impl ConnectionTrait,
    purpose: Purpose,
    user_id: Option<Uuid>,
    key: &str,
) -> Result<(), DbErr> {
    let purpose_name = purpose.as_str();
    let rows =
        match user_id {
            Some(user_id) => sql!(
                "SELECT id FROM auth_tokens WHERE purpose = {purpose_name} AND user_id = {user_id} \
                 ORDER BY created_at DESC, id DESC"
            )
            .all(db)
            .await?,
            None => {
                sql!(
                    "SELECT id FROM auth_tokens WHERE purpose = {purpose_name} \
                 AND user_id IS NULL AND email_key = {key} ORDER BY created_at DESC, id DESC"
                )
                .all(db)
                .await?
            }
        };
    let old: Vec<Uuid> = rows
        .iter()
        .skip(LIVE)
        .map(|row| row.try_get::<Uuid>("", "id"))
        .collect::<Result<_, _>>()?;
    if !old.is_empty() {
        sql!("DELETE FROM auth_tokens WHERE id IN ({old:list})")
            .execute(db)
            .await?;
    }
    Ok(())
}

const COLUMNS: &str = "id, purpose, user_id, email, email_key, data, expires_at";

fn token_of(row: &QueryResult) -> Result<Token, DbErr> {
    let purpose: String = row.try_get("", "purpose")?;
    let data: Option<String> = row.try_get("", "data")?;
    Ok(Token {
        id: row.try_get("", "id")?,
        purpose: Purpose::parse(&purpose)
            .ok_or_else(|| DbErr::Custom(format!("auth_tokens.purpose `{purpose}`")))?,
        user_id: row.try_get("", "user_id")?,
        email: row.try_get("", "email")?,
        email_key: row.try_get("", "email_key")?,
        data: data
            .and_then(|data| serde_json::from_str(&data).ok())
            .unwrap_or(serde_json::Value::Null),
        expires_at: get_time(row, "expires_at")?
            .ok_or_else(|| DbErr::Custom("auth_tokens.expires_at is NULL".into()))?,
    })
}

/// The live token of one of `purposes`, without spending it: the GET of a link (a mail
/// client's link reader opens it too).
pub async fn find(
    db: &impl ConnectionTrait,
    raw: &str,
    purposes: &[Purpose],
) -> Result<Option<Token>, DbErr> {
    let hash = token_hash(raw);
    let now = Sql::now();
    let names: Vec<&str> = purposes.iter().map(|purpose| purpose.as_str()).collect();
    let row = sql!(
        "SELECT {COLUMNS:raw} FROM auth_tokens \
         WHERE token_hash = {hash} AND purpose IN ({names:list}) AND expires_at > {now}"
    )
    .optional(db)
    .await?;
    row.as_ref().map(token_of).transpose()
}

/// Spend the live token of one of `purposes`: one `DELETE`, so two requests at once spend it
/// once. `None` when it is not alive, spent, or of another purpose.
pub async fn spend(
    db: &impl ConnectionTrait,
    raw: &str,
    purposes: &[Purpose],
) -> Result<Option<Token>, DbErr> {
    let hash = token_hash(raw);
    let now = Sql::now();
    let names: Vec<&str> = purposes.iter().map(|purpose| purpose.as_str()).collect();
    let row = sql!(
        "DELETE FROM auth_tokens \
         WHERE token_hash = {hash} AND purpose IN ({names:list}) AND expires_at > {now} \
         RETURNING {COLUMNS:raw}"
    )
    .optional(db)
    .await?;
    row.as_ref().map(token_of).transpose()
}

/// Take out the token of a link, spent or not: the `failed` of a mail that did not arrive.
pub async fn forget(db: &impl ConnectionTrait, raw: &str) -> Result<(), DbErr> {
    let hash = token_hash(raw);
    sql!("DELETE FROM auth_tokens WHERE token_hash = {hash}")
        .execute(db)
        .await?;
    Ok(())
}

/// Every token of the account but its undo (`email_revert`), which belongs to the old address.
pub async fn forget_account(db: &impl ConnectionTrait, user_id: Uuid) -> Result<(), DbErr> {
    sql!("DELETE FROM auth_tokens WHERE user_id = {user_id} AND purpose <> 'email_revert'")
        .execute(db)
        .await?;
    Ok(())
}

/// Every token of the account, its undo included: the undo itself.
pub async fn forget_all(db: &impl ConnectionTrait, user_id: Uuid) -> Result<(), DbErr> {
    sql!("DELETE FROM auth_tokens WHERE user_id = {user_id}")
        .execute(db)
        .await?;
    Ok(())
}

/// The account's tokens of `purpose`.
pub async fn forget_purpose(
    db: &impl ConnectionTrait,
    user_id: Uuid,
    purpose: Purpose,
) -> Result<(), DbErr> {
    let purpose_name = purpose.as_str();
    sql!("DELETE FROM auth_tokens WHERE user_id = {user_id} AND purpose = {purpose_name}")
        .execute(db)
        .await?;
    Ok(())
}

/// The sign-ups of an email.
pub async fn forget_signups(db: &impl ConnectionTrait, key: &str) -> Result<(), DbErr> {
    sql!("DELETE FROM auth_tokens WHERE purpose = 'signup' AND email_key = {key}")
        .execute(db)
        .await?;
    Ok(())
}

/// Whether the account has a live token of `purpose`.
pub async fn has_live(
    db: &impl ConnectionTrait,
    user_id: Uuid,
    purpose: Purpose,
) -> Result<bool, DbErr> {
    let purpose_name = purpose.as_str();
    let now = Sql::now();
    Ok(sql!(
        "SELECT 1 AS one FROM auth_tokens \
         WHERE user_id = {user_id} AND purpose = {purpose_name} AND expires_at > {now}"
    )
    .optional(db)
    .await?
    .is_some())
}

/// How many live tokens of `purpose` the account has, made after `since` when it is given.
pub async fn live(
    db: &impl ConnectionTrait,
    user_id: Uuid,
    purpose: Purpose,
    since: Option<DateTime<Utc>>,
) -> Result<usize, DbErr> {
    let purpose_name = purpose.as_str();
    let now = Sql::now();
    let since = Sql::time(since.unwrap_or(DateTime::UNIX_EPOCH));
    Ok(sql!(
        "SELECT id FROM auth_tokens WHERE user_id = {user_id} AND purpose = {purpose_name} \
         AND expires_at > {now} AND created_at > {since}"
    )
    .all(db)
    .await?
    .len())
}

/// Whether a live undo holds the address `key`: it counts as in use for a sign-up, an SSO
/// account, a change and `create_without_password`, so who changed the email cannot take the
/// old address to block the undo.
pub async fn reserved(db: &impl ConnectionTrait, key: &str) -> Result<bool, DbErr> {
    let now = Sql::now();
    Ok(sql!(
        "SELECT 1 AS one FROM auth_tokens \
         WHERE purpose = 'email_revert' AND email_key = {key} AND expires_at > {now}"
    )
    .optional(db)
    .await?
    .is_some())
}

/// Take out up to 100 dead tokens, on the pool and out of the caller's transaction: the job and
/// the `links` functions run it, never a request.
pub async fn sweep(db: &sea_orm::DatabaseConnection) -> Result<u64, DbErr> {
    let now = Sql::now();
    match db.get_database_backend() {
        DatabaseBackend::Postgres => {
            sql!(
                "DELETE FROM auth_tokens WHERE id IN (SELECT id FROM auth_tokens \
                 WHERE expires_at <= {now} LIMIT 100 FOR UPDATE SKIP LOCKED)"
            )
            .execute(db)
            .await
        }
        _ => {
            sql!(
                "DELETE FROM auth_tokens WHERE id IN (SELECT id FROM auth_tokens \
                 WHERE expires_at <= {now} LIMIT 100)"
            )
            .execute(db)
            .await
        }
    }
}

/// Hold the email `key` until the transaction ends: making an account and changing to an email
/// take it, then check again that no account has the key. Postgres only; SQLite's pool of one
/// connection already runs the transactions one at a time.
pub async fn lock_key(db: &impl ConnectionTrait, key: &str) -> Result<(), DbErr> {
    if db.get_database_backend() != DatabaseBackend::Postgres {
        return Ok(());
    }
    let hash = token_hash(&format!("auth.email:{key}"));
    let bits = u64::from_str_radix(&hash[..16], 16).unwrap_or_default() as i64;
    sql!("SELECT pg_advisory_xact_lock({bits})")
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Purpose;

    #[test]
    fn a_purpose_reads_its_own_name() {
        for purpose in [
            Purpose::PasswordReset,
            Purpose::Invite,
            Purpose::Signup,
            Purpose::EmailConfirmation,
            Purpose::EmailChange,
            Purpose::EmailRevert,
            Purpose::Login,
        ] {
            assert_eq!(Purpose::parse(purpose.as_str()), Some(purpose));
        }
        assert_eq!(Purpose::parse("session"), None);
    }
}
