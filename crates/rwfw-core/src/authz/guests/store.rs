//! The SQL of the guests' three tables. mod-auth writes the flow (the mail, the pages, the limits)
//! on these; the engine only reads what a cookie opened.
//!
//! Tokens and cookies come here as their SHA-256 ([`crate::auth::token_hash`]), never raw.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, QueryResult};
use uuid::Uuid;

use super::Grant;
use crate::app::AppState;
use crate::auth::email_key;
use crate::authz::{AuthzId, Named, Policy};
use crate::sql::{Sql, get_time, sql, time_of};

/// How many grants one cookie opens.
pub const GRANTS_PER_COOKIE: usize = 20;

/// The resource of a grant, as the tables name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// `''` for none.
    pub tenant: String,
    pub kind: &'static str,
    pub id: String,
}

/// Why a type takes no grant.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TargetError {
    /// `RwfwApp::resource` did not register it.
    NotRegistered(&'static str),
    /// It has a `PARENT`: the grant is given on the top of its chain.
    HasParent(&'static str),
    /// The app has tenants and the resource says none (`Resource::tenant`).
    NoTenant(&'static str),
}

impl std::fmt::Display for TargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TargetError::NotRegistered(kind) => write!(
                f,
                "`{kind}` is not registered: declare it with RwfwApp::resource"
            ),
            TargetError::HasParent(kind) => write!(
                f,
                "`{kind}` has a PARENT: give the grant on the type at the top of its chain, or make \
                 `{kind}` a root that inherits the roles from above"
            ),
            TargetError::NoTenant(kind) => write!(
                f,
                "the app has tenants and this `{kind}` says none: implement Resource::tenant, or no \
                 check finds the grant"
            ),
        }
    }
}

impl std::error::Error for TargetError {}

impl Target {
    /// The target of `resource`, whatever its type.
    pub fn of<P: Policy>(resource: &P) -> Target {
        Target {
            tenant: resource.tenant().unwrap_or_default(),
            kind: P::KIND,
            id: resource.id().canonical(),
        }
    }

    /// Whether a grant on it would ever be found by a check.
    pub fn check(&self, state: &AppState) -> Result<(), TargetError> {
        let Some(registered) = state.authz.types.get(self.kind) else {
            return Err(TargetError::NotRegistered(self.kind));
        };
        if registered.parent.is_some() {
            return Err(TargetError::HasParent(self.kind));
        }
        if self.tenant.is_empty() && state.scoping().names_tenant() {
            return Err(TargetError::NoTenant(self.kind));
        }
        Ok(())
    }
}

/// What a new grant, or a grant given again, says.
#[derive(Clone, Debug)]
pub struct Terms {
    pub role: &'static str,
    pub email: String,
    pub name: Option<String>,
    pub locale: Option<String>,
    pub user_id: Option<Uuid>,
    pub invited_by: Option<Uuid>,
    pub title: String,
    pub opens: String,
    pub context: serde_json::Value,
    pub expires_at: DateTime<Utc>,
}

impl Terms {
    /// The terms of `role`, with the rest empty.
    pub fn new<R: Named>(role: R, email: &str, expires_at: DateTime<Utc>) -> Self {
        Terms {
            role: role.name(),
            email: email.to_string(),
            name: None,
            locale: None,
            user_id: None,
            invited_by: None,
            title: String::new(),
            opens: "/".to_string(),
            context: serde_json::Value::Null,
            expires_at,
        }
    }
}

const COLUMNS: &str = "g.id, g.tenant_id, g.resource_kind, g.resource_id, g.role, g.email, g.name, \
                       g.locale, g.user_id, g.invited_by, g.title, g.opens, g.context, \
                       g.expires_at, g.revoked_at, g.created_at";

fn grant_of(row: &QueryResult) -> Result<Grant, DbErr> {
    let tenant: String = row.try_get("", "tenant_id")?;
    let context: Option<String> = row.try_get("", "context")?;
    Ok(Grant {
        id: row.try_get("", "id")?,
        tenant: (!tenant.is_empty()).then_some(tenant),
        resource_kind: row.try_get("", "resource_kind")?,
        resource_id: row.try_get("", "resource_id")?,
        role: row.try_get("", "role")?,
        email: row.try_get("", "email")?,
        name: row.try_get("", "name")?,
        locale: row.try_get("", "locale")?,
        user_id: row.try_get("", "user_id")?,
        invited_by: row.try_get("", "invited_by")?,
        title: row.try_get("", "title")?,
        opens: row.try_get("", "opens")?,
        context: context
            .and_then(|context| serde_json::from_str(&context).ok())
            .unwrap_or(serde_json::Value::Null),
        expires_at: time_of(row, "expires_at")?,
        revoked_at: get_time(row, "revoked_at")?,
        created_at: time_of(row, "created_at")?,
    })
}

/// The lock of a row read to be changed: SQLite's one connection already runs the transactions one
/// at a time.
fn for_update(db: &impl ConnectionTrait) -> &'static str {
    match db.get_database_backend() {
        DatabaseBackend::Postgres => " FOR UPDATE",
        _ => "",
    }
}

/// Lock the grants `ids`, in the order of every flow that takes more than one.
async fn lock_all(db: &impl ConnectionTrait, ids: &[Uuid]) -> Result<(), DbErr> {
    let lock = for_update(db);
    if lock.is_empty() || ids.is_empty() {
        return Ok(());
    }
    let list = ids.to_vec();
    sql!("SELECT id FROM rwfw_grants WHERE id IN ({list:list}) ORDER BY id{lock:raw}")
        .all(db)
        .await?;
    Ok(())
}

fn context_text(context: &serde_json::Value) -> Option<String> {
    (!context.is_null()).then(|| context.to_string())
}

/// The grant `id`, revoked or past its date too.
pub async fn grant(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Grant>, DbErr> {
    let row = sql!("SELECT {COLUMNS:raw} FROM rwfw_grants g WHERE g.id = {id}")
        .optional(db)
        .await?;
    row.as_ref().map(grant_of).transpose()
}

/// `grant` read again and locked, to be opened in the browser whose cookie is `old`, with the ones
/// of the same email that cookie opened: [`open`] copies those accesses, and one that is closing
/// must not come back.
pub async fn lock_to_open(
    db: &impl ConnectionTrait,
    grant: &Grant,
    old: Option<&str>,
) -> Result<Option<Grant>, DbErr> {
    let (id, key) = (grant.id, grant.email_key());
    let (old, lock) = (old.unwrap_or_default(), for_update(db));
    for row in sql!(
        "SELECT {COLUMNS:raw} FROM rwfw_grants g WHERE g.id IN (SELECT {id} UNION ALL \
         SELECT o.id FROM rwfw_guest_sessions s JOIN rwfw_grants o ON o.id = s.grant_id \
         WHERE s.token_hash = {old} AND o.email_key = {key}) ORDER BY g.id{lock:raw}"
    )
    .all(db)
    .await?
    {
        if row.try_get::<Uuid>("", "id")? == id {
            return grant_of(&row).map(Some);
        }
    }
    Ok(None)
}

/// [`grant`], locked until the transaction ends.
pub async fn lock(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Grant>, DbErr> {
    let lock = for_update(db);
    let row = sql!("SELECT {COLUMNS:raw} FROM rwfw_grants g WHERE g.id = {id}{lock:raw}")
        .optional(db)
        .await?;
    row.as_ref().map(grant_of).transpose()
}

/// The grant of the email `key` on `target` that is not revoked, past its date too, locked.
pub async fn lock_one(
    db: &impl ConnectionTrait,
    target: &Target,
    key: &str,
) -> Result<Option<Grant>, DbErr> {
    let lock = for_update(db);
    let (tenant, kind, id) = (&target.tenant, target.kind, &target.id);
    let row = sql!(
        "SELECT {COLUMNS:raw} FROM rwfw_grants g \
         WHERE g.tenant_id = {tenant} AND g.resource_kind = {kind} AND g.resource_id = {id} \
         AND g.email_key = {key} AND g.revoked_at IS NULL{lock:raw}"
    )
    .optional(db)
    .await?;
    row.as_ref().map(grant_of).transpose()
}

/// The grants on `target` that are not revoked, past their date too, the oldest first.
pub async fn list(db: &impl ConnectionTrait, target: &Target) -> Result<Vec<Grant>, DbErr> {
    let (tenant, kind, id) = (&target.tenant, target.kind, &target.id);
    sql!(
        "SELECT {COLUMNS:raw} FROM rwfw_grants g \
         WHERE g.tenant_id = {tenant} AND g.resource_kind = {kind} AND g.resource_id = {id} \
         AND g.revoked_at IS NULL ORDER BY g.created_at, g.id"
    )
    .all(db)
    .await?
    .iter()
    .map(grant_of)
    .collect()
}

/// A new grant on `target`.
pub async fn insert(
    db: &impl ConnectionTrait,
    target: &Target,
    terms: &Terms,
) -> Result<Grant, DbErr> {
    let now = crate::clock::now();
    let grant = Grant {
        id: Uuid::now_v7(),
        tenant: (!target.tenant.is_empty()).then(|| target.tenant.clone()),
        resource_kind: target.kind.to_string(),
        resource_id: target.id.clone(),
        role: terms.role.to_string(),
        email: terms.email.clone(),
        name: terms.name.clone(),
        locale: terms.locale.clone(),
        user_id: terms.user_id,
        invited_by: terms.invited_by,
        title: terms.title.clone(),
        opens: terms.opens.clone(),
        context: terms.context.clone(),
        expires_at: terms.expires_at,
        revoked_at: None,
        created_at: now,
    };
    let (id, tenant, kind, resource) = (grant.id, &target.tenant, target.kind, &target.id);
    let (role, email, key) = (terms.role, &terms.email, email_key(&terms.email));
    let (name, locale) = (terms.name.clone(), terms.locale.clone());
    let (user, inviter) = (terms.user_id, terms.invited_by);
    let (title, opens) = (&terms.title, &terms.opens);
    let context = context_text(&terms.context);
    let (expires, created) = (Sql::time(terms.expires_at), Sql::time(now));
    sql!(
        "INSERT INTO rwfw_grants (id, tenant_id, resource_kind, resource_id, role, email, \
         email_key, name, locale, user_id, invited_by, title, opens, context, expires_at, \
         created_at) VALUES ({id}, {tenant}, {kind}, {resource}, {role}, {email}, {key}, {name}, \
         {locale}, {user}, {inviter}, {title}, {opens}, {context}, {expires}, {created})"
    )
    .execute(db)
    .await?;
    Ok(grant)
}

/// Give `grant` again with other terms: it keeps its id, its resource and its account.
pub async fn renew(db: &impl ConnectionTrait, grant: Grant, terms: &Terms) -> Result<Grant, DbErr> {
    let id = grant.id;
    let (role, email) = (terms.role, &terms.email);
    let (name, locale) = (terms.name.clone(), terms.locale.clone());
    let inviter = terms.invited_by;
    let (title, opens) = (&terms.title, &terms.opens);
    let context = context_text(&terms.context);
    let expires = Sql::time(terms.expires_at);
    sql!(
        "UPDATE rwfw_grants SET role = {role}, email = {email}, name = {name}, locale = {locale}, \
         invited_by = {inviter}, title = {title}, opens = {opens}, context = {context}, \
         expires_at = {expires} WHERE id = {id}"
    )
    .execute(db)
    .await?;
    Ok(Grant {
        role: terms.role.to_string(),
        email: terms.email.clone(),
        name: terms.name.clone(),
        locale: terms.locale.clone(),
        invited_by: terms.invited_by,
        title: terms.title.clone(),
        opens: terms.opens.clone(),
        context: terms.context.clone(),
        expires_at: terms.expires_at,
        ..grant
    })
}

/// End the grants `ids`: their links and accesses close, and the rows stay with their date. How
/// many were not revoked yet.
pub async fn revoke(db: &impl ConnectionTrait, ids: &[Uuid]) -> Result<u64, DbErr> {
    if ids.is_empty() {
        return Ok(0);
    }
    lock_all(db, ids).await?;
    let now = Sql::now();
    let list = ids.to_vec();
    let revoked = sql!(
        "UPDATE rwfw_grants SET revoked_at = {now} WHERE id IN ({list:list}) \
         AND revoked_at IS NULL"
    )
    .execute(db)
    .await?;
    close_locked(db, ids).await?;
    Ok(revoked)
}

/// Close the links and the accesses of the grants `ids`, which stay: whoever has one asks for
/// another link. The grants are locked first: an access that is opening is closed too.
pub async fn close(db: &impl ConnectionTrait, ids: &[Uuid]) -> Result<(), DbErr> {
    lock_all(db, ids).await?;
    close_locked(db, ids).await
}

async fn close_locked(db: &impl ConnectionTrait, ids: &[Uuid]) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    let now = Sql::now();
    let list = ids.to_vec();
    sql!(
        "UPDATE rwfw_grant_links SET used_at = {now} WHERE grant_id IN ({list:list}) \
         AND used_at IS NULL"
    )
    .execute(db)
    .await?;
    let list = ids.to_vec();
    sql!("DELETE FROM rwfw_guest_sessions WHERE grant_id IN ({list:list})")
        .execute(db)
        .await?;
    Ok(())
}

/// The grants with the account `user` behind that are not revoked.
pub async fn of_user(db: &impl ConnectionTrait, user: Uuid) -> Result<Vec<Uuid>, DbErr> {
    sql!("SELECT id FROM rwfw_grants WHERE user_id = {user} AND revoked_at IS NULL")
        .all(db)
        .await?
        .iter()
        .map(|row| row.try_get("", "id"))
        .collect()
}

/// The grants given to the email `key` with no account behind that are not revoked.
pub async fn of_email(db: &impl ConnectionTrait, key: &str) -> Result<Vec<Uuid>, DbErr> {
    sql!(
        "SELECT id FROM rwfw_grants WHERE email_key = {key} AND user_id IS NULL \
         AND revoked_at IS NULL"
    )
    .all(db)
    .await?
    .iter()
    .map(|row| row.try_get("", "id"))
    .collect()
}

/// Delete every grant on `target`, revoked too, with the name and the email. The links stay a day
/// without them, for the limits. The grants are locked before their links, as every flow does.
pub async fn forget(db: &impl ConnectionTrait, target: &Target) -> Result<u64, DbErr> {
    let (tenant, kind, id) = (&target.tenant, target.kind, &target.id);
    let lock = for_update(db);
    let ids: Vec<Uuid> = sql!(
        "SELECT id FROM rwfw_grants WHERE tenant_id = {tenant} AND resource_kind = {kind} \
         AND resource_id = {id} ORDER BY id{lock:raw}"
    )
    .all(db)
    .await?
    .iter()
    .map(|row| row.try_get("", "id"))
    .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Ok(0);
    }
    close_locked(db, &ids).await?;
    let list = ids.clone();
    sql!("UPDATE rwfw_grant_links SET grant_id = NULL WHERE grant_id IN ({list:list})")
        .execute(db)
        .await?;
    sql!("DELETE FROM rwfw_grants WHERE id IN ({ids:list})")
        .execute(db)
        .await
}

/// Keep a link of `grant` by the hash of its token. `false` when it is there already.
pub async fn add_link(
    db: &impl ConnectionTrait,
    grant: &Grant,
    hash: &str,
    mailbox: &str,
    expires_at: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let (id, inviter) = (grant.id, grant.invited_by);
    let (expires, created) = (Sql::time(expires_at), Sql::now());
    let added = sql!(
        "INSERT INTO rwfw_grant_links (token_hash, grant_id, mailbox, invited_by, expires_at, \
         created_at) VALUES ({hash}, {id}, {mailbox}, {inviter}, {expires}, {created}) \
         ON CONFLICT DO NOTHING"
    )
    .execute(db)
    .await?;
    Ok(added > 0)
}

/// A link as stored, with its grant, which is not revoked nor past its date.
#[derive(Clone, Debug)]
pub struct Link {
    pub grant: Grant,
    pub expires_at: DateTime<Utc>,
    /// Not used, and in time.
    pub live: bool,
}

/// The link of `hash`, used or late too, while its grant lives: the GET of its page.
pub async fn link(db: &impl ConnectionTrait, hash: &str) -> Result<Option<Link>, DbErr> {
    let now = crate::clock::now();
    let at = Sql::time(now);
    let row = sql!(
        "SELECT {COLUMNS:raw}, l.expires_at AS link_expires_at, l.used_at AS link_used_at \
         FROM rwfw_grant_links l JOIN rwfw_grants g ON g.id = l.grant_id \
         WHERE l.token_hash = {hash} AND g.revoked_at IS NULL AND g.expires_at > {at}"
    )
    .optional(db)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let expires_at = time_of(&row, "link_expires_at")?;
    let used = get_time(&row, "link_used_at")?.is_some();
    Ok(Some(Link {
        grant: grant_of(&row)?,
        expires_at,
        live: !used && expires_at > now,
    }))
}

/// Spend the live link of `hash`: one `UPDATE`, so two clicks at once spend it once. The id of its
/// grant.
pub async fn spend(db: &impl ConnectionTrait, hash: &str) -> Result<Option<Uuid>, DbErr> {
    let now = Sql::now();
    let row = sql!(
        "UPDATE rwfw_grant_links SET used_at = {now} WHERE token_hash = {hash} \
         AND used_at IS NULL AND expires_at > {now} AND grant_id IS NOT NULL RETURNING grant_id"
    )
    .optional(db)
    .await?;
    row.map(|row| row.try_get("", "grant_id")).transpose()
}

/// Every link of the grant counts as used: one of them was.
pub async fn use_up(db: &impl ConnectionTrait, grant: Uuid) -> Result<(), DbErr> {
    let now = Sql::now();
    sql!(
        "UPDATE rwfw_grant_links SET used_at = {now} WHERE grant_id = {grant} AND used_at IS NULL"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The link of `hash` did not arrive: it counts as used, and stays for the limits.
pub async fn give_up(db: &impl ConnectionTrait, hash: &str) -> Result<(), DbErr> {
    let now = Sql::now();
    sql!(
        "UPDATE rwfw_grant_links SET used_at = {now} WHERE token_hash = {hash} \
         AND used_at IS NULL"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// How many links of the grant are live.
pub async fn live_links(db: &impl ConnectionTrait, grant: Uuid) -> Result<usize, DbErr> {
    let now = Sql::now();
    Ok(sql!(
        "SELECT token_hash FROM rwfw_grant_links WHERE grant_id = {grant} AND used_at IS NULL \
         AND expires_at > {now}"
    )
    .all(db)
    .await?
    .len())
}

/// How many links went to the mailbox `mailbox` since `since`, up to `most`.
pub async fn sent_to(
    db: &impl ConnectionTrait,
    mailbox: &str,
    since: DateTime<Utc>,
    most: u32,
) -> Result<usize, DbErr> {
    let (since, most) = (Sql::time(since), i64::from(most));
    Ok(sql!(
        "SELECT token_hash FROM rwfw_grant_links WHERE mailbox = {mailbox} \
         AND created_at > {since} LIMIT {most}"
    )
    .all(db)
    .await?
    .len())
}

/// How many links the invites of `inviter` sent since `since`, up to `most`.
pub async fn sent_by(
    db: &impl ConnectionTrait,
    inviter: Uuid,
    since: DateTime<Utc>,
    most: u32,
) -> Result<usize, DbErr> {
    let (since, most) = (Sql::time(since), i64::from(most));
    Ok(sql!(
        "SELECT token_hash FROM rwfw_grant_links WHERE invited_by = {inviter} \
         AND created_at > {since} LIMIT {most}"
    )
    .all(db)
    .await?
    .len())
}

/// What a cookie opened, among the grants that live.
#[derive(Clone, Debug, Default)]
pub struct Opened {
    /// The access is in time: the last one opened first.
    pub live: Vec<Grant>,
    /// The access is past its days: a new link opens it again.
    pub expired: Vec<Grant>,
}

/// Read what the cookie of `hash` opened. A grant with an account behind counts only while the
/// account is there with the same email.
pub async fn opened(db: &impl ConnectionTrait, hash: &str) -> Result<Opened, DbErr> {
    let now = crate::clock::now();
    let at = Sql::time(now);
    let rows = sql!(
        "SELECT {COLUMNS:raw}, s.expires_at AS access_expires_at \
         FROM rwfw_guest_sessions s JOIN rwfw_grants g ON g.id = s.grant_id \
         WHERE s.token_hash = {hash} AND g.revoked_at IS NULL AND g.expires_at > {at} \
         ORDER BY s.created_at DESC, g.id"
    )
    .all(db)
    .await?;
    let mut grants = Vec::new();
    for row in &rows {
        grants.push((grant_of(row)?, time_of(row, "access_expires_at")? > now));
    }
    let users: Vec<Uuid> = grants
        .iter()
        .filter_map(|(grant, _)| grant.user_id)
        .collect();
    let emails = emails_of(db, users).await?;
    let mut opened = Opened::default();
    for (grant, live) in grants {
        if let Some(user) = grant.user_id
            && emails.get(&user) != Some(&grant.email_key())
        {
            continue;
        }
        if live {
            opened.live.push(grant);
        } else {
            opened.expired.push(grant);
        }
    }
    Ok(opened)
}

/// The canonical emails of the accounts `users` that are there and are not blocked.
async fn emails_of(
    db: &impl ConnectionTrait,
    users: Vec<Uuid>,
) -> Result<HashMap<Uuid, String>, DbErr> {
    let mut emails = HashMap::new();
    if users.is_empty() {
        return Ok(emails);
    }
    for row in sql!(
        "SELECT u.id, u.email FROM auth_users u \
          WHERE u.id IN ({users:list}) AND u.blocked_at IS NULL"
    )
    .all(db)
    .await?
    {
        let email: String = row.try_get("", "email")?;
        emails.insert(row.try_get("", "id")?, email_key(&email));
    }
    Ok(emails)
}

/// Whether the account behind `grant`, when there is one, is there with the same email, and is not
/// blocked.
pub async fn account_matches(db: &impl ConnectionTrait, grant: &Grant) -> Result<bool, DbErr> {
    let Some(user) = grant.user_id else {
        return Ok(true);
    };
    let emails = emails_of(db, vec![user]).await?;
    Ok(emails.get(&user) == Some(&grant.email_key()))
}

/// Open `grant` until `until` in the cookie of `new`, with the other grants of the same email the
/// cookie of `old` had, each with its own time, up to [`GRANTS_PER_COOKIE`]. The old value opens
/// nothing any more. The grants are locked by [`lock_to_open`].
pub async fn open(
    db: &impl ConnectionTrait,
    grant: &Grant,
    until: DateTime<Utc>,
    new: &str,
    old: Option<&str>,
) -> Result<(), DbErr> {
    if let Some(old) = old {
        let (id, key) = (grant.id, grant.email_key());
        let (now, most) = (Sql::now(), GRANTS_PER_COOKIE as i64 - 1);
        sql!(
            "INSERT INTO rwfw_guest_sessions (token_hash, grant_id, expires_at, created_at) \
             SELECT {new}, s.grant_id, s.expires_at, s.created_at \
             FROM rwfw_guest_sessions s JOIN rwfw_grants g ON g.id = s.grant_id \
             WHERE s.token_hash = {old} AND s.grant_id <> {id} AND g.email_key = {key} \
             AND g.revoked_at IS NULL AND g.expires_at > {now} \
             ORDER BY s.created_at DESC LIMIT {most}"
        )
        .execute(db)
        .await?;
        close_cookie(db, old).await?;
    }
    let (id, expires, created) = (grant.id, Sql::time(until), Sql::now());
    sql!(
        "INSERT INTO rwfw_guest_sessions (token_hash, grant_id, expires_at, created_at) \
         VALUES ({new}, {id}, {expires}, {created})"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The cookie of `hash` opens nothing any more.
pub async fn close_cookie(db: &impl ConnectionTrait, hash: &str) -> Result<(), DbErr> {
    sql!("DELETE FROM rwfw_guest_sessions WHERE token_hash = {hash}")
        .execute(db)
        .await?;
    Ok(())
}

/// Take out up to 100 links and 100 accesses of the grants that ended a day ago or were deleted.
/// While a grant lives its old links stay: their page knows whose they were.
pub async fn sweep(db: &impl ConnectionTrait) -> Result<u64, DbErr> {
    let (of_link, of_access) = match db.get_database_backend() {
        DatabaseBackend::Postgres => (
            " FOR UPDATE OF l SKIP LOCKED",
            " FOR UPDATE OF s SKIP LOCKED",
        ),
        _ => ("", ""),
    };
    let day = Sql::time(crate::clock::now() - chrono::Duration::hours(24));
    let links = sql!(
        "DELETE FROM rwfw_grant_links WHERE token_hash IN (SELECT l.token_hash \
         FROM rwfw_grant_links l LEFT JOIN rwfw_grants g ON g.id = l.grant_id \
         WHERE l.created_at <= {day} \
         AND (g.id IS NULL OR g.expires_at <= {day} OR g.revoked_at <= {day}) \
         LIMIT 100{of_link:raw})"
    )
    .execute(db)
    .await?;
    let accesses = sql!(
        "DELETE FROM rwfw_guest_sessions WHERE (token_hash, grant_id) IN \
         (SELECT s.token_hash, s.grant_id \
         FROM rwfw_guest_sessions s LEFT JOIN rwfw_grants g ON g.id = s.grant_id \
         WHERE g.id IS NULL OR g.expires_at <= {day} OR g.revoked_at <= {day} \
         LIMIT 100{of_access:raw})"
    )
    .execute(db)
    .await?;
    Ok(links + accesses)
}
