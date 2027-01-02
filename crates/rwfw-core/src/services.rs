//! The database side of the cache, the rate limits and the budgets: a pool of their own, a
//! deadline on every operation, and a local breaker.
//!
//! - **The pool.** On Postgres, `database.service_connections` connections (4 by default),
//!   opened at their first use, that the app's code never gets: a `BEGIN` or a `SET` the app
//!   leaves on a connection of its own pool never reaches the cache, and a hot key empties this
//!   pool, not the app's. On SQLite the file has one writer, so the three use the app's
//!   connection, under the same deadline.
//! - **The deadline.** An operation that takes longer than its deadline is a failure of the
//!   database: "an error is a miss" only helps when the error comes fast. The statements also
//!   carry `lock_timeout` (see [`Store::async_commit`]). A cold pool, which must open its first
//!   connection, has 5 s.
//! - **The breaker.** After a failure, the service leaves the database alone for 5 s: the cache
//!   misses, the limits follow their `on_error`, the budgets refuse. `/health` shows it.

use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr};

use crate::clock::Clock;
use crate::sql::{Sql, sql};

/// How long a cold pool (at its first use, or after its connections idled out) has to open a
/// connection: a loaded database, or one that wakes up (Neon), takes longer than an operation's
/// deadline to accept one.
const CONNECT: Duration = Duration::from_secs(5);
/// How long a service leaves the database alone after a failure.
const BREAK: Duration = Duration::from_secs(5);
/// The most often a service logs that the database fails.
const WARN_EVERY: Duration = Duration::from_secs(60);

/// What an operation of a service failed with.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    /// The breaker is open: the database failed less than 5 s ago.
    #[error("the database failed a moment ago; not trying it for a few seconds")]
    Skipped,
    #[error("the database did not answer within {0:?}")]
    Timeout(Duration),
    #[error(transparent)]
    Database(#[from] DbErr),
}

/// One service's side of the database: the pool, the clock, and its breaker.
pub(crate) struct Store {
    db: DatabaseConnection,
    clock: Clock,
    /// `cache`, `rate limits` or `budgets`, for the log.
    service: &'static str,
    /// What the service does while the database fails, for the log.
    consequence: &'static str,
    state: Mutex<BreakerState>,
    /// An operation succeeded since the last failure: the pool has connected.
    warm: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct BreakerState {
    open_until: Option<Instant>,
    warned_at: Option<Instant>,
    missing_warned: bool,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

/// The pool the three services share: its own on Postgres, the app's on SQLite. On Postgres it
/// has the app's `statement_timeout_ms`, as the app's other pools do.
pub(crate) fn service_pool(
    db: &DatabaseConnection,
    size: Option<u32>,
    statement_timeout_ms: Option<u64>,
) -> DatabaseConnection {
    match db.get_database_backend() {
        #[cfg(feature = "postgres")]
        DatabaseBackend::Postgres => crate::jobs::worker::pools::make_limited(
            db,
            "rwfw_services",
            size.unwrap_or(4).max(1),
            CONNECT,
            statement_timeout_ms,
        ),
        _ => {
            let _ = (size, statement_timeout_ms);
            db.clone()
        }
    }
}

impl Store {
    pub(crate) fn new(
        db: DatabaseConnection,
        clock: Clock,
        service: &'static str,
        consequence: &'static str,
    ) -> Self {
        Self {
            db,
            clock,
            service,
            consequence,
            state: Mutex::new(BreakerState::default()),
            warm: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub(crate) fn db(&self) -> &DatabaseConnection {
        &self.db
    }

    pub(crate) fn backend(&self) -> DatabaseBackend {
        self.db.get_database_backend()
    }

    /// The time on the app's clock.
    pub(crate) fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    /// `{now}` of a statement: on Postgres the test clock's time when it is controlled, else the
    /// statement's own (`statement_timestamp()`, one clock for every instance); on SQLite, one
    /// file on one machine, the app's clock.
    pub(crate) fn now_sql(&self) -> Sql {
        match self.backend() {
            DatabaseBackend::Sqlite => {
                let micros = micros(self.clock.now());
                sql!("{micros}")
            }
            _ => {
                let at = self.clock.is_controlled().then(|| self.clock.now());
                sql!("COALESCE({at}::timestamptz, statement_timestamp())")
            }
        }
    }

    /// The `FROM` that turns synchronous commit off for this statement alone, with a
    /// `lock_timeout`: a CTE nobody reads would not run, a subselect in `FROM` does. On SQLite,
    /// a one-row `FROM`.
    pub(crate) fn async_commit(&self, lock_ms: u32) -> Sql {
        self.commit_settings("off", lock_ms)
    }

    /// The same with synchronous commit on, whatever the database's default: the durable writes
    /// of the budgets.
    pub(crate) fn sync_commit(&self, lock_ms: u32) -> Sql {
        self.commit_settings("on", lock_ms)
    }

    fn commit_settings(&self, commit: &'static str, lock_ms: u32) -> Sql {
        let item = self.settings_item(commit, lock_ms);
        sql!(" FROM {item}")
    }

    /// The subselect of [`async_commit`](Self::async_commit) alone, to join with another `FROM`.
    pub(crate) fn async_item(&self, lock_ms: u32) -> Sql {
        self.settings_item("off", lock_ms)
    }

    /// For a statement whose first lock comes from a data-modifying CTE (a `DELETE … RETURNING`
    /// that the rest reads), on Postgres: the settings of [`sync_commit`](Self::sync_commit) as a
    /// CTE of their own, `rwfw_settings`, and the condition for that `DELETE`'s `WHERE`. The
    /// condition is an uncorrelated `EXISTS`, which the plan runs once before the scan: the
    /// `lock_timeout` holds for the `DELETE`'s row locks, and the commit is synchronous even when
    /// the `DELETE` finds nothing. A subselect joined in the `FROM` runs where the plan puts it,
    /// which can be after the locks.
    pub(crate) fn sync_gate(&self, lock_ms: u32) -> (Sql, Sql) {
        let lock = format!("{lock_ms}ms");
        (
            sql!(
                "rwfw_settings AS MATERIALIZED (
                   SELECT set_config('synchronous_commit', 'on', true) AS commit_mode,
                          set_config('lock_timeout', {lock}, true) AS lock_wait)"
            ),
            sql!("EXISTS (SELECT 1 FROM rwfw_settings)"),
        )
    }

    fn settings_item(&self, commit: &'static str, lock_ms: u32) -> Sql {
        match self.backend() {
            DatabaseBackend::Sqlite => sql!("(SELECT 1) AS rwfw_settings"),
            _ => {
                let lock = format!("{lock_ms}ms");
                sql!(
                    "(SELECT set_config('synchronous_commit', {commit}, true),
                             set_config('lock_timeout', {lock}, true)) AS rwfw_settings"
                )
            }
        }
    }

    /// Whether the breaker is open: the database failed less than 5 s ago.
    pub(crate) fn failing(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.open_until.is_some_and(|until| Instant::now() < until)
    }

    /// Run `operation` within `deadline`. A failure opens the breaker for 5 s and is logged at
    /// most once a minute; a missing table once per process, with the way out.
    pub(crate) async fn run<T, F>(&self, deadline: Duration, operation: F) -> Result<T, StoreError>
    where
        F: Future<Output = Result<T, DbErr>>,
    {
        if self.failing() {
            return Err(StoreError::Skipped);
        }
        let deadline = if self.cold() {
            deadline.max(CONNECT)
        } else {
            deadline
        };
        let result = match tokio::time::timeout(deadline, operation).await {
            Ok(Ok(value)) => {
                self.warm.store(true, std::sync::atomic::Ordering::Relaxed);
                return Ok(value);
            }
            Ok(Err(error)) => StoreError::Database(error),
            Err(_) => StoreError::Timeout(deadline),
        };
        self.failed(&result);
        Err(result)
    }

    /// Run a cleanup within `deadline`, without the breaker: a slow sweep must not send the
    /// requests of the next 5 s to their fallback. A missing table is logged as by [`run`]
    /// (once per process); another failure at `debug`, since the next round tries again.
    ///
    /// [`run`]: Self::run
    pub(crate) async fn background<T, F>(
        &self,
        deadline: Duration,
        operation: F,
    ) -> Result<T, StoreError>
    where
        F: Future<Output = Result<T, DbErr>>,
    {
        if self.failing() {
            return Err(StoreError::Skipped);
        }
        let error = match tokio::time::timeout(deadline.max(CONNECT), operation).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(error)) => StoreError::Database(error),
            Err(_) => StoreError::Timeout(deadline),
        };
        if let StoreError::Database(error) = &error
            && let Some(table) = missing_table(error)
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.missing_warned {
                state.missing_warned = true;
                tracing::warn!(
                    target: "rwfw::limits",
                    "the table {table} is missing: run `migrate`; until then the {} {}",
                    self.service,
                    self.consequence
                );
            }
        } else {
            tracing::debug!(target: "rwfw::limits", "{}: a cleanup failed: {error}", self.service);
        }
        Err(error)
    }

    /// Whether the next operation may have to open the pool's first connection.
    fn cold(&self) -> bool {
        if !self.warm.load(std::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        match self.backend() {
            #[cfg(feature = "postgres")]
            DatabaseBackend::Postgres => self.db.get_postgres_connection_pool().size() == 0,
            _ => false,
        }
    }

    fn failed(&self, error: &StoreError) {
        self.warm.store(false, std::sync::atomic::Ordering::Relaxed);
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.open_until = Some(now + BREAK);
        if let StoreError::Database(error) = error
            && let Some(table) = missing_table(error)
        {
            if !state.missing_warned {
                state.missing_warned = true;
                tracing::warn!(
                    target: "rwfw::limits",
                    "the table {table} is missing: run `migrate`; until then the {} {}",
                    self.service,
                    self.consequence
                );
            }
            return;
        }
        if state
            .warned_at
            .is_none_or(|at| now.duration_since(at) >= WARN_EVERY)
        {
            state.warned_at = Some(now);
            tracing::warn!(
                target: "rwfw::limits",
                "{}: the database failed ({error}); the {} {} until it answers",
                self.service,
                self.service,
                self.consequence
            );
        }
    }
}

/// The table an error says is missing, when it is one of the R21 tables.
pub(crate) fn missing_table(error: &DbErr) -> Option<&'static str> {
    const TABLES: [&str; 6] = [
        "rwfw_budget_reservations",
        "rwfw_budget_spend",
        "rwfw_budget_slots",
        "rwfw_budgets",
        "rwfw_rate_limits",
        "rwfw_cache",
    ];
    TABLES
        .into_iter()
        .find(|table| crate::db_errors::is_missing(error, table))
}

/// Microseconds since 1970: the instants of the SQLite tables and of the memory stores.
pub(crate) fn micros(at: DateTime<Utc>) -> i64 {
    at.timestamp_micros()
}

/// The instant of `micros`, saturating at the ends.
pub(crate) fn from_micros(micros: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(micros).unwrap_or(if micros < 0 {
        DateTime::<Utc>::MIN_UTC
    } else {
        DateTime::<Utc>::MAX_UTC
    })
}

/// A `Duration` in microseconds, saturating.
pub(crate) fn duration_micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

/// A time column read as microseconds: `timestamptz` on Postgres, `INTEGER` on SQLite.
pub(crate) fn get_micros(row: &sea_orm::QueryResult, column: &str) -> Result<Option<i64>, DbErr> {
    if let Ok(value) = row.try_get::<Option<i64>>("", column) {
        return Ok(value);
    }
    let value: Option<DateTime<Utc>> = row.try_get("", column)?;
    Ok(value.map(micros))
}

/// `get_micros` of a column that is never NULL.
pub(crate) fn get_micros_required(row: &sea_orm::QueryResult, column: &str) -> Result<i64, DbErr> {
    get_micros(row, column)?.ok_or_else(|| DbErr::Custom(format!("{column} is NULL")))
}

/// "Long ago": `'epoch'` on Postgres, `0` on SQLite.
pub(crate) fn epoch(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("0"),
        _ => sql!("'epoch'::timestamptz"),
    }
}

/// `GREATEST` on Postgres, `max` on SQLite.
pub(crate) fn greatest(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("max"),
        _ => sql!("GREATEST"),
    }
}

/// A boolean column as read: `bool` on Postgres, an integer on SQLite.
pub(crate) fn get_bool(row: &sea_orm::QueryResult, column: &str) -> Result<bool, DbErr> {
    if let Ok(value) = row.try_get::<bool>("", column) {
        return Ok(value);
    }
    Ok(row.try_get::<i64>("", column)? != 0)
}

/// A time for a statement: `timestamptz` on Postgres, microseconds on SQLite.
pub(crate) fn time_sql(backend: DatabaseBackend, at_micros: i64) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("{at_micros}"),
        _ => {
            let at = from_micros(at_micros);
            sql!("{at}::timestamptz")
        }
    }
}

/// `duration` added to a time of a statement: `+ make_interval(..)` on Postgres, `+ µs` on
/// SQLite.
pub(crate) fn plus(backend: DatabaseBackend, duration_us: i64) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!(" + {duration_us}"),
        _ => {
            let secs = duration_us as f64 / 1_000_000.0;
            sql!(" + make_interval(secs => {secs}::float8)")
        }
    }
}

/// One round of the services' cleanup, from the worker's maintenance: a batch of the cache, of
/// the rate limits and of the budgets, each within 2 s and without the breaker. An app without
/// a worker cleans as it writes.
pub(crate) async fn maintain(state: &crate::app::AppState) {
    let _ = state.cache.sweep().await;
    let _ = state.limits.sweep().await;
    let _ = state.budgets.maintain().await;
}

/// The tables a sweep goes through in key order, deleting what expired: a row is read only
/// while it is live, so the sweep only gives the space back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Swept {
    /// `rwfw_cache`: `expires_at` past.
    Cache,
    /// `rwfw_rate_limits`: `tat` past, the same as an absent key.
    RateLimits,
}

/// How many keys a sweep looks at.
pub(crate) const SWEEP_BATCH: i64 = 500;

/// Where the last sweep of a table stopped.
#[derive(Debug, Default)]
pub(crate) struct Cursor(Mutex<Option<(String, String)>>);

impl Cursor {
    fn get(&self) -> Option<(String, String)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, at: Option<(String, String)>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = at;
    }
}

/// Sweep the next batch of `SWEEP_BATCH` keys after the cursor, and move it: `(deleted, done)`,
/// `done` when the batch reached the end of the table and the cursor went back to the start.
/// The expiry goes in the `WHERE` of the `DELETE`, which the row's lock checks again: a row
/// written again between the read and the delete stays.
pub(crate) async fn sweep(
    db: &DatabaseConnection,
    now: Sql,
    swept: Swept,
    cursor: &Cursor,
) -> Result<(u64, bool), DbErr> {
    let backend = db.get_database_backend();
    let public = if backend == DatabaseBackend::Sqlite {
        ""
    } else {
        "public."
    };
    let (table, first, expired) = match (swept, public) {
        (Swept::Cache, "") => ("rwfw_cache", "tenant_id", sql!("expires_at <= {now}")),
        (Swept::Cache, _) => (
            "public.rwfw_cache",
            "tenant_id",
            sql!("expires_at <= {now}"),
        ),
        (Swept::RateLimits, "") => ("rwfw_rate_limits", "name", sql!("tat <= {now}")),
        (Swept::RateLimits, _) => ("public.rwfw_rate_limits", "name", sql!("tat <= {now}")),
    };
    let from = cursor.get();
    let after = match &from {
        Some((a, b)) => sql!(" WHERE ({first:raw}, key) > ({a}, {b})"),
        None => Sql::new(),
    };
    let last = sql!(
        "SELECT {first:raw} AS a, key AS b FROM (
           SELECT {first:raw}, key FROM {table:raw}{after} ORDER BY {first:raw}, key LIMIT {SWEEP_BATCH}
         ) AS batch ORDER BY {first:raw} DESC, key DESC LIMIT 1"
    )
    .optional(db)
    .await?;
    let Some(last) = last else {
        cursor.set(None);
        return Ok((0, true));
    };
    let (a, b): (String, String) = (last.try_get("", "a")?, last.try_get("", "b")?);
    let lower = match &from {
        Some((from_a, from_b)) => sql!(" AND ({first:raw}, key) > ({from_a}, {from_b})"),
        None => Sql::new(),
    };
    let deleted =
        sql!("DELETE FROM {table:raw} WHERE ({first:raw}, key) <= ({a}, {b}){lower} AND {expired}")
            .execute(db)
            .await?;
    // Whether anything follows: the next sweep starts over when nothing does.
    let rest =
        sql!("SELECT 1 AS one FROM {table:raw} WHERE ({first:raw}, key) > ({a}, {b}) LIMIT 1")
            .optional(db)
            .await?;
    if rest.is_none() {
        cursor.set(None);
        Ok((deleted, true))
    } else {
        cursor.set(Some((a, b)));
        Ok((deleted, false))
    }
}

/// The arguments of a command of the services (`cache:*`, `limits:*`, `budgets:*`): the
/// positional ones, and the `--option value` (or `--option=value`) among `allowed`.
#[derive(Debug, Default)]
pub(crate) struct Args {
    pub(crate) positional: Vec<String>,
    pub(crate) options: std::collections::HashMap<String, String>,
}

impl Args {
    pub(crate) fn parse(command: &str, args: &[String], allowed: &[&str]) -> anyhow::Result<Args> {
        let mut parsed = Args::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(option) = arg.strip_prefix("--") else {
                parsed.positional.push(arg.clone());
                continue;
            };
            let (option, value) = match option.split_once('=') {
                Some((option, value)) => (option, Some(value.to_string())),
                None => (option, None),
            };
            if !allowed.contains(&option) {
                anyhow::bail!("`{command}` does not take --{option}");
            }
            let value = match value {
                Some(value) => value,
                None => args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--{option} needs a value"))?
                    .clone(),
            };
            parsed.options.insert(option.to_string(), value);
        }
        Ok(parsed)
    }

    pub(crate) fn option(&self, name: &str) -> Option<&str> {
        self.options.get(name).map(String::as_str)
    }

    /// At most `max` positional arguments, named by `usage` in the error.
    pub(crate) fn at_most(&self, command: &str, max: usize, usage: &str) -> anyhow::Result<()> {
        if self.positional.len() > max {
            anyhow::bail!("usage: {command} {usage}");
        }
        Ok(())
    }
}

/// A command's database error, with the way out when an R21 table is missing.
pub(crate) fn command_error(error: DbErr) -> anyhow::Error {
    match missing_table(&error) {
        Some(table) => {
            anyhow::anyhow!("the {table} table is missing: run the app's `migrate` command")
        }
        None => error.into(),
    }
}

/// The note of a command on a `memory` driver, which lives in each process.
pub(crate) fn memory_note(what: &str, out: &mut impl std::io::Write) -> std::io::Result<()> {
    writeln!(
        out,
        "The {what} use the memory driver (`auto` on SQLite): each process keeps its own, and a \
         command does not reach them. This works on the table only."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_table_is_recognised_on_both_backends() {
        use crate::db_errors::answered;
        for (code, text, table) in [
            (
                "42P01",
                "relation \"public.rwfw_cache\" does not exist",
                Some("rwfw_cache"),
            ),
            (
                "42P01",
                "relação \"public.rwfw_cache\" não existe",
                Some("rwfw_cache"),
            ),
            (
                "1",
                "no such table: rwfw_budget_spend",
                Some("rwfw_budget_spend"),
            ),
            ("42P01", "relation \"things\" does not exist", None),
            ("40P01", "rwfw_cache: deadlock detected", None),
        ] {
            assert_eq!(missing_table(&answered(code, text)), table, "{text}");
        }
    }

    #[test]
    fn micros_round_trip_and_saturate() {
        let at = DateTime::parse_from_rfc3339("2026-12-13T10:00:00.123456Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(from_micros(micros(at)), at);
        assert_eq!(from_micros(i64::MIN), DateTime::<Utc>::MIN_UTC);
    }
}
