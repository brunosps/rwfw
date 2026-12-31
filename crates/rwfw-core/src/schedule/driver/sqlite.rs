//! The scheduler's SQL on SQLite: the structure of Postgres's, in SQLite's dialect. No
//! `FOR UPDATE`: a round's first statement is a write on its row, which takes the write lock at
//! once (and waits the `busy_timeout` behind another connection). The times come from Rust.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbErr};

use super::{
    Finish, Locked, ROW_COLUMNS, Register, Row, ViewRow, locked_from, row_from, view_from,
};
use crate::jobs::JobInfo;
use crate::jobs::driver::{INFO_COLUMNS, get_int, get_json, info_from};
use crate::sql::{Sql, sql};

fn at(now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    now.unwrap_or_else(Utc::now)
}

pub(crate) async fn now(
    _db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<DateTime<Utc>, DbErr> {
    Ok(at(now))
}

pub(crate) async fn definition_of(
    db: &impl ConnectionTrait,
    name: &str,
) -> Result<Option<String>, DbErr> {
    let row = sql!("SELECT definition FROM rwfw_schedules WHERE name = {name}")
        .optional(db)
        .await?;
    row.map(|row| row.try_get("", "definition")).transpose()
}

/// Register a schedule. SQLite writes one transaction at a time: it never skips a row.
pub(crate) async fn upsert(
    db: &impl ConnectionTrait,
    schedule: &Register,
    at: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let Register {
        name,
        job,
        args,
        definition,
        on_missed,
        on_overlap,
        next_at,
    } = schedule.clone();
    let args = args.to_string();
    let at = Sql::time(at);
    let next_at = Sql::time(next_at);
    sql!(
        "INSERT INTO rwfw_schedules (name, job, args, definition, defined_at, on_missed,
                                     on_overlap, through, next_at, seen_at, created_at)
         VALUES ({name}, {job}, {args}, {definition}, {at}, {on_missed}, {on_overlap}, {at},
                 {next_at}, {at}, {at})
         ON CONFLICT (name) DO UPDATE SET
            seen_at = excluded.seen_at, job = excluded.job, args = excluded.args,
            on_missed = excluded.on_missed, on_overlap = excluded.on_overlap,
            defined_at = CASE WHEN rwfw_schedules.definition = excluded.definition
                              THEN rwfw_schedules.defined_at ELSE excluded.defined_at END,
            next_at = CASE WHEN rwfw_schedules.definition = excluded.definition
                           THEN rwfw_schedules.next_at ELSE excluded.next_at END,
            definition = excluded.definition"
    )
    .execute(db)
    .await?;
    Ok(true)
}

pub(crate) async fn view(
    db: &impl ConnectionTrait,
    names: &[String],
) -> Result<Vec<ViewRow>, DbErr> {
    let rows = sql!(
        "SELECT name, definition, defined_at, through, paused_at FROM rwfw_schedules
          WHERE name IN ({names:list})"
    )
    .all(db)
    .await?;
    rows.iter().map(view_from).collect()
}

/// The first statement of the round's transaction writes the row (to itself), so the round
/// holds the write lock from here to its commit.
pub(crate) async fn lock(
    tx: &impl ConnectionTrait,
    name: &str,
    due: DateTime<Utc>,
    now: Option<DateTime<Utc>>,
) -> Result<Option<Locked>, DbErr> {
    let round_now = at(now);
    let due = Sql::time(due);
    let row = sql!(
        "UPDATE rwfw_schedules SET handled_at = handled_at
          WHERE name = {name} AND paused_at IS NULL AND through < {due}
         RETURNING definition, defined_at, through, last_job_id, last_outcome, streak"
    )
    .optional(tx)
    .await?;
    row.map(|row| locked_from(&row, round_now)).transpose()
}

pub(crate) async fn job_state(
    tx: &impl ConnectionTrait,
    id: i64,
    job: &str,
) -> Result<Option<(String, bool)>, DbErr> {
    let row = sql!(
        "SELECT state, retry_wait AND steps IS NULL AS retry_wait FROM rwfw_jobs
          WHERE id = {id} AND name = {job}"
    )
    .optional(tx)
    .await?;
    row.map(|row| Ok((row.try_get("", "state")?, get_int(&row, "retry_wait")? != 0)))
        .transpose()
}

pub(crate) async fn job_schedule(
    tx: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<Option<String>>, DbErr> {
    let row = sql!("SELECT schedule FROM rwfw_jobs WHERE id = {id}")
        .optional(tx)
        .await?;
    row.map(|row| row.try_get("", "schedule")).transpose()
}

pub(crate) async fn advance(
    tx: &impl ConnectionTrait,
    id: i64,
    scheduled_for: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Option<String>, DbErr> {
    let row = sql!(
        "SELECT expire_after_ms FROM rwfw_jobs
          WHERE id = {id} AND state = 'scheduled' AND retry_wait = 1 AND steps IS NULL"
    )
    .optional(tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let expire: Option<i64> = row.try_get("", "expire_after_ms")?;
    let expires_at = match expire {
        Some(ms) => Sql::time(now + chrono::Duration::milliseconds(ms)),
        None => sql!("expires_at"),
    };
    let scheduled_for = Sql::time(scheduled_for);
    let run_at = Sql::time(now);
    let row = sql!(
        "UPDATE rwfw_jobs
            SET state = 'available', run_at = {run_at}, scheduled_for = {scheduled_for},
                expires_at = {expires_at}
          WHERE id = {id} AND state = 'scheduled' AND retry_wait = 1 AND steps IS NULL
         RETURNING queue"
    )
    .optional(tx)
    .await?;
    row.map(|row| row.try_get("", "queue")).transpose()
}

pub(crate) async fn finish(tx: &impl ConnectionTrait, finish: &Finish) -> Result<u64, DbErr> {
    let Finish {
        name,
        read_through,
        now,
        reset,
        next_at,
        last_at,
        last_job_id,
        outcome,
        new_at,
        missed,
        skipped,
        streak,
    } = finish.clone();
    let read_through = Sql::time(read_through);
    // A clock that went back starts again from now: the mark, and a definition time the
    // wrong clock put in the future.
    let (through, defined_at) = if reset {
        let now_b = Sql::time(now);
        (Sql::time(now), sql!("min(defined_at, {now_b})"))
    } else {
        let now = Sql::time(now);
        (sql!("max(through, {now})"), sql!("defined_at"))
    };
    let handled = Sql::time(now);
    let next_at = Sql::time(next_at);
    let last_at = match last_at {
        Some(at) => Sql::time(at),
        None => sql!("last_at"),
    };
    let new_at = match new_at {
        Some(at) => Sql::time(at),
        None => sql!("last_new_at"),
    };
    let outcome = outcome.map(str::to_string);
    sql!(
        "UPDATE rwfw_schedules
            SET through = {through}, defined_at = {defined_at}, next_at = {next_at},
                last_at = {last_at}, last_job_id = COALESCE({last_job_id}, last_job_id),
                last_outcome = COALESCE({outcome}, last_outcome),
                last_new_at = {new_at}, handled_at = {handled}, missed = missed + {missed},
                skipped = skipped + {skipped}, streak = {streak}, failed_at = NULL,
                last_error = NULL
          WHERE name = {name} AND through = {read_through}"
    )
    .execute(tx)
    .await
}

pub(crate) async fn fail(
    db: &impl ConnectionTrait,
    name: &str,
    error: &str,
    at: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let at = Sql::time(at);
    sql!("UPDATE rwfw_schedules SET failed_at = {at}, last_error = {error} WHERE name = {name}")
        .execute(db)
        .await
}

pub(crate) async fn prune(
    db: &impl ConnectionTrait,
    keep: &[String],
    cutoff: DateTime<Utc>,
) -> Result<Vec<String>, DbErr> {
    let cutoff = Sql::time(cutoff);
    let kept = if keep.is_empty() {
        Sql::new()
    } else {
        sql!(" AND name NOT IN ({keep:list})")
    };
    let rows = sql!("DELETE FROM rwfw_schedules WHERE seen_at < {cutoff}{kept} RETURNING name")
        .all(db)
        .await?;
    rows.iter().map(|row| row.try_get("", "name")).collect()
}

pub(crate) async fn rows(
    db: &impl ConnectionTrait,
    names: Option<&[String]>,
) -> Result<Vec<Row>, DbErr> {
    let filter = match names {
        Some(names) => sql!(" WHERE s.name IN ({names:list})"),
        None => Sql::new(),
    };
    let rows = sql!(
        "SELECT {ROW_COLUMNS:raw}
           FROM rwfw_schedules s
           LEFT JOIN rwfw_jobs j ON j.id = s.last_job_id AND j.name = s.job{filter}
          ORDER BY s.name"
    )
    .all(db)
    .await?;
    rows.iter().map(row_from).collect()
}

pub(crate) async fn recent_jobs(
    db: &impl ConnectionTrait,
    name: &str,
    limit: i64,
) -> Result<Vec<JobInfo>, DbErr> {
    let rows = sql!(
        "SELECT {INFO_COLUMNS:raw} FROM rwfw_jobs WHERE schedule = {name}
          ORDER BY id DESC LIMIT {limit}"
    )
    .all(db)
    .await?;
    rows.iter().map(info_from).collect()
}

pub(crate) async fn lock_for_run(
    tx: &impl ConnectionTrait,
    name: &str,
) -> Result<Option<(String, serde_json::Value)>, DbErr> {
    let row = sql!(
        "UPDATE rwfw_schedules SET manual_at = manual_at WHERE name = {name} RETURNING job, args"
    )
    .optional(tx)
    .await?;
    row.map(|row| {
        let args = get_json(&row, "args")?.unwrap_or(serde_json::Value::Null);
        Ok((row.try_get("", "job")?, args))
    })
    .transpose()
}

pub(crate) async fn mark_run(
    tx: &impl ConnectionTrait,
    name: &str,
    id: Option<i64>,
    at: DateTime<Utc>,
) -> Result<(), DbErr> {
    let last_at = match id {
        Some(_) => Sql::time(at),
        None => sql!("last_at"),
    };
    let at = Sql::time(at);
    sql!(
        "UPDATE rwfw_schedules
            SET last_job_id = COALESCE({id}, last_job_id), last_at = {last_at}, manual_at = {at}
          WHERE name = {name}"
    )
    .execute(tx)
    .await?;
    Ok(())
}

pub(crate) async fn pause(
    db: &impl ConnectionTrait,
    name: &str,
    reason: Option<&str>,
    at: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let at = Sql::time(at);
    sql!(
        "UPDATE rwfw_schedules SET paused_at = COALESCE(paused_at, {at}), paused_reason = {reason}
          WHERE name = {name}"
    )
    .execute(db)
    .await
}

pub(crate) async fn resume(
    db: &impl ConnectionTrait,
    name: &str,
    now: DateTime<Utc>,
    next_at: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let now = Sql::time(now);
    let next_at = Sql::time(next_at);
    sql!(
        "UPDATE rwfw_schedules
            SET paused_at = NULL, paused_reason = NULL, through = max(through, {now}),
                next_at = {next_at}
          WHERE name = {name}"
    )
    .execute(db)
    .await
}

/// SQLite has no row locks: the busy timeout of the pool bounds the wait.
pub(crate) async fn command_timeout(_tx: &impl ConnectionTrait) -> Result<(), DbErr> {
    Ok(())
}

pub(crate) async fn forget(
    db: &impl ConnectionTrait,
    name: &str,
    cutoff: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let cutoff = Sql::time(cutoff);
    sql!("DELETE FROM rwfw_schedules WHERE name = {name} AND seen_at < {cutoff}")
        .execute(db)
        .await
}
