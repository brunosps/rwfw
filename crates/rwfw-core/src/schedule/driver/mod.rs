//! The scheduler's SQL, in the dialect of each database: [`postgres`] and [`sqlite`] have the
//! same functions. Every time goes as `Sql::time`: a `timestamptz` on Postgres, the text of
//! `now_iso()` on SQLite, which compares as text with the rows already there.

#[cfg(feature = "postgres")]
pub(crate) mod postgres;
#[cfg(feature = "sqlite")]
pub(crate) mod sqlite;

use chrono::{DateTime, Utc};
use sea_orm::{DbErr, QueryResult};

use crate::jobs::driver::{get_int, get_int_opt, get_json, get_time, get_time_required};

/// Run the driver function of `conn`'s backend: `dispatch!(conn, lock(conn, ..))`.
macro_rules! dispatch {
    ($conn:expr, $function:ident($($argument:expr),* $(,)?)) => {
        match sea_orm::ConnectionTrait::get_database_backend($conn) {
            #[cfg(feature = "postgres")]
            sea_orm::DatabaseBackend::Postgres => {
                $crate::schedule::driver::postgres::$function($($argument),*).await
            }
            #[cfg(feature = "sqlite")]
            sea_orm::DatabaseBackend::Sqlite => {
                $crate::schedule::driver::sqlite::$function($($argument),*).await
            }
            #[allow(unreachable_patterns)]
            other => Err(sea_orm::DbErr::Custom(format!(
                "the scheduler does not run on {other:?}"
            ))),
        }
    };
}
pub(crate) use dispatch;

/// A schedule as the boot registers it.
#[derive(Debug, Clone)]
pub(crate) struct Register {
    pub name: String,
    pub job: String,
    pub args: serde_json::Value,
    pub definition: String,
    pub on_missed: String,
    pub on_overlap: String,
    /// The next time by this definition, from `at`.
    pub next_at: DateTime<Utc>,
}

/// What the loop reads of a row at each turn.
#[derive(Debug, Clone)]
pub(crate) struct ViewRow {
    pub name: String,
    pub definition: String,
    pub defined_at: DateTime<Utc>,
    pub through: DateTime<Utc>,
    pub paused: bool,
}

/// A row a round locked, with the round's time.
#[derive(Debug, Clone)]
pub(crate) struct Locked {
    pub definition: String,
    pub defined_at: DateTime<Utc>,
    pub through: DateTime<Utc>,
    pub last_job_id: Option<i64>,
    pub last_outcome: Option<String>,
    pub streak: i64,
    pub now: DateTime<Utc>,
}

/// What a round writes. `through` becomes the round's time, unless the mark is ahead of it
/// (`GREATEST`), or `reset` sets it back to the round's time (the clock went back).
#[derive(Debug, Clone)]
pub(crate) struct Finish {
    pub name: String,
    pub read_through: DateTime<Utc>,
    pub now: DateTime<Utc>,
    pub reset: bool,
    pub next_at: DateTime<Utc>,
    pub last_at: Option<DateTime<Utc>>,
    pub last_job_id: Option<i64>,
    /// `None` keeps the last one.
    pub outcome: Option<&'static str>,
    pub new_at: Option<DateTime<Utc>>,
    pub missed: i64,
    pub skipped: i64,
    pub streak: i64,
}

/// A whole row, for the commands and the alarms.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub name: String,
    pub job: String,
    pub args: serde_json::Value,
    pub definition: String,
    pub defined_at: DateTime<Utc>,
    pub on_missed: String,
    pub on_overlap: String,
    pub through: DateTime<Utc>,
    pub next_at: DateTime<Utc>,
    pub last_at: Option<DateTime<Utc>>,
    pub last_job_id: Option<i64>,
    pub last_outcome: Option<String>,
    pub last_new_at: Option<DateTime<Utc>>,
    pub handled_at: Option<DateTime<Utc>>,
    pub manual_at: Option<DateTime<Utc>>,
    pub failed_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub missed: i64,
    pub skipped: i64,
    pub streak: i64,
    pub paused_at: Option<DateTime<Utc>>,
    pub paused_reason: Option<String>,
    pub seen_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    /// The last job's state, when it is still in `rwfw_jobs`.
    pub last_state: Option<String>,
}

pub(crate) const ROW_COLUMNS: &str = "s.name, s.job, s.args, s.definition, s.defined_at, \
     s.on_missed, s.on_overlap, s.through, s.next_at, s.last_at, s.last_job_id, s.last_outcome, \
     s.last_new_at, s.handled_at, s.manual_at, s.failed_at, s.last_error, s.missed, s.skipped, \
     s.streak, s.paused_at, s.paused_reason, s.seen_at, s.created_at, j.state AS last_state";

pub(crate) fn row_from(row: &QueryResult) -> Result<Row, DbErr> {
    Ok(Row {
        name: row.try_get("", "name")?,
        job: row.try_get("", "job")?,
        args: get_json(row, "args")?.unwrap_or(serde_json::Value::Null),
        definition: row.try_get("", "definition")?,
        defined_at: get_time_required(row, "defined_at")?,
        on_missed: row.try_get("", "on_missed")?,
        on_overlap: row.try_get("", "on_overlap")?,
        through: get_time_required(row, "through")?,
        next_at: get_time_required(row, "next_at")?,
        last_at: get_time(row, "last_at")?,
        last_job_id: get_int_opt(row, "last_job_id")?,
        last_outcome: row.try_get("", "last_outcome")?,
        last_new_at: get_time(row, "last_new_at")?,
        handled_at: get_time(row, "handled_at")?,
        manual_at: get_time(row, "manual_at")?,
        failed_at: get_time(row, "failed_at")?,
        last_error: row.try_get("", "last_error")?,
        missed: get_int(row, "missed")?,
        skipped: get_int(row, "skipped")?,
        streak: get_int(row, "streak")?,
        paused_at: get_time(row, "paused_at")?,
        paused_reason: row.try_get("", "paused_reason")?,
        seen_at: get_time_required(row, "seen_at")?,
        created_at: get_time_required(row, "created_at")?,
        last_state: row.try_get("", "last_state")?,
    })
}

pub(crate) fn view_from(row: &QueryResult) -> Result<ViewRow, DbErr> {
    Ok(ViewRow {
        name: row.try_get("", "name")?,
        definition: row.try_get("", "definition")?,
        defined_at: get_time_required(row, "defined_at")?,
        through: get_time_required(row, "through")?,
        paused: get_time(row, "paused_at")?.is_some(),
    })
}

pub(crate) fn locked_from(row: &QueryResult, now: DateTime<Utc>) -> Result<Locked, DbErr> {
    Ok(Locked {
        definition: row.try_get("", "definition")?,
        defined_at: get_time_required(row, "defined_at")?,
        through: get_time_required(row, "through")?,
        last_job_id: get_int_opt(row, "last_job_id")?,
        last_outcome: row.try_get("", "last_outcome")?,
        streak: get_int(row, "streak")?,
        now,
    })
}

/// The text of an error about the scheduler's table not being there.
pub(crate) fn is_missing_table(text: &str) -> bool {
    text.contains("rwfw_schedules")
        && (text.contains("does not exist") || text.contains("no such table"))
}
