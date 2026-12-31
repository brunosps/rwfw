//! The scheduler's SQL on Postgres. Names go qualified by `public.`, as the queue's.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbErr};

use super::{
    Finish, Locked, ROW_COLUMNS, Register, Row, ViewRow, locked_from, row_from, view_from,
};
use crate::jobs::JobInfo;
use crate::jobs::driver::{INFO_COLUMNS, get_time_required, info_from};
use crate::sql::{Sql, sql};

/// The time of a statement: the test clock's when set, else the statement's own.
fn ts(now: Option<DateTime<Utc>>) -> Sql {
    sql!("COALESCE({now}::timestamptz, statement_timestamp())")
}

/// The database's time.
pub(crate) async fn now(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<DateTime<Utc>, DbErr> {
    let ts = ts(now);
    let row = sql!("SELECT {ts} AS now").one(db).await?;
    get_time_required(&row, "now")
}

/// The definition a row has, before the boot writes its own.
pub(crate) async fn definition_of(
    db: &impl ConnectionTrait,
    name: &str,
) -> Result<Option<String>, DbErr> {
    let row = sql!("SELECT definition FROM public.rwfw_schedules WHERE name = {name}")
        .optional(db)
        .await?;
    row.map(|row| row.try_get("", "definition")).transpose()
}

/// Register a schedule at `at`: a new row starts from `at`; a row there gets `seen_at`, the
/// args and the policies, and the definition with `defined_at` when it changed. The mark never
/// moves here.
/// Register a schedule: a new row from now, or the binary's job, args, policies and definition
/// on the row there. A row another transaction holds (a round, a command) is not waited for:
/// false, and the caller tries again later.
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
    let time = Sql::time(at);
    let next = Sql::time(next_at);
    let updated = sql!(
        "UPDATE public.rwfw_schedules s
            SET seen_at = {time}, job = {job}, args = {args}, on_missed = {on_missed},
                on_overlap = {on_overlap},
                defined_at = CASE WHEN s.definition = {definition} THEN s.defined_at ELSE {time} END,
                next_at = CASE WHEN s.definition = {definition} THEN s.next_at ELSE {next} END,
                definition = {definition}
          WHERE s.name = (SELECT name FROM public.rwfw_schedules WHERE name = {name}
                             FOR UPDATE SKIP LOCKED)"
    )
    .execute(db)
    .await?;
    if updated > 0 {
        return Ok(true);
    }
    // No row, or one held: an insert that does not wait for the held one.
    let inserted = sql!(
        "INSERT INTO public.rwfw_schedules (name, job, args, definition, defined_at, on_missed,
                                            on_overlap, through, next_at, seen_at, created_at)
         VALUES ({name}, {job}, {args}, {definition}, {time}, {on_missed}, {on_overlap}, {time},
                 {next}, {time}, {time})
         ON CONFLICT (name) DO NOTHING"
    )
    .execute(db)
    .await?;
    Ok(inserted > 0)
}

/// The rows of `names`, for a turn of the loop.
pub(crate) async fn view(
    db: &impl ConnectionTrait,
    names: &[String],
) -> Result<Vec<ViewRow>, DbErr> {
    let rows = sql!(
        "SELECT name, definition, defined_at, through, paused_at FROM public.rwfw_schedules
          WHERE name IN ({names:list})"
    )
    .all(db)
    .await?;
    rows.iter().map(view_from).collect()
}

/// Lock the row of a round, waiting at most 5s for a lock and 30s for a statement, unless it
/// is paused, another instance has it, or the mark already passed `due`. The round's time
/// comes with it.
pub(crate) async fn lock(
    tx: &impl ConnectionTrait,
    name: &str,
    due: DateTime<Utc>,
    now: Option<DateTime<Utc>>,
) -> Result<Option<Locked>, DbErr> {
    sql!(
        "SELECT set_config('lock_timeout', '5s', true), set_config('statement_timeout', '30s', true)"
    )
    .execute(tx)
    .await?;
    let ts = ts(now);
    let due = Sql::time(due);
    let row = sql!(
        "SELECT definition, defined_at, through, last_job_id, last_outcome, streak,
                {ts} AS round_now
           FROM public.rwfw_schedules
          WHERE name = {name} AND paused_at IS NULL AND through < {due}
            FOR UPDATE SKIP LOCKED"
    )
    .optional(tx)
    .await?;
    row.map(|row| {
        let now = get_time_required(&row, "round_now")?;
        locked_from(&row, now)
    })
    .transpose()
}

/// The state and runs of a job of `job`, if it is still there.
pub(crate) async fn job_state(
    tx: &impl ConnectionTrait,
    id: i64,
    job: &str,
) -> Result<Option<(String, bool)>, DbErr> {
    let row = sql!(
        "SELECT state, retry_wait AND steps IS NULL AS retry_wait FROM public.rwfw_jobs
          WHERE id = {id} AND name = {job}"
    )
    .optional(tx)
    .await?;
    row.map(|row| Ok((row.try_get("", "state")?, row.try_get("", "retry_wait")?)))
        .transpose()
}

/// The schedule of a job, if it is still there.
pub(crate) async fn job_schedule(
    tx: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<Option<String>>, DbErr> {
    let row = sql!("SELECT schedule FROM public.rwfw_jobs WHERE id = {id}")
        .optional(tx)
        .await?;
    row.map(|row| row.try_get("", "schedule")).transpose()
}

/// A job that failed and waits for its next attempt runs now, for the time `at`: its queue,
/// or `None` when it is no longer waiting for a retry.
pub(crate) async fn advance(
    tx: &impl ConnectionTrait,
    id: i64,
    at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Option<String>, DbErr> {
    let at = Sql::time(at);
    let now_a = Sql::time(now);
    let now_b = Sql::time(now);
    let row = sql!(
        "UPDATE public.rwfw_jobs
            SET state = 'available', run_at = {now_a}, scheduled_for = {at},
                expires_at = CASE WHEN expire_after_ms IS NULL THEN expires_at
                                  ELSE {now_b} + make_interval(secs => (expire_after_ms / 1000.0)::float8)
                             END
          WHERE id = {id} AND state = 'scheduled' AND retry_wait AND steps IS NULL
         RETURNING queue"
    )
    .optional(tx)
    .await?;
    row.map(|row| row.try_get("", "queue")).transpose()
}

/// The round's write, fenced by the mark it read: the rows it changed.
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
        (Sql::time(now), sql!("LEAST(defined_at, {now_b})"))
    } else {
        let now = Sql::time(now);
        (sql!("GREATEST(through, {now})"), sql!("defined_at"))
    };
    let handled = Sql::time(now);
    let next_at = Sql::time(next_at);
    let last_at = last_at.map(Sql::time).unwrap_or_else(|| sql!("NULL"));
    let new_at = new_at.map(Sql::time).unwrap_or_else(|| sql!("NULL"));
    let outcome = outcome.map(str::to_string);
    sql!(
        "UPDATE public.rwfw_schedules
            SET through = {through}, defined_at = {defined_at}, next_at = {next_at},
                last_at = COALESCE({last_at}::timestamptz, last_at),
                last_job_id = COALESCE({last_job_id}::bigint, last_job_id),
                last_outcome = COALESCE({outcome}, last_outcome),
                last_new_at = COALESCE({new_at}::timestamptz, last_new_at),
                handled_at = {handled}, missed = missed + {missed}, skipped = skipped + {skipped},
                streak = {streak}::integer, failed_at = NULL, last_error = NULL
          WHERE name = {name} AND through = {read_through}"
    )
    .execute(tx)
    .await
}

/// A round that failed, written on its own: how many rows took it, none when another transaction
/// holds the row.
pub(crate) async fn fail(
    db: &impl ConnectionTrait,
    name: &str,
    error: &str,
    at: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let at = Sql::time(at);
    sql!(
        "UPDATE public.rwfw_schedules SET failed_at = {at}, last_error = {error}
          WHERE name = (SELECT name FROM public.rwfw_schedules WHERE name = {name}
                           FOR UPDATE SKIP LOCKED)"
    )
    .execute(db)
    .await
}

/// Delete the rows nobody declares here that no worker saw since `cutoff`.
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
    let rows = sql!(
        "DELETE FROM public.rwfw_schedules
          WHERE name IN (SELECT name FROM public.rwfw_schedules WHERE seen_at < {cutoff}{kept}
                            FOR UPDATE SKIP LOCKED)
         RETURNING name"
    )
    .all(db)
    .await?;
    rows.iter().map(|row| row.try_get("", "name")).collect()
}

/// The rows, with their last job's state; all of them, or `names`.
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
           FROM public.rwfw_schedules s
           LEFT JOIN public.rwfw_jobs j ON j.id = s.last_job_id AND j.name = s.job{filter}
          ORDER BY s.name"
    )
    .all(db)
    .await?;
    rows.iter().map(row_from).collect()
}

/// The last jobs a schedule enqueued, newest first.
pub(crate) async fn recent_jobs(
    db: &impl ConnectionTrait,
    name: &str,
    limit: i64,
) -> Result<Vec<JobInfo>, DbErr> {
    let rows = sql!(
        "SELECT {INFO_COLUMNS:raw} FROM public.rwfw_jobs WHERE schedule = {name}
          ORDER BY id DESC LIMIT {limit}"
    )
    .all(db)
    .await?;
    rows.iter().map(info_from).collect()
}

/// `schedule:run`: lock the row, waiting up to 5s, in the order a round takes: its job and
/// args.
pub(crate) async fn lock_for_run(
    tx: &impl ConnectionTrait,
    name: &str,
) -> Result<Option<(String, serde_json::Value)>, DbErr> {
    sql!("SELECT set_config('lock_timeout', '5s', true)")
        .execute(tx)
        .await?;
    let row = sql!("SELECT job, args FROM public.rwfw_schedules WHERE name = {name} FOR UPDATE")
        .optional(tx)
        .await?;
    row.map(|row| {
        let args: serde_json::Value = row.try_get("", "args")?;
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
    let at_a = Sql::time(at);
    let at_b = Sql::time(at);
    sql!(
        "UPDATE public.rwfw_schedules
            SET last_job_id = COALESCE({id}::bigint, last_job_id),
                last_at = CASE WHEN {id}::bigint IS NULL THEN last_at ELSE {at_a} END,
                manual_at = {at_b}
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
        "UPDATE public.rwfw_schedules SET paused_at = COALESCE(paused_at, {at}),
                paused_reason = {reason}
          WHERE name = {name}"
    )
    .execute(db)
    .await
}

/// Resume: the pause goes, the mark jumps to now (the paused times are not run), and `next_at`
/// is the definition's next time.
pub(crate) async fn resume(
    db: &impl ConnectionTrait,
    name: &str,
    now: DateTime<Utc>,
    next_at: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let now = Sql::time(now);
    let next_at = Sql::time(next_at);
    sql!(
        "UPDATE public.rwfw_schedules
            SET paused_at = NULL, paused_reason = NULL, through = GREATEST(through, {now}),
                next_at = {next_at}
          WHERE name = {name}"
    )
    .execute(db)
    .await
}

/// A command's transaction waits 5 s at most for a row a round or another command holds.
pub(crate) async fn command_timeout(tx: &impl ConnectionTrait) -> Result<(), DbErr> {
    sql!("SELECT set_config('lock_timeout', '5s', true)")
        .execute(tx)
        .await?;
    Ok(())
}

/// Forget a row no worker saw since `cutoff`.
pub(crate) async fn forget(
    db: &impl ConnectionTrait,
    name: &str,
    cutoff: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let cutoff = Sql::time(cutoff);
    sql!("DELETE FROM public.rwfw_schedules WHERE name = {name} AND seen_at < {cutoff}")
        .execute(db)
        .await
}
