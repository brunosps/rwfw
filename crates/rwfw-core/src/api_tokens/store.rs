//! The SQL of `rwfw_api_tokens`. A value comes here as its SHA-256, never raw.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, QueryResult};
use uuid::Uuid;

use super::kind::Target;
use crate::auth::PASSED_SECOND_FACTOR;
use crate::sql::{Sql, get_bool, get_time, sql, time_of};

/// A token as a request uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) target: Target,
    pub(crate) role: String,
    pub(crate) owner: Option<Uuid>,
    pub(crate) created_by: Option<Uuid>,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) last_used_at: Option<DateTime<Utc>>,
}

/// A token found by a value, with what says whether it still serves.
#[derive(Debug)]
pub(crate) struct Found {
    pub(crate) key: Key,
    /// The value is the current one, or the one before it within its hours.
    pub(crate) value_lives: bool,
    /// The account of the owner is there, and is not blocked.
    pub(crate) owner_found: bool,
    pub(crate) owner_verified: bool,
    /// The owner's `credentials_changed_at` is the one of when the value was shown.
    pub(crate) mark_kept: bool,
}

fn key_of(row: &QueryResult) -> Result<Key, DbErr> {
    Ok(Key {
        id: row.try_get("", "id")?,
        name: row.try_get("", "name")?,
        target: Target {
            tenant: row.try_get("", "tenant_id")?,
            kind: row.try_get("", "resource_kind")?,
            id: row.try_get("", "resource_id")?,
        },
        role: row.try_get("", "role")?,
        owner: row.try_get("", "user_id")?,
        created_by: row.try_get("", "created_by")?,
        expires_at: time_of(row, "expires_at")?,
        last_used_at: get_time(row, "last_used_at")?,
    })
}

/// The token of the value whose hash is `hash`, with the account of its owner, in one read. The
/// times and the marks compare in SQL, where both come from the same column type.
pub(crate) async fn find(db: &impl ConnectionTrait, hash: &str) -> Result<Option<Found>, DbErr> {
    let now = Sql::now();
    let row = sql!(
        "SELECT t.id, t.name, t.tenant_id, t.resource_kind, t.resource_id, t.role, t.user_id, \
                t.created_by, t.expires_at, t.last_used_at, \
                (t.token_hash = {hash} OR t.previous_expires_at > {now}) IS TRUE AS value_lives, \
                (u.id IS NOT NULL AND u.blocked_at IS NULL) AS owner_found, \
                u.email_verified_at IS NOT NULL AS owner_verified, \
                (CASE WHEN t.token_hash = {hash} THEN t.secret_mark ELSE t.previous_mark END) \
                    IS NOT DISTINCT FROM u.credentials_changed_at AS mark_kept \
           FROM rwfw_api_tokens t LEFT JOIN auth_users u ON u.id = t.user_id \
          WHERE t.revoked_at IS NULL AND (t.token_hash = {hash} OR t.previous_hash = {hash})"
    )
    .optional(db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some(Found {
        key: key_of(&row)?,
        value_lives: get_bool(&row, "value_lives")?,
        owner_found: get_bool(&row, "owner_found")?,
        owner_verified: get_bool(&row, "owner_verified")?,
        mark_kept: get_bool(&row, "mark_kept")?,
    }))
}

fn is_postgres(db: &impl ConnectionTrait) -> bool {
    db.get_database_backend() == DatabaseBackend::Postgres
}

/// Hold the owner's account and the token until the transaction ends, in the order every flow
/// takes them, so a revocation and a change of password wait for the commit that is about to
/// happen. Nothing on SQLite, whose one connection runs the transactions one at a time.
pub(crate) async fn hold(db: &impl ConnectionTrait, key: &Key) -> Result<(), DbErr> {
    if !is_postgres(db) {
        return Ok(());
    }
    if let Some(owner) = key.owner {
        sql!("SELECT 1 AS held FROM auth_users WHERE id = {owner} FOR SHARE")
            .optional(db)
            .await?;
    }
    let id = key.id;
    sql!("SELECT 1 AS held FROM rwfw_api_tokens WHERE id = {id} FOR SHARE")
        .optional(db)
        .await?;
    Ok(())
}

/// Write the last use, at most once in five minutes. It never waits: a row a writing request
/// holds is skipped, since whoever waited here would hold a connection of the pool.
pub(crate) async fn touch(db: &impl ConnectionTrait, key: &Key) -> Result<(), DbErr> {
    let now = crate::clock::now();
    let stale = now - chrono::Duration::minutes(5);
    if key.last_used_at.is_some_and(|used| used > stale) {
        return Ok(());
    }
    let skip = if is_postgres(db) {
        " FOR NO KEY UPDATE SKIP LOCKED"
    } else {
        ""
    };
    let (id, now, stale) = (key.id, Sql::time(now), Sql::time(stale));
    sql!(
        "UPDATE rwfw_api_tokens SET last_used_at = {now} WHERE id IN \
         (SELECT id FROM rwfw_api_tokens WHERE id = {id} \
             AND (last_used_at IS NULL OR last_used_at <= {stale}){skip:raw})"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Lock the account of `user` and say whether the session `session` (its hash) is still theirs:
/// what every write of a person starts with, so a change of password that is running is waited for.
pub(super) async fn session_lives(
    tx: &impl ConnectionTrait,
    user: Uuid,
    session: &str,
) -> Result<bool, DbErr> {
    let lock = if is_postgres(tx) {
        " FOR NO KEY UPDATE"
    } else {
        ""
    };
    sql!("SELECT 1 AS held FROM auth_users WHERE id = {user}{lock:raw}")
        .optional(tx)
        .await?;
    let now = Sql::now();
    Ok(sql!(
        "SELECT 1 AS lives FROM auth_sessions \
          WHERE token = {session} AND user_id = {user} AND expires_at > {now} \
            AND {PASSED_SECOND_FACTOR:raw}"
    )
    .optional(tx)
    .await?
    .is_some())
}

/// One at a time for a resource: two creations count and compare names after each other, and
/// whoever ends all the tokens of one waits for a creation that is running.
pub(super) async fn lock_target(tx: &impl ConnectionTrait, target: &Target) -> Result<(), DbErr> {
    if !is_postgres(tx) {
        return Ok(());
    }
    let name = format!(
        "rwfw_api_tokens\u{1f}{}\u{1f}{}\u{1f}{}",
        target.tenant, target.kind, target.id
    );
    sql!("SELECT pg_advisory_xact_lock(hashtextextended({name}, 0))")
        .optional(tx)
        .await?;
    Ok(())
}

/// How many live tokens are on `target`, and how many of them are `owner`'s.
pub(super) async fn count(
    tx: &impl ConnectionTrait,
    target: &Target,
    owner: Uuid,
) -> Result<(u64, u64), DbErr> {
    let now = Sql::now();
    let on = on(target);
    let row = sql!(
        "SELECT COUNT(*) AS every, COUNT(CASE WHEN t.user_id = {owner} THEN 1 END) AS theirs \
           FROM rwfw_api_tokens t WHERE {on} AND t.revoked_at IS NULL AND t.expires_at > {now}"
    )
    .one(tx)
    .await?;
    let count = |column| -> Result<u64, DbErr> {
        Ok(u64::try_from(row.try_get::<i64>("", column)?).unwrap_or(0))
    };
    Ok((count("every")?, count("theirs")?))
}

/// The rows of `target`, in a query whose table is `t`.
pub(super) fn on(target: &Target) -> Sql {
    let Target { tenant, kind, id } = target.clone();
    sql!("t.tenant_id = {tenant} AND t.resource_kind = {kind} AND t.resource_id = {id}")
}

/// Whether a token of `owner` that was not revoked has the name, whatever the case.
pub(super) async fn name_taken(
    tx: &impl ConnectionTrait,
    target: &Target,
    owner: Option<Uuid>,
    name: &str,
) -> Result<bool, DbErr> {
    let on = on(target);
    Ok(sql!(
        "SELECT 1 AS taken FROM rwfw_api_tokens t \
          WHERE {on} AND t.revoked_at IS NULL AND t.user_id IS NOT DISTINCT FROM {owner} \
            AND lower(t.name) = lower({name}) LIMIT 1"
    )
    .optional(tx)
    .await?
    .is_some())
}

/// What a new token says. Its value was seen by `created_by`.
pub(crate) struct NewKey<'a> {
    pub(crate) id: Uuid,
    pub(crate) target: &'a Target,
    pub(crate) name: &'a str,
    pub(crate) role: &'a str,
    pub(crate) owner: Option<Uuid>,
    pub(crate) created_by: Option<Uuid>,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) hash: String,
    pub(crate) hint: String,
}

pub(crate) async fn insert(tx: &impl ConnectionTrait, new: NewKey<'_>) -> Result<(), DbErr> {
    let NewKey {
        id,
        target,
        name,
        role,
        owner,
        created_by,
        expires_at,
        hash,
        hint,
    } = new;
    let Target {
        tenant,
        kind,
        id: resource,
    } = target.clone();
    let (now, expires_at) = (Sql::now(), Sql::time(expires_at));
    sql!(
        "INSERT INTO rwfw_api_tokens (id, tenant_id, resource_kind, resource_id, role, name, \
                user_id, created_by, created_at, expires_at, token_hash, hint, secret_at, \
                secret_by, secret_mark) \
         VALUES ({id}, {tenant}, {kind}, {resource}, {role}, {name}, {owner}, {created_by}, \
                 {now}, {expires_at}, {hash}, {hint}, {now}, {created_by}, \
                 (SELECT u.credentials_changed_at FROM auth_users u WHERE u.id = {created_by}))"
    )
    .execute(tx)
    .await?;
    Ok(())
}

/// A token read to be changed.
pub(super) struct Locked {
    pub(super) owner: Option<Uuid>,
    pub(super) role: String,
    pub(super) hint: String,
    pub(super) secret_at: DateTime<Utc>,
    pub(super) expires_at: DateTime<Utc>,
    pub(super) revoked: bool,
    /// Whoever saw the value has not changed their credentials since.
    pub(super) mark_kept: bool,
}

/// The token `id` of `target`, locked. Never by the id alone. `NO KEY`: a request that wrote a row
/// with a foreign key to the token holds a `KEY SHARE` until it ends, and a revocation does not
/// wait for it (the two unique indexes of the hashes are partial for the same reason).
pub(super) async fn lock(
    tx: &impl ConnectionTrait,
    target: &Target,
    id: Uuid,
) -> Result<Option<Locked>, DbErr> {
    if is_postgres(tx) {
        sql!("SELECT 1 AS held FROM rwfw_api_tokens WHERE id = {id} FOR NO KEY UPDATE")
            .optional(tx)
            .await?;
    }
    let on = on(target);
    let row = sql!(
        "SELECT t.user_id, t.role, t.hint, t.secret_at, t.expires_at, t.revoked_at, \
                (u.id IS NOT NULL AND t.secret_mark IS NOT DISTINCT FROM u.credentials_changed_at) \
                    AS mark_kept \
           FROM rwfw_api_tokens t LEFT JOIN auth_users u ON u.id = t.secret_by \
          WHERE t.id = {id} AND {on}"
    )
    .optional(tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some(Locked {
        owner: row.try_get("", "user_id")?,
        role: row.try_get("", "role")?,
        hint: row.try_get("", "hint")?,
        secret_at: time_of(&row, "secret_at")?,
        expires_at: time_of(&row, "expires_at")?,
        revoked: get_time(&row, "revoked_at")?.is_some(),
        mark_kept: get_bool(&row, "mark_kept")?,
    }))
}

/// Put a new value in `id`, seen by `by`. The old one lasts until `overlap`, or ends now.
pub(super) async fn rotate(
    tx: &impl ConnectionTrait,
    id: Uuid,
    by: Uuid,
    value: (String, String),
    expires_at: DateTime<Utc>,
    overlap: Option<DateTime<Utc>>,
) -> Result<(), DbErr> {
    let (hash, hint) = value;
    let (now, expires_at) = (Sql::now(), Sql::time(expires_at));
    let kept = match overlap {
        Some(until) => {
            let until = Sql::time(until);
            sql!(
                "previous_hash = token_hash, previous_by = secret_by, \
                 previous_mark = secret_mark, previous_expires_at = {until}"
            )
        }
        None => sql!(
            "previous_hash = NULL, previous_by = NULL, previous_mark = NULL, \
             previous_expires_at = NULL"
        ),
    };
    sql!(
        "UPDATE rwfw_api_tokens SET {kept}, token_hash = {hash}, hint = {hint}, \
                secret_at = {now}, secret_by = {by}, expires_at = {expires_at}, \
                secret_mark = (SELECT u.credentials_changed_at FROM auth_users u WHERE u.id = {by}) \
          WHERE id = {id}"
    )
    .execute(tx)
    .await?;
    Ok(())
}

/// Revoke the tokens `which` names (a condition on `t`), and drop their hashes. How many.
pub(crate) async fn revoke(
    tx: &impl ConnectionTrait,
    which: Sql,
    by: Option<Uuid>,
    reason: Option<&str>,
) -> Result<u64, DbErr> {
    let now = Sql::now();
    sql!(
        "UPDATE rwfw_api_tokens SET revoked_at = {now}, revoked_by = {by}, \
                revoked_reason = {reason}, token_hash = NULL, previous_hash = NULL, \
                previous_by = NULL, previous_mark = NULL, previous_expires_at = NULL \
          WHERE revoked_at IS NULL AND id IN (SELECT t.id FROM rwfw_api_tokens t WHERE {which})"
    )
    .execute(tx)
    .await
}

/// Whoever saw the values of `id` was looked at: copy their marks again. A deleted account has
/// none to copy, so it leaves the row.
pub(super) async fn keep(tx: &impl ConnectionTrait, id: Uuid) -> Result<(), DbErr> {
    sql!(
        "UPDATE rwfw_api_tokens SET \
            secret_mark = (SELECT u.credentials_changed_at FROM auth_users u WHERE u.id = secret_by), \
            secret_by = (SELECT u.id FROM auth_users u WHERE u.id = secret_by), \
            previous_mark = (SELECT u.credentials_changed_at FROM auth_users u WHERE u.id = previous_by), \
            previous_by = (SELECT u.id FROM auth_users u WHERE u.id = previous_by) \
          WHERE id = {id}"
    )
    .execute(tx)
    .await?;
    Ok(())
}
