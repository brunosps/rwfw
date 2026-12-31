//! The queue's SQL, in the dialect of each database: [`postgres`] and [`sqlite`] have the same
//! functions, and the ones here pick by the connection's backend. Internal: there is no driver
//! from outside.
//!
//! Every time comes from the statement on Postgres, `COALESCE($now, statement_timestamp())`,
//! where `$now` is set only with a test's clock; on SQLite it comes from Rust, as the text of
//! `Sql::time`, since the file is local and has no `now()`.

#[cfg(feature = "postgres")]
pub(crate) mod postgres;
#[cfg(feature = "sqlite")]
pub(crate) mod sqlite;

use chrono::{DateTime, Utc};
use sea_orm::{DbErr, QueryResult, RuntimeErr};

/// Run the driver function of `conn`'s backend: `dispatch!(conn, insert(conn, &job, now))`.
macro_rules! dispatch {
    ($conn:expr, $function:ident($($argument:expr),* $(,)?)) => {
        match sea_orm::ConnectionTrait::get_database_backend($conn) {
            #[cfg(feature = "postgres")]
            sea_orm::DatabaseBackend::Postgres => {
                $crate::jobs::driver::postgres::$function($($argument),*).await
            }
            #[cfg(feature = "sqlite")]
            sea_orm::DatabaseBackend::Sqlite => {
                $crate::jobs::driver::sqlite::$function($($argument),*).await
            }
            #[allow(unreachable_patterns)]
            other => Err(sea_orm::DbErr::Custom(format!(
                "the job queue does not run on {other:?}"
            ))),
        }
    };
}
pub(crate) use dispatch;

/// A job to insert, with every value of its row decided.
#[derive(Debug, Clone)]
pub(crate) struct NewJob {
    pub name: String,
    pub queue: String,
    pub priority: i16,
    pub args: serde_json::Value,
    pub tenant: String,
    pub user: Option<String>,
    /// The app's keys, `{"app.x": ".."}`, or none.
    pub values: Option<serde_json::Value>,
    pub key: Option<String>,
    /// `pending` or `active`, with a key.
    pub mode: Option<&'static str>,
    /// From now; ignored with `run_at`.
    pub delay_secs: f64,
    /// An absolute time on the app's clock.
    pub run_at: Option<DateTime<Utc>>,
    pub expire_after_ms: Option<i64>,
    pub max_attempts: Option<i32>,
    pub timeout_ms: Option<i32>,
    pub sensitive: bool,
    /// The tenant guard does not apply: the scope came from `.scope(..)`, or the type is
    /// unscoped.
    pub guard_free: bool,
    /// With `after_dead`: a dead job of the key inside this window holds it.
    pub after_dead_secs: Option<f64>,
    /// The schedule that enqueued the job, and the time it was for (R20).
    pub schedule: Option<String>,
    pub scheduled_for: Option<DateTime<Utc>>,
    /// The chain this job is a step of, as stored (R28).
    pub chain: Option<serde_json::Value>,
    /// The batch this job is a member of, and still owes a count to. A step that continues a
    /// chain already counted is born without one: it runs on its own.
    pub batch_id: Option<String>,
    /// The `traceparent` of who enqueued the job (R32).
    pub trace: Option<String>,
}

/// What an insert of the plain or unique form gave.
#[derive(Debug)]
pub(crate) enum Inserted {
    /// The id, and whether it went in `available`.
    New(i64, bool),
    /// No row: a conflict, a dead job of the key, or the tenant guard.
    Nothing,
}

/// Why an insert gave nothing, read right after it.
#[derive(Debug)]
pub(crate) enum Conflict {
    /// The session has a tenant, and the job would run with another (or none).
    #[cfg_attr(not(feature = "postgres"), allow(dead_code))]
    Tenant(String),
    /// A job holds the key.
    Holder(i64),
    /// A dead job of the key holds it until then.
    Dead(i64, DateTime<Utc>),
    /// Nothing holds it any more: insert again.
    Gone,
}

/// A claimed job, as the claim returns it.
#[derive(Debug, Clone)]
pub(crate) struct Claimed {
    pub id: i64,
    pub name: String,
    pub queue: String,
    pub args: Option<serde_json::Value>,
    pub tenant: String,
    pub user: Option<String>,
    pub values: Option<serde_json::Value>,
    pub attempt: i32,
    pub runs: i32,
    pub max_attempts: Option<i32>,
    pub timeout_ms: Option<i32>,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub snoozes: i32,
    pub releases: i32,
    pub decode_failures: i32,
    pub run_at: DateTime<Utc>,
    pub attempted_at: DateTime<Utc>,
    pub schedule: Option<String>,
    pub scheduled_for: Option<DateTime<Utc>>,
    /// The chain column as the claim read it: what `complete` clears and the next step carries.
    pub chain: Option<serde_json::Value>,
    /// The batch the job still owes a count to: `None` for a job outside a batch, and for a
    /// member that was already counted (a retry of it runs on its own).
    pub batch: Option<String>,
    /// The trace of who enqueued it, as stored.
    pub trace: Option<String>,
    /// What its steps recorded, as stored (R29).
    pub steps: Option<serde_json::Value>,
}

impl Claimed {
    /// Whether the job's end has to go through the group's settle: it is a chain step or an
    /// uncounted batch member.
    pub(crate) fn grouped(&self) -> bool {
        self.chain.is_some() || self.batch.is_some()
    }

    /// The job as its row is once a step recorded something (`keep_steps`): the attempt that runs
    /// is the first of what is left, and what the runner decides by counts from there.
    pub(crate) fn after_a_step(&self) -> Self {
        Self {
            attempt: 1,
            snoozes: 0,
            releases: 0,
            decode_failures: 0,
            expires_at: None,
            ..self.clone()
        }
    }
}

/// The row of a running job, as the write of a step found it (R29).
pub(crate) struct Owned {
    /// A cancel was asked.
    pub cancel: bool,
    /// The job has a savepoint open around the step (`ctx.db().begin()`).
    pub nested: bool,
}

impl Owned {
    fn read(row: &QueryResult) -> Result<Self, DbErr> {
        Ok(Self {
            cancel: get_bool(row, "cancel")?,
            nested: get_bool(row, "nested")?,
        })
    }
}

/// The fence of every transition after the claim: the run that owns the row. The reaper fences
/// without the worker, which is another process.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fence<'a> {
    pub id: i64,
    pub runs: i32,
    pub worker: Option<&'a str>,
}

/// A job going back to wait: what changes besides the state.
#[derive(Debug, Clone)]
pub(crate) struct Back {
    /// `scheduled` or `available`.
    pub available: bool,
    /// From now; ignored with `after_lease_secs`.
    pub delay_secs: f64,
    /// `run_at = lease_until + this` (a job whose blocking closure still runs).
    pub after_lease_secs: Option<f64>,
    /// `run_at` no sooner than `lease_until + this` (the reaper's rescue).
    pub floor_after_lease_secs: Option<f64>,
    /// `losses + 1` (the reaper's rescue).
    pub lost: bool,
    pub error: Option<String>,
    /// `attempt - 1`: the attempt is given back.
    pub give_back: bool,
    pub snooze: bool,
    /// `waits + 1`: a wait for a budget or a rate limit. Only this path writes the column, so a
    /// binary newer than the schema fails here, never at the enqueue.
    pub wait: bool,
    pub release: bool,
    pub decode_failure: bool,
    /// The wait of a `ctx.sleep_until` (R29): attempts at 0 and no error, since nothing failed.
    pub sleep: bool,
}

impl Back {
    /// A failed attempt that waits for its backoff (`retry_wait`): a schedule's next time may
    /// run it sooner. Not a snooze, a release, an unknown or undecodable job, nor the reaper's
    /// rescue, whose code may still run somewhere.
    pub(crate) fn is_retry(&self) -> bool {
        self.error.is_some()
            && !self.available
            && !self.give_back
            && !self.snooze
            && !self.wait
            && !self.release
            && !self.decode_failure
            && !self.sleep
            && !self.lost
            && self.after_lease_secs.is_none()
            && self.floor_after_lease_secs.is_none()
    }
}

/// What a transition back to waiting did.
#[derive(Debug)]
pub(crate) enum BackDone {
    /// The state it went to (`cancelled` when a cancel was asked).
    State(String),
    /// The fence found no row.
    Fenced,
}

/// A dead job's row, for its hook.
#[derive(Debug, Clone)]
pub(crate) struct DeadRow {
    pub queue: String,
    pub tenant: String,
    pub user: Option<String>,
    pub values: Option<serde_json::Value>,
    pub runs: i32,
}

/// A waiting job that died without running (`expired`, `off`, `unknown_kind`): its hook row, and
/// what the group needs.
#[derive(Debug, Clone)]
pub(crate) struct ColdDead {
    pub row: DeadRow,
    pub chain: Option<serde_json::Value>,
    /// The batch it owed a count to, `None` once counted or outside a batch. The statement
    /// that killed it marked it counted.
    pub batch: Option<String>,
}

/// The row of a batch, as `batch_in` inserts it once its members are in.
#[derive(Debug, Clone)]
pub(crate) struct NewBatch {
    pub id: String,
    pub name: String,
    pub tenant: String,
    pub user: Option<String>,
    pub values: Option<serde_json::Value>,
    pub total: i64,
    pub callbacks: Option<serde_json::Value>,
    /// No member went in: the batch is finished the moment it exists.
    pub finished: bool,
}

/// How many members of a batch ended, by how.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
}

impl Tally {
    pub(crate) fn total(&self) -> i64 {
        self.completed + self.failed + self.cancelled
    }
}

/// A batch after a count: what decides its callbacks.
#[derive(Debug, Clone)]
pub(crate) struct Counted {
    pub pending: i64,
    pub completed: i64,
    pub total: i64,
    pub cancelled_at: bool,
    /// This count made the first failure: the `catch` fires.
    pub fire_catch: bool,
    pub callbacks: Option<serde_json::Value>,
}

/// A member that ended and was not counted: the sweep's find.
#[derive(Debug, Clone)]
pub(crate) struct Unsettled {
    pub id: i64,
    pub state: String,
    /// A chain with steps still to run: a completion by a worker that did not advance it.
    pub unfinished_chain: Option<String>,
}

/// A batch's row, for the test harness.
#[cfg(feature = "testing")]
#[derive(Debug, Clone)]
pub(crate) struct BatchRow {
    pub name: String,
    pub total: i64,
    pub pending: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub caught: bool,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub finished: bool,
}

#[cfg(feature = "testing")]
pub(crate) fn batch_row_from(row: &QueryResult) -> Result<BatchRow, DbErr> {
    Ok(BatchRow {
        name: row.try_get("", "name")?,
        total: get_int(row, "total")?,
        pending: get_int(row, "pending")?,
        completed: get_int(row, "completed")?,
        failed: get_int(row, "failed")?,
        cancelled: get_int(row, "cancelled")?,
        caught: get_time(row, "caught_at")?.is_some(),
        cancelled_at: get_time(row, "cancelled_at")?,
        finished: get_time(row, "finished_at")?.is_some(),
    })
}

/// A running job whose lease lapsed, for the reaper.
#[derive(Debug, Clone)]
pub(crate) struct Lapsed {
    pub id: i64,
    pub name: String,
    pub attempt: i32,
    pub runs: i32,
    pub losses: i32,
    pub max_attempts: Option<i32>,
    pub worker_id: Option<String>,
    pub cancel_requested: bool,
    pub chain: Option<serde_json::Value>,
    /// As in [`Claimed::batch`].
    pub batch: Option<String>,
}

impl Lapsed {
    pub(crate) fn grouped(&self) -> bool {
        self.chain.is_some() || self.batch.is_some()
    }
}

/// A row of `rwfw_job_queues`.
#[derive(Debug, Clone, Default)]
pub(crate) struct QueueRow {
    pub name: String,
    pub paused_at: Option<DateTime<Utc>>,
    pub paused_reason: Option<String>,
    pub worked_at: Option<DateTime<Utc>>,
    pub worked_by: Option<String>,
    pub waiting: Option<i64>,
    pub sampled_at: Option<DateTime<Utc>>,
}

/// What `jobs:retry` reads of a row before it retries it.
#[derive(Debug, Clone)]
pub(crate) struct RetryTarget {
    pub state: String,
    pub name: String,
    pub has_args: bool,
    pub sensitive: bool,
    pub queue: String,
    /// A `rwfw.dead_hook` for this row still waits or runs.
    pub hook_pending: bool,
}

/// The columns `jobs:show` prints, in order.
pub(crate) const SHOW_COLUMNS: [&str; 35] = [
    "id",
    "name",
    "queue",
    "state",
    "priority",
    "attempt",
    "max_attempts",
    "runs",
    "run_at",
    "run_by",
    "created_at",
    "attempted_at",
    "finished_at",
    "lease_until",
    "worker_id",
    "tenant_id",
    "user_id",
    "scope_values",
    "unique_key",
    "unique_mode",
    "expires_at",
    "expire_after_ms",
    "timeout_ms",
    "snoozes",
    "releases",
    "losses",
    "decode_failures",
    "cancel_requested_at",
    "dead_reason",
    "last_error",
    "schedule",
    "scheduled_for",
    "trace",
    "sensitive",
    "args",
];

/// Who may see a job in `status_in` and `cancel_in`: every tenant, or one (`''` for none).
#[derive(Debug, Clone)]
pub(crate) struct Filter {
    pub all: bool,
    pub tenant: String,
}

/// The SQLSTATE of a database error (Postgres), or SQLite's extended code.
pub(crate) fn sqlstate(error: &DbErr) -> Option<String> {
    let runtime = match error {
        DbErr::Conn(runtime) | DbErr::Exec(runtime) | DbErr::Query(runtime) => runtime,
        _ => return None,
    };
    match runtime {
        RuntimeErr::SqlxError(sea_orm::sqlx::Error::Database(database)) => {
            database.code().map(|code| code.to_string())
        }
        _ => None,
    }
}

/// SQLSTATEs of a lock that was not got: `lock_timeout` (55P03), a deadlock (40P01) and a
/// serialization failure (40001). Nobody's fault but the moment's: the work is tried again.
pub(crate) fn is_lock_code(code: &str) -> bool {
    matches!(code, "55P03" | "40P01" | "40001")
}

pub(crate) fn is_lock_error(error: &DbErr) -> bool {
    sqlstate(error).is_some_and(|code| is_lock_code(&code))
}

/// A unique index refused the row: 23505, or SQLite's constraint codes.
pub(crate) fn is_unique_violation(error: &DbErr) -> bool {
    match sqlstate(error).as_deref() {
        Some("23505") | Some("2067") | Some("1555") => true,
        _ => error.to_string().contains("UNIQUE constraint failed"),
    }
}

/// The text of an error about the queue's table not being there.
pub(crate) fn is_missing_table(text: &str) -> bool {
    let table = (text.contains("rwfw_jobs")
        || text.contains("rwfw_job_queues")
        || text.contains("rwfw_job_throttles")
        || text.contains("rwfw_job_batches")
        || text.contains("rwfw_schedules"))
        && (text.contains("does not exist") || text.contains("no such table"));
    // The columns of R20 on a database migrated up to R19.
    let column = (text.contains("\"schedule\"")
        || text.contains("\"scheduled_for\"")
        || text.contains("column: schedule")
        || text.contains("column: scheduled_for")
        || text.contains("column: j.schedule")
        || text.contains("column: j.scheduled_for"))
        && (text.contains("does not exist")
            || text.contains("no such column")
            || text.contains("has no column"));
    table || column
}

/// The database is gone (3D000): the worker stops.
pub(crate) fn is_database_gone(error: &DbErr) -> bool {
    sqlstate(error).as_deref() == Some("3D000")
}

/// The pool was closed: the worker stops.
pub(crate) fn is_pool_closed(error: &DbErr) -> bool {
    matches!(
        error,
        DbErr::ConnectionAcquire(sea_orm::ConnAcquireErr::ConnectionClosed)
    ) || matches!(
        error,
        DbErr::Conn(RuntimeErr::SqlxError(sea_orm::sqlx::Error::PoolClosed))
            | DbErr::Exec(RuntimeErr::SqlxError(sea_orm::sqlx::Error::PoolClosed))
            | DbErr::Query(RuntimeErr::SqlxError(sea_orm::sqlx::Error::PoolClosed))
    )
}

/// An error of the data (SQLSTATE classes 22 and 23, less 23505): repeating the statement
/// fails the same way.
pub(crate) fn is_data_error(error: &DbErr) -> bool {
    match sqlstate(error) {
        Some(code) if code == "23505" => false,
        Some(code) => code.starts_with("22") || code.starts_with("23"),
        None => false,
    }
}

/// A database row's time: `timestamptz` on Postgres, the text of `Sql::time` on SQLite.
pub(crate) fn get_time(row: &QueryResult, column: &str) -> Result<Option<DateTime<Utc>>, DbErr> {
    if let Ok(value) = row.try_get::<Option<DateTime<Utc>>>("", column) {
        return Ok(value);
    }
    let text: Option<String> = row.try_get("", column)?;
    text.map(|text| parse_time(&text))
        .transpose()
        .map_err(|error| DbErr::Custom(format!("rwfw_jobs.{column}: {error}")))
}

/// `get_time` of a column that is never NULL.
pub(crate) fn get_time_required(row: &QueryResult, column: &str) -> Result<DateTime<Utc>, DbErr> {
    get_time(row, column)?.ok_or_else(|| DbErr::Custom(format!("rwfw_jobs.{column} is NULL")))
}

pub(crate) fn parse_time(text: &str) -> Result<DateTime<Utc>, chrono::ParseError> {
    DateTime::parse_from_rfc3339(text).map(|time| time.with_timezone(&Utc))
}

/// A JSON column: `jsonb` on Postgres, text on SQLite.
pub(crate) fn get_json(
    row: &QueryResult,
    column: &str,
) -> Result<Option<serde_json::Value>, DbErr> {
    if let Ok(value) = row.try_get::<Option<serde_json::Value>>("", column) {
        return Ok(value);
    }
    let text: Option<String> = row.try_get("", column)?;
    text.map(|text| serde_json::from_str(&text))
        .transpose()
        .map_err(|error| DbErr::Custom(format!("rwfw_jobs.{column}: {error}")))
}

/// A boolean column: `boolean` on Postgres, an integer on SQLite.
pub(crate) fn get_bool(row: &QueryResult, column: &str) -> Result<bool, DbErr> {
    if let Ok(value) = row.try_get::<bool>("", column) {
        return Ok(value);
    }
    Ok(row.try_get::<i64>("", column)? != 0)
}

/// An integer column, as `i64` whatever its width.
pub(crate) fn get_int(row: &QueryResult, column: &str) -> Result<i64, DbErr> {
    if let Ok(value) = row.try_get::<i64>("", column) {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<i32>("", column) {
        return Ok(i64::from(value));
    }
    Ok(i64::from(row.try_get::<i16>("", column)?))
}

/// `get_int` of a nullable column.
pub(crate) fn get_int_opt(row: &QueryResult, column: &str) -> Result<Option<i64>, DbErr> {
    if let Ok(value) = row.try_get::<Option<i64>>("", column) {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<Option<i32>>("", column) {
        return Ok(value.map(i64::from));
    }
    Ok(row.try_get::<Option<i16>>("", column)?.map(i64::from))
}

/// The claimed job of a row that the claim returned.
pub(crate) fn claimed_from(row: &QueryResult) -> Result<Claimed, DbErr> {
    Ok(Claimed {
        id: get_int(row, "id")?,
        name: row.try_get("", "name")?,
        queue: row.try_get("", "queue")?,
        args: get_json(row, "args")?,
        tenant: row.try_get("", "tenant_id")?,
        user: row.try_get("", "user_id")?,
        values: get_json(row, "scope_values")?,
        attempt: get_int(row, "attempt")? as i32,
        runs: get_int(row, "runs")? as i32,
        max_attempts: get_int_opt(row, "max_attempts")?.map(|v| v as i32),
        timeout_ms: get_int_opt(row, "timeout_ms")?.map(|v| v as i32),
        expires_at: get_time(row, "expires_at")?,
        created_at: get_time_required(row, "created_at")?,
        snoozes: get_int(row, "snoozes")? as i32,
        releases: get_int(row, "releases")? as i32,
        decode_failures: get_int(row, "decode_failures")? as i32,
        run_at: get_time_required(row, "run_at")?,
        attempted_at: get_time_required(row, "attempted_at")?,
        schedule: row.try_get("", "schedule")?,
        scheduled_for: get_time(row, "scheduled_for")?,
        chain: get_json(row, "chain")?,
        batch: row.try_get("", "batch_id")?,
        trace: row.try_get("", "trace")?,
        steps: get_json(row, "steps")?,
    })
}

/// The `JobInfo` of a row.
pub(crate) fn info_from(row: &QueryResult) -> Result<super::JobInfo, DbErr> {
    let state: String = row.try_get("", "state")?;
    Ok(super::JobInfo {
        id: super::JobId(get_int(row, "id")?),
        name: row.try_get("", "name")?,
        queue: row.try_get("", "queue")?,
        state: super::JobState::parse(&state)
            .ok_or_else(|| DbErr::Custom(format!("rwfw_jobs.state `{state}`")))?,
        attempt: get_int(row, "attempt")?.max(0) as u32,
        run_at: get_time_required(row, "run_at")?,
        created_at: get_time_required(row, "created_at")?,
        finished_at: get_time(row, "finished_at")?,
        tenant: row.try_get("", "tenant_id")?,
        user: row.try_get("", "user_id")?,
        last_error: row.try_get("", "last_error")?,
        dead_reason: row.try_get("", "dead_reason")?,
        priority: get_int(row, "priority")? as i16,
        schedule: row.try_get("", "schedule")?,
        scheduled_for: get_time(row, "scheduled_for")?,
    })
}

/// The columns `info_from` reads.
pub(crate) const INFO_COLUMNS: &str = "id, name, queue, state, attempt, run_at, created_at, \
     finished_at, tenant_id, user_id, last_error, dead_reason, priority, schedule, scheduled_for";

/// What the throttle that drops did.
#[derive(Debug)]
pub(crate) enum Dropped {
    Throttled(DateTime<Utc>),
    New(i64, bool),
    Duplicate(i64),
    /// A dead job of the key holds it (`after_dead`).
    Dead(i64, DateTime<Utc>),
}

pub(crate) fn lapsed_from(row: &QueryResult) -> Result<Lapsed, DbErr> {
    Ok(Lapsed {
        id: get_int(row, "id")?,
        name: row.try_get("", "name")?,
        attempt: get_int(row, "attempt")? as i32,
        runs: get_int(row, "runs")? as i32,
        losses: get_int(row, "losses")? as i32,
        max_attempts: get_int_opt(row, "max_attempts")?.map(|v| v as i32),
        worker_id: row.try_get("", "worker_id")?,
        cancel_requested: get_bool(row, "cancel")?,
        chain: get_json(row, "chain")?,
        batch: row.try_get("", "batch_id")?,
    })
}

/// What a hook reads of its dead job.
#[derive(Debug, Clone)]
pub(crate) struct HookTarget {
    pub name: String,
    pub args: Option<serde_json::Value>,
    pub dead_reason: Option<String>,
    pub last_error: Option<String>,
    pub attempt: i32,
    pub sensitive: bool,
    /// The dead row's `chain` holds a sensitive step's args: it goes with them.
    pub chain_sensitive: bool,
}

pub(crate) fn hook_target(row: &QueryResult) -> Result<HookTarget, DbErr> {
    Ok(HookTarget {
        name: row.try_get("", "name")?,
        args: get_json(row, "args")?,
        dead_reason: row.try_get("", "dead_reason")?,
        last_error: row.try_get("", "last_error")?,
        attempt: get_int(row, "attempt")? as i32,
        sensitive: get_bool(row, "sensitive")?,
        chain_sensitive: get_bool(row, "chain_sensitive")?,
    })
}
