//! Blocking an account (R40): the person comes in by no door, and nothing of theirs goes on
//! working, until someone lets them back.
//!
//! The rule is the core's (`rwfw_core::auth`): whoever is blocked is nobody, by a session, by an
//! id and by an API token, so a door of the app needs nothing new. Here is what blocks, and what
//! goes with it. The guide is `docs/AUTH.md`, "Blocking an account".

use rwfw_core::app::AppState;
use rwfw_core::jobs::JobConnection;
use rwfw_core::sql::{Sql, sql};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr};
use uuid::Uuid;

use crate::{accounts, guests, tokens};

/// Who blocks an account, and why. The person sees neither.
#[derive(Debug, Clone)]
pub struct Block {
    by: String,
    why: String,
}

impl Block {
    pub fn by(who: impl Into<String>, why: impl Into<String>) -> Self {
        Self {
            by: who.into(),
            why: why.into(),
        }
    }
}

/// Why an account was not blocked, or not let back.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BlockError {
    #[error("no account has this id")]
    NoAccount,
    #[error("it is the last account with the role `admin` that is not blocked")]
    LastAdmin,
    #[error("say who does it and why")]
    NoReason,
    #[error("{0:#}")]
    Db(anyhow::Error),
}

impl From<DbErr> for BlockError {
    fn from(error: DbErr) -> Self {
        BlockError::Db(error.into())
    }
}

impl From<anyhow::Error> for BlockError {
    fn from(error: anyhow::Error) -> Self {
        BlockError::Db(error)
    }
}

/// Block an account, in the caller's transaction: its sessions, its links, its personal API tokens
/// and the guest accesses with it behind end, and its open pages stop. None of these comes back
/// with [`unblock`]. `false` when it was blocked already, and then who and why stay as they were.
///
/// Refused for the last account with the role `admin` that is not blocked.
///
/// ```ignore
/// let tx = state.db.begin().await?;
/// accounts::block(&state, &tx, person, Block::by(&operator.email, "a disputed charge")).await?;
/// tx.commit().await?;
/// ```
pub async fn block<C>(
    state: &AppState,
    conn: &C,
    user_id: Uuid,
    block: Block,
) -> Result<bool, BlockError>
where
    C: JobConnection + ConnectionTrait,
{
    let blocked = shut(conn, user_id, &block).await?;
    if blocked {
        accounts::credentials_changed(state, conn, user_id).await?;
    }
    Ok(blocked)
}

/// [`block`] without the notice to the open pages: a command has no bus.
pub(crate) async fn shut(
    conn: &impl ConnectionTrait,
    user_id: Uuid,
    block: &Block,
) -> Result<bool, BlockError> {
    let (by, why) = (block.by.trim(), block.why.trim());
    if by.is_empty() || why.is_empty() {
        return Err(BlockError::NoReason);
    }
    let why: String = why.chars().take(500).collect();
    // The admins first, in one order: two of them who block each other wait here, and the second
    // finds itself the last.
    let last_admin = is_admin(conn, user_id).await? && {
        let admins = lock_admins(conn).await?;
        !admins.iter().any(|admin| *admin != user_id)
    };
    let account = accounts::lock(conn, user_id)
        .await?
        .ok_or(BlockError::NoAccount)?;
    if account.blocked {
        return Ok(false);
    }
    if last_admin {
        return Err(BlockError::LastAdmin);
    }
    let now = Sql::now();
    sql!(
        "UPDATE auth_users SET blocked_at = {now}, blocked_by = {by}, blocked_reason = {why}, \
         updated_at = {now} WHERE id = {user_id}"
    )
    .execute(conn)
    .await?;
    // The accesses before the sessions, the order of who opens a guest's link and signs out.
    guests::revoke_account(conn, &account).await?;
    rwfw_core::auth::revoke_sessions(conn, user_id, None).await?;
    rwfw_core::auth::mark_credentials_changed(conn, user_id).await?;
    tokens::forget_account(conn, user_id).await?;
    tracing::info!(user_id = %user_id, by, "Account blocked");
    Ok(true)
}

/// Let a blocked account back, in the caller's transaction: the person signs in as before, with the
/// same password, provider and second factor. What someone got meanwhile, which opened nothing, goes:
/// the sessions, the links, the guest accesses, and whatever is compared with
/// `credentials_changed_at`. `false` when it was not blocked.
pub async fn unblock(
    conn: &impl ConnectionTrait,
    user_id: Uuid,
    by: &str,
) -> Result<bool, BlockError> {
    let by = by.trim();
    if by.is_empty() {
        return Err(BlockError::NoReason);
    }
    let account = accounts::lock(conn, user_id)
        .await?
        .ok_or(BlockError::NoAccount)?;
    if !account.blocked {
        return Ok(false);
    }
    let now = Sql::now();
    sql!(
        "UPDATE auth_users SET blocked_at = NULL, blocked_by = NULL, blocked_reason = NULL, \
         updated_at = {now} WHERE id = {user_id}"
    )
    .execute(conn)
    .await?;
    guests::revoke_account(conn, &account).await?;
    rwfw_core::auth::revoke_sessions(conn, user_id, None).await?;
    rwfw_core::auth::mark_credentials_changed(conn, user_id).await?;
    tokens::forget_account(conn, user_id).await?;
    tracing::info!(user_id = %user_id, by, "Account let back");
    Ok(true)
}

async fn is_admin(conn: &impl ConnectionTrait, user_id: Uuid) -> Result<bool, DbErr> {
    Ok(sql!(
        "SELECT 1 AS one FROM auth_user_roles ur JOIN auth_roles r ON r.id = ur.role_id \
         WHERE ur.user_id = {user_id} AND r.name = 'admin'"
    )
    .optional(conn)
    .await?
    .is_some())
}

/// The accounts with the role `admin` that are not blocked, locked in the order of their ids.
async fn lock_admins(conn: &impl ConnectionTrait) -> Result<Vec<Uuid>, DbErr> {
    let lock = match conn.get_database_backend() {
        DatabaseBackend::Postgres => " FOR UPDATE",
        _ => "",
    };
    sql!(
        "SELECT u.id FROM auth_users u WHERE u.blocked_at IS NULL AND EXISTS \
         (SELECT 1 FROM auth_user_roles ur JOIN auth_roles r ON r.id = ur.role_id \
          WHERE ur.user_id = u.id AND r.name = 'admin') \
         ORDER BY u.id{lock:raw}"
    )
    .all(conn)
    .await?
    .iter()
    .map(|row| row.try_get("", "id"))
    .collect()
}
