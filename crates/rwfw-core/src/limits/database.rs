//! The `database` driver of the rate limits: one row per (name, key) in `rwfw_rate_limits`,
//! shared by every instance. The same statements run on Postgres and SQLite; `{now}`, the times
//! and the sums are the backend's (`crate::services`).

use sea_orm::{DatabaseBackend, DbErr};

use super::gcra::Params;
use crate::services::{Store, get_micros, get_micros_required, plus, time_sql};
use crate::sql::{Sql, sql};

/// The table, with the schema on Postgres.
fn table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_rate_limits"),
        _ => sql!("public.rwfw_rate_limits"),
    }
}

/// What the database decided for a hit, with its clock.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Taken {
    pub(crate) allowed: bool,
    pub(crate) tat: i64,
    pub(crate) now: i64,
}

/// The hit: an upsert whose insert checks too (the predicate of `ON CONFLICT … DO UPDATE` filters
/// only the update). Every call writes the row, a refusal with `allowed = false` and the same
/// `tat`, so `RETURNING` gives this statement's decision. `None`: the insert refused.
pub(crate) async fn hit(
    store: &Store,
    name: &str,
    key: &str,
    n: u32,
    params: Params,
) -> Result<Option<Taken>, DbErr> {
    let backend = store.backend();
    let table = table(backend);
    let now = store.now_sql();
    let cost = plus(backend, params.cost(n));
    let tolerance = plus(backend, params.tolerance());
    let settings = store.async_commit(200);
    let n = i64::from(n);
    let burst = params.burst;
    let (greatest, yes) = match backend {
        DatabaseBackend::Sqlite => (sql!("max"), sql!("1")),
        _ => (sql!("GREATEST"), sql!("TRUE")),
    };
    let next = sql!("{greatest}(rwfw_rate_limits.tat, {now}){cost}");
    let row = sql!(
        "INSERT INTO {table} (name, key, tat, allowed)
         SELECT {name}, {key}, {now}{cost}, {yes}{settings}
          WHERE {n} <= {burst}
         ON CONFLICT (name, key) DO UPDATE SET
           allowed = {next} <= {now}{tolerance},
           tat = CASE WHEN {next} <= {now}{tolerance} THEN {next} ELSE rwfw_rate_limits.tat END
         RETURNING allowed, tat, {now} AS now_at"
    )
    .optional(store.db())
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Taken {
        allowed: get_bool(&row, "allowed")?,
        tat: get_micros_required(&row, "tat")?,
        now: get_micros_required(&row, "now_at")?,
    }))
}

/// The key's `tat` (`None`: absent) and the database's clock, without writing.
pub(crate) async fn read(
    store: &Store,
    name: &str,
    key: &str,
) -> Result<(Option<i64>, i64), DbErr> {
    let table = table(store.backend());
    let now = store.now_sql();
    let row = sql!(
        "SELECT {now} AS now_at, r.tat FROM (SELECT 1 AS one) AS o
           LEFT JOIN {table} r ON r.name = {name} AND r.key = {key}"
    )
    .one(store.db())
    .await?;
    Ok((
        get_micros(&row, "tat")?,
        get_micros_required(&row, "now_at")?,
    ))
}

/// Give back this hit's `n·T`, only the part still ahead of the clock.
pub(crate) async fn undo(
    store: &Store,
    name: &str,
    key: &str,
    taken: i64,
    n: u32,
    params: Params,
) -> Result<(), DbErr> {
    let backend = store.backend();
    let table = table(backend);
    let now = store.now_sql();
    let settings = store.async_commit(200);
    let cost = params.cost(n);
    let taken_at = time_sql(backend, taken);
    let set = match backend {
        DatabaseBackend::Sqlite => {
            sql!("tat = tat - min({cost}, max({taken_at} - {now}, 0))")
        }
        _ => {
            let cost = cost as f64 / 1_000_000.0;
            sql!(
                "tat = tat - make_interval(secs => LEAST({cost}::float8,
                   GREATEST(EXTRACT(EPOCH FROM ({taken_at} - {now}))::float8, 0)))"
            )
        }
    };
    sql!(
        "UPDATE {table} SET {set}
          WHERE (name, key) IN (SELECT {name}, {key}{settings})"
    )
    .execute(store.db())
    .await?;
    Ok(())
}

/// Forget a key, or every key of a limit.
pub(crate) async fn reset(store: &Store, name: &str, key: Option<&str>) -> Result<u64, DbErr> {
    let table = table(store.backend());
    let settings = store.async_commit(200);
    let only = match key {
        Some(key) => sql!(" AND key = {key}"),
        None => Sql::new(),
    };
    sql!("DELETE FROM {table} WHERE name IN (SELECT {name}{settings}){only}")
        .execute(store.db())
        .await
}

fn get_bool(row: &sea_orm::QueryResult, column: &str) -> Result<bool, DbErr> {
    if let Ok(value) = row.try_get::<bool>("", column) {
        return Ok(value);
    }
    Ok(row.try_get::<i64>("", column)? != 0)
}
