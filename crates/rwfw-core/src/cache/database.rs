//! The `database` driver of the cache: the table `rwfw_cache`, shared by every instance.

use sea_orm::{DatabaseBackend, DbErr};

use crate::services::{Store, get_micros, get_micros_required, plus, time_sql};
use crate::sql::{Sql, sql};

fn table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_cache"),
        _ => sql!("public.rwfw_cache"),
    }
}

/// What a read found, with the database's clock, which is where a `remember`'s load starts.
#[derive(Debug)]
pub(crate) struct Read {
    pub(crate) now: i64,
    /// `None`: absent, expired, or the tombstone of a `forget`.
    pub(crate) value: Option<Vec<u8>>,
    pub(crate) fresh: bool,
}

/// Always one row: the database's clock, and the entry if it has not expired.
pub(crate) async fn get(store: &Store, tenant: &str, key: &str) -> Result<Read, DbErr> {
    let table = table(store.backend());
    let now = store.now_sql();
    let row = sql!(
        "SELECT {now} AS now_at, c.value, c.fresh_until
           FROM (SELECT 1 AS one) AS o
           LEFT JOIN {table} c ON c.tenant_id = {tenant} AND c.key = {key} AND c.expires_at > {now}"
    )
    .one(store.db())
    .await?;
    let now = get_micros_required(&row, "now_at")?;
    let value: Option<Vec<u8>> = row.try_get("", "value")?;
    let fresh = get_micros(&row, "fresh_until")?.is_some_and(|until| until > now);
    Ok(Read { now, value, fresh })
}

/// How a write treats the row already there.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Over {
    /// Always: a `put`, a `forget`.
    Always,
    /// Only a row written at or before this instant (the start of a `remember`'s load): a
    /// load that began before a `forget` does not write the old value back.
    WrittenBy(i64),
}

/// Write an entry (`value` `None`: a tombstone) that is fresh for `fresh_us` and lives `live_us`.
pub(crate) async fn put(
    store: &Store,
    tenant: &str,
    key: &str,
    value: Option<Vec<u8>>,
    fresh_us: i64,
    live_us: i64,
    over: Over,
) -> Result<(), DbErr> {
    let backend = store.backend();
    let table = table(backend);
    let now = store.now_sql();
    let fresh = plus(backend, fresh_us);
    let live = plus(backend, live_us);
    let settings = store.async_commit(200);
    let only = match over {
        Over::Always => Sql::new(),
        Over::WrittenBy(at) => {
            let at = time_sql(backend, at);
            sql!(" WHERE rwfw_cache.written_at <= {at}")
        }
    };
    sql!(
        "INSERT INTO {table} (tenant_id, key, value, written_at, fresh_until, expires_at)
         SELECT {tenant}, {key}, {value}, {now}, {now}{fresh}, {now}{live}{settings}
          WHERE true
         ON CONFLICT (tenant_id, key) DO UPDATE SET
           value = excluded.value,
           written_at = excluded.written_at,
           fresh_until = excluded.fresh_until,
           expires_at = excluded.expires_at{only}"
    )
    .execute(store.db())
    .await?;
    Ok(())
}

/// Delete the keys of `tenant` in `[prefix, next)`: a range by byte, which an index serves on
/// both backends and needs no escape.
pub(crate) async fn forget_prefix(store: &Store, tenant: &str, prefix: &str) -> Result<u64, DbErr> {
    let table = table(store.backend());
    let settings = store.async_commit(200);
    let upper = match next_prefix(prefix) {
        Some(next) => sql!(" AND key < {next}"),
        None => Sql::new(),
    };
    sql!(
        "DELETE FROM {table}
          WHERE tenant_id IN (SELECT {tenant}{settings}) AND key >= {prefix}{upper}"
    )
    .execute(store.db())
    .await
}

/// The smallest text above every text that starts with `prefix`: the prefix with its last
/// character moved up by one. `None` when there is none (a prefix of U+10FFFF only).
pub(crate) fn next_prefix(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut code = last as u32 + 1;
        // Skip the surrogates, which are not chars.
        if (0xD800..=0xDFFF).contains(&code) {
            code = 0xE000;
        }
        if let Some(next) = char::from_u32(code) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// Delete every entry, or a tenant's.
pub(crate) async fn clear(
    db: &impl sea_orm::ConnectionTrait,
    tenant: Option<&str>,
    prefix: Option<&str>,
) -> Result<u64, DbErr> {
    let table = table(db.get_database_backend());
    let mut conditions = vec![sql!("true")];
    if let Some(tenant) = tenant {
        conditions.push(sql!("tenant_id = {tenant}"));
    }
    if let Some(prefix) = prefix {
        conditions.push(sql!("key >= {prefix}"));
        if let Some(next) = next_prefix(prefix) {
            conditions.push(sql!("key < {next}"));
        }
    }
    let filter = Sql::join(conditions, " AND ");
    sql!("DELETE FROM {table} WHERE {filter}").execute(db).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_prefix_is_the_last_character_moved_up() {
        assert_eq!(next_prefix("user:").as_deref(), Some("user;"));
        assert_eq!(next_prefix("a").as_deref(), Some("b"));
        assert_eq!(next_prefix("é").as_deref(), Some("ê"));
        assert_eq!(next_prefix("\u{D7FF}").as_deref(), Some("\u{E000}"));
        assert_eq!(next_prefix("a\u{10FFFF}").as_deref(), Some("b"));
        assert_eq!(next_prefix("\u{10FFFF}"), None);
    }
}
