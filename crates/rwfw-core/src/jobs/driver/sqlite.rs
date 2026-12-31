//! The queue's SQL on SQLite: the structure of Postgres's, in SQLite's dialect. No `FOR UPDATE`
//! (writes are serial), no `public.`, no table alias in `RETURNING`, `min`/`max` for
//! `LEAST`/`GREATEST`, `WHERE true` before the `ON CONFLICT` of an `INSERT … SELECT`, and the
//! times from Rust, as the text of `Sql::time`. No `xmax`: the debounce and the throttle that
//! merges run two statements in a transaction (or a savepoint).

use chrono::{DateTime, Duration, Utc};
use sea_orm::{ConnectionTrait, DbErr, TransactionTrait};

use super::{
    Back, BackDone, Claimed, ColdDead, Conflict, Counted, DeadRow, Dropped, Fence, Filter,
    HookTarget, Inserted, Lapsed, NewBatch, NewJob, Owned, QueueRow, Tally, Unsettled,
    claimed_from, get_bool, get_int, get_int_opt, get_json, get_time, get_time_required,
    hook_target, info_from, lapsed_from,
};
use crate::jobs::JobInfo;
use crate::sql::{Sql, sql};
use crate::trace::OWN;

/// The time of a statement: the test clock's, else the system's.
fn at(now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    now.unwrap_or_else(Utc::now)
}

fn secs(value: f64) -> Duration {
    Duration::milliseconds((value * 1000.0).round() as i64)
}

fn time_opt(at: Option<DateTime<Utc>>) -> Sql {
    match at {
        Some(at) => Sql::time(at),
        None => sql!("NULL"),
    }
}

fn json_text(value: &serde_json::Value) -> String {
    value.to_string()
}

/// Whether the row's `chain` holds a sensitive step's args (R28): the twin of `sensitive` for
/// every statement that clears `args`.
const CHAIN_SENSITIVE: &str = "COALESCE(json_extract(chain, '$.sensitive'), 0) = 1";

/// `batch_counted = 1` in the statement that ends a job that owes a count.
fn counted(count: bool) -> Sql {
    if count {
        sql!(", batch_counted = 1")
    } else {
        Sql::new()
    }
}

fn fence(fence: &Fence<'_>) -> Sql {
    let id = fence.id;
    let runs = fence.runs;
    match fence.worker {
        Some(worker) => {
            let worker = worker.to_string();
            sql!("id = {id} AND runs = {runs} AND state = 'running' AND worker_id = {worker}")
        }
        None => sql!("id = {id} AND runs = {runs} AND state = 'running'"),
    }
}

/// A dead job of the key inside the `after_dead` window, as of `now`.
fn dead_in_window(job: &NewJob, now: DateTime<Utc>) -> Option<Sql> {
    let window = job.after_dead_secs?;
    let cutoff = Sql::time(now - secs(window));
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    Some(sql!(
        "EXISTS (SELECT 1 FROM rwfw_jobs d
                  WHERE d.state = 'dead' AND d.name = {name} AND d.tenant_id = {tenant}
                    AND d.unique_key = {key} AND d.finished_at > {cutoff})"
    ))
}

/// The row values of `job`, run at `run_at`, made at `now`.
fn insert_sql(
    job: &NewJob,
    state: &'static str,
    run_at: DateTime<Utc>,
    now: DateTime<Utc>,
    run_by: Option<DateTime<Utc>>,
    condition: Sql,
) -> Sql {
    let expires_at = job
        .expire_after_ms
        .map(|ms| run_at + Duration::milliseconds(ms));
    let expires_at = time_opt(expires_at);
    let run_by = time_opt(run_by);
    let run_at = Sql::time(run_at);
    let created_at = Sql::time(now);
    let NewJob {
        name,
        queue,
        priority,
        tenant,
        user,
        key,
        expire_after_ms,
        max_attempts,
        timeout_ms,
        sensitive,
        ..
    } = job.clone();
    let args = json_text(&job.args);
    let values = job.values.as_ref().map(json_text);
    let mode = job.mode.map(str::to_string);
    let priority = i32::from(priority);
    let schedule = job.schedule.clone();
    let scheduled_for = time_opt(job.scheduled_for);
    let chain = job.chain.as_ref().map(json_text);
    let batch_id = job.batch_id.clone();
    let trace = job.trace.clone();
    sql!(
        "INSERT INTO rwfw_jobs (name, queue, state, priority, args, tenant_id, user_id,
                               scope_values, unique_key, unique_mode, run_at, run_by, expires_at,
                               expire_after_ms, max_attempts, timeout_ms, sensitive, created_at,
                               schedule, scheduled_for, chain, batch_id, trace)
         SELECT {name}, {queue}, {state}, {priority}, {args}, {tenant}, {user}, {values}, {key},
                {mode}, {run_at}, {run_by}, {expires_at}, {expire_after_ms}, {max_attempts},
                {timeout_ms}, {sensitive}, {created_at}, {schedule}, {scheduled_for}, {chain},
                {batch_id}, {trace}
          WHERE true{condition}
         ON CONFLICT DO NOTHING
         RETURNING id, state"
    )
}

pub(crate) async fn insert(
    conn: &impl ConnectionTrait,
    job: &NewJob,
    now: Option<DateTime<Utc>>,
) -> Result<Inserted, DbErr> {
    let now = at(now);
    let run_at = job.run_at.unwrap_or(now + secs(job.delay_secs));
    let state = if run_at <= now {
        "available"
    } else {
        "scheduled"
    };
    let condition = match dead_in_window(job, now) {
        Some(exists) => sql!(" AND NOT {exists}"),
        None => Sql::new(),
    };
    let row = insert_sql(job, state, run_at, now, None, condition)
        .optional(conn)
        .await?;
    match row {
        Some(row) => {
            let state: String = row.try_get("", "state")?;
            Ok(Inserted::New(get_int(&row, "id")?, state == "available"))
        }
        None => Ok(Inserted::Nothing),
    }
}

/// Several plain jobs (no rule, no key) in one statement; their ids in the order given.
pub(crate) async fn insert_many(
    conn: &impl ConnectionTrait,
    jobs: &[NewJob],
    now: Option<DateTime<Utc>>,
) -> Result<Vec<(i64, bool)>, DbErr> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let now = at(now);
    let mut available = Vec::with_capacity(jobs.len());
    let mut rows = Vec::with_capacity(jobs.len());
    for job in jobs {
        let run_at = job.run_at.unwrap_or(now + secs(job.delay_secs));
        let ready = run_at <= now;
        available.push(ready);
        let state = if ready { "available" } else { "scheduled" };
        let expires_at = time_opt(
            job.expire_after_ms
                .map(|ms| run_at + Duration::milliseconds(ms)),
        );
        let run_at = Sql::time(run_at);
        let created_at = Sql::time(now);
        let args = json_text(&job.args);
        let values = job.values.as_ref().map(json_text);
        let chain = job.chain.as_ref().map(json_text);
        let priority = i32::from(job.priority);
        let NewJob {
            name,
            queue,
            tenant,
            user,
            expire_after_ms,
            max_attempts,
            timeout_ms,
            sensitive,
            batch_id,
            trace,
            ..
        } = job.clone();
        rows.push(sql!(
            "({name}, {queue}, {state}, {priority}, {args}, {tenant}, {user}, {values}, {run_at},
              {expires_at}, {expire_after_ms}, {max_attempts}, {timeout_ms}, {sensitive},
              {created_at}, {chain}, {batch_id}, {trace})"
        ));
    }
    let values = Sql::join(rows, ", ");
    let rows = sql!(
        "INSERT INTO rwfw_jobs (name, queue, state, priority, args, tenant_id, user_id,
                               scope_values, run_at, expires_at, expire_after_ms, max_attempts,
                               timeout_ms, sensitive, created_at, chain, batch_id, trace)
         VALUES {values}
         RETURNING id"
    )
    .all(conn)
    .await?;
    let mut ids = rows
        .iter()
        .map(|row| get_int(row, "id"))
        .collect::<Result<Vec<_>, DbErr>>()?;
    // The rows go in as they are listed and the id only grows; `RETURNING` promises no order.
    ids.sort_unstable();
    Ok(ids.into_iter().zip(available).collect())
}

pub(crate) async fn conflict(
    conn: &impl ConnectionTrait,
    job: &NewJob,
    now: Option<DateTime<Utc>>,
) -> Result<Conflict, DbErr> {
    let now = at(now);
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    let active = job.mode == Some("active");
    let holder = sql!(
        "SELECT id FROM rwfw_jobs
          WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}
            AND ((unique_mode IS NOT NULL AND state IN ('scheduled', 'available'))
                 OR ({active} AND unique_mode = 'active' AND state = 'running'))
          ORDER BY id LIMIT 1"
    )
    .optional(conn)
    .await?;
    if let Some(row) = holder {
        return Ok(Conflict::Holder(get_int(&row, "id")?));
    }
    if let Some(window) = job.after_dead_secs {
        let cutoff = Sql::time(now - secs(window));
        let dead = sql!(
            "SELECT id, finished_at FROM rwfw_jobs
              WHERE state = 'dead' AND name = {name} AND tenant_id = {tenant}
                AND unique_key = {key} AND finished_at > {cutoff}
              ORDER BY finished_at DESC LIMIT 1"
        )
        .optional(conn)
        .await?;
        if let Some(row) = dead {
            let finished = get_time_required(&row, "finished_at")?;
            return Ok(Conflict::Dead(
                get_int(&row, "id")?,
                finished + secs(window),
            ));
        }
    }
    Ok(Conflict::Gone)
}

/// SQLite has no session tenant.
pub(crate) async fn session_tenant(_conn: &impl ConnectionTrait) -> Result<Option<String>, DbErr> {
    Ok(None)
}

/// The pending job of the key: `(id, state, runs, run_at, run_by)`.
async fn pending(
    conn: &impl ConnectionTrait,
    job: &NewJob,
) -> Result<Option<(i64, String, i32, DateTime<Utc>, Option<DateTime<Utc>>)>, DbErr> {
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    let row = sql!(
        "SELECT id, state, runs, run_at, run_by FROM rwfw_jobs
          WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}
            AND unique_mode IS NOT NULL AND state IN ('scheduled', 'available')"
    )
    .optional(conn)
    .await?;
    row.map(|row| {
        Ok((
            get_int(&row, "id")?,
            row.try_get("", "state")?,
            get_int(&row, "runs")? as i32,
            get_time_required(&row, "run_at")?,
            get_time(&row, "run_by")?,
        ))
    })
    .transpose()
}

pub(crate) async fn debounce<C: ConnectionTrait + TransactionTrait>(
    conn: &C,
    job: &NewJob,
    wait_secs: f64,
    max_wait_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Option<(i64, bool)>, DbErr> {
    let now = at(now);
    let tx = conn.begin().await?;
    let run_at = now + secs(wait_secs);
    let run_by = now + secs(max_wait_secs);
    let condition = match dead_in_window(job, now) {
        Some(exists) => sql!(" AND NOT {exists}"),
        None => Sql::new(),
    };
    let mut pending_job = job.clone();
    pending_job.mode = Some("pending");
    let inserted = insert_sql(
        &pending_job,
        "scheduled",
        run_at,
        now,
        Some(run_by),
        condition,
    )
    .optional(&tx)
    .await?;
    let result = match inserted {
        Some(row) => Some((get_int(&row, "id")?, true)),
        None => match pending(&tx, job).await? {
            Some((id, state, runs, old_run_at, old_run_by)) => {
                let new_run_at = if state == "scheduled" && runs == 0 {
                    match old_run_by {
                        Some(by) => run_at.min(by),
                        None => run_at,
                    }
                } else {
                    old_run_at
                };
                let expires_at = time_opt(
                    job.expire_after_ms
                        .map(|ms| new_run_at + Duration::milliseconds(ms)),
                );
                let new_run_at = Sql::time(new_run_at);
                let args = json_text(&job.args);
                let ms = job.expire_after_ms;
                let trace = job.trace.clone();
                let schedule = job.schedule.clone();
                let scheduled_for = time_opt(job.scheduled_for);
                sql!(
                    "UPDATE rwfw_jobs SET args = {args}, run_at = {new_run_at},
                            expire_after_ms = {ms}, expires_at = {expires_at},
                            schedule = {schedule}, scheduled_for = {scheduled_for},
                            trace = {trace}
                      WHERE id = {id}"
                )
                .execute(&tx)
                .await?;
                Some((id, false))
            }
            None => None,
        },
    };
    tx.commit().await?;
    Ok(result)
}

pub(crate) async fn throttle_merge<C: ConnectionTrait + TransactionTrait>(
    conn: &C,
    job: &NewJob,
    period_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<(i64, bool, bool), DbErr> {
    let now = at(now);
    let tx = conn.begin().await?;
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    let epoch = Sql::time(DateTime::<Utc>::UNIX_EPOCH);
    sql!(
        "INSERT INTO rwfw_job_throttles (name, tenant_id, unique_key, next_at)
         VALUES ({name}, {tenant}, {key}, {epoch})
         ON CONFLICT (name, tenant_id, unique_key) DO NOTHING"
    )
    .execute(&tx)
    .await?;
    let window = sql!(
        "SELECT next_at FROM rwfw_job_throttles
          WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}"
    )
    .one(&tx)
    .await?;
    let next_at = get_time_required(&window, "next_at")?;
    let run_at = now.max(next_at);
    let state = if run_at <= now {
        "available"
    } else {
        "scheduled"
    };
    let mut pending_job = job.clone();
    pending_job.mode = Some("pending");
    let inserted = insert_sql(&pending_job, state, run_at, now, None, Sql::new())
        .optional(&tx)
        .await?;
    let result = match inserted {
        Some(row) => {
            let id = get_int(&row, "id")?;
            let next = Sql::time(run_at + secs(period_secs));
            sql!(
                "UPDATE rwfw_job_throttles SET next_at = {next}
                  WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}"
            )
            .execute(&tx)
            .await?;
            (id, true, state == "available")
        }
        None => {
            let args = json_text(&job.args);
            let schedule = job.schedule.clone();
            let trace = job.trace.clone();
            let scheduled_for = time_opt(job.scheduled_for);
            let row = sql!(
                "UPDATE rwfw_jobs SET args = {args}, schedule = {schedule},
                                      scheduled_for = {scheduled_for}, trace = {trace}
                  WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}
                    AND unique_mode IS NOT NULL AND state IN ('scheduled', 'available')
                 RETURNING id"
            )
            .one(&tx)
            .await?;
            (get_int(&row, "id")?, false, false)
        }
    };
    tx.commit().await?;
    Ok(result)
}

pub(crate) async fn throttle_drop(
    conn: &impl ConnectionTrait,
    job: &NewJob,
    period_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Dropped, DbErr> {
    let now_at = at(now);
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    let window = sql!(
        "SELECT next_at FROM rwfw_job_throttles
          WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}"
    )
    .optional(conn)
    .await?;
    if let Some(row) = &window {
        let next_at = get_time_required(row, "next_at")?;
        if next_at > now_at {
            return Ok(Dropped::Throttled(next_at));
        }
    }
    let next = Sql::time(now_at + secs(period_secs));
    let current = Sql::time(now_at);
    let taken = sql!(
        "INSERT INTO rwfw_job_throttles (name, tenant_id, unique_key, next_at)
         VALUES ({name}, {tenant}, {key}, {next})
         ON CONFLICT (name, tenant_id, unique_key) DO UPDATE SET next_at = excluded.next_at
          WHERE rwfw_job_throttles.next_at <= {current}
         RETURNING next_at"
    )
    .optional(conn)
    .await?;
    if taken.is_none() {
        let row = sql!(
            "SELECT next_at FROM rwfw_job_throttles
              WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}"
        )
        .one(conn)
        .await?;
        return Ok(Dropped::Throttled(get_time_required(&row, "next_at")?));
    }
    let mut free = job.clone();
    free.guard_free = true;
    free.mode = Some("pending");
    match insert(conn, &free, now).await? {
        Inserted::New(id, available) => Ok(Dropped::New(id, available)),
        Inserted::Nothing => match conflict(conn, &free, now).await? {
            Conflict::Holder(id) => Ok(Dropped::Duplicate(id)),
            Conflict::Dead(id, until) => Ok(Dropped::Dead(id, until)),
            other => Err(DbErr::Custom(format!(
                "the throttled job did not go in: {other:?}"
            ))),
        },
    }
}

pub(crate) async fn stage(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<String>, DbErr> {
    let now = Sql::time(at(now));
    let rows = sql!(
        "UPDATE rwfw_jobs SET state = 'available'
          WHERE id IN (SELECT id FROM rwfw_jobs WHERE state = 'scheduled' AND run_at <= {now}
                        ORDER BY run_at LIMIT 1000)
         RETURNING queue"
    )
    .all(db)
    .await?;
    rows.iter().map(|row| row.try_get("", "queue")).collect()
}

pub(crate) async fn next_due(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<Option<f64>, DbErr> {
    let row = sql!("SELECT min(run_at) AS next FROM rwfw_jobs WHERE state = 'scheduled'")
        .one(db)
        .await?;
    let next: Option<String> = row.try_get("", "next")?;
    let Some(next) = next else {
        return Ok(None);
    };
    let next = super::parse_time(&next).map_err(|error| DbErr::Custom(error.to_string()))?;
    Ok(Some((next - at(now)).num_milliseconds() as f64 / 1000.0))
}

const RETURNING_CLAIM: &str = "RETURNING id, name, queue, args, tenant_id, user_id, scope_values, \
     attempt, runs, max_attempts, timeout_ms, expires_at, created_at, snoozes, releases, \
     decode_failures, run_at, attempted_at, schedule, scheduled_for, chain, trace, steps, \
     CASE WHEN batch_counted THEN NULL ELSE batch_id END AS batch_id";

pub(crate) async fn claim(
    db: &impl ConnectionTrait,
    queue: &str,
    names: &[String],
    limit: u32,
    worker: &str,
    lease_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<Claimed>, DbErr> {
    let now = at(now);
    let queue = queue.to_string();
    let worker = worker.to_string();
    let limit = i64::from(limit);
    let attempted = Sql::time(now);
    let lease_until = Sql::time(now + secs(lease_secs));
    let rows = sql!(
        "UPDATE rwfw_jobs
            SET state = 'running', attempt = attempt + 1, runs = runs + 1, worker_id = {worker},
                attempted_at = {attempted}, lease_until = {lease_until}
          WHERE id IN (SELECT id FROM rwfw_jobs
                        WHERE state = 'available' AND queue = {queue} AND name IN ({names:list})
                          AND NOT EXISTS (SELECT 1 FROM rwfw_job_queues q
                                           WHERE q.name = {queue} AND q.paused_at IS NOT NULL)
                        ORDER BY priority DESC, run_at, id LIMIT {limit})
         {RETURNING_CLAIM:raw}"
    )
    .all(db)
    .await?;
    let mut claimed = rows
        .iter()
        .map(claimed_from)
        .collect::<Result<Vec<_>, _>>()?;
    claimed.sort_by_key(|job| job.id);
    Ok(claimed)
}

#[cfg(feature = "testing")]
pub(crate) async fn claim_one(
    db: &impl ConnectionTrait,
    id: i64,
    worker: &str,
    lease_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Option<Claimed>, DbErr> {
    let now = at(now);
    let worker = worker.to_string();
    let attempted = Sql::time(now);
    let lease_until = Sql::time(now + secs(lease_secs));
    let row = sql!(
        "UPDATE rwfw_jobs
            SET state = 'running', attempt = attempt + 1, runs = runs + 1, worker_id = {worker},
                attempted_at = {attempted}, lease_until = {lease_until}
          WHERE id = {id} AND state IN ('scheduled', 'available')
         {RETURNING_CLAIM:raw}"
    )
    .optional(db)
    .await?;
    row.as_ref().map(claimed_from).transpose()
}

pub(crate) async fn heartbeat(
    db: &impl ConnectionTrait,
    worker: &str,
    ids: &[i64],
    lease_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<(i64, bool)>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let worker = worker.to_string();
    let lease_until = Sql::time(at(now) + secs(lease_secs));
    let rows = sql!(
        "UPDATE rwfw_jobs SET lease_until = {lease_until}
          WHERE state = 'running' AND worker_id = {worker} AND id IN ({ids:list})
         RETURNING id, cancel_requested_at IS NOT NULL AS cancel"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| Ok((get_int(row, "id")?, get_bool(row, "cancel")?)))
        .collect()
}

pub(crate) async fn owners(
    db: &impl ConnectionTrait,
    ids: &[i64],
) -> Result<Vec<(i64, i32, String, Option<String>)>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sql!("SELECT id, runs, state, worker_id FROM rwfw_jobs WHERE id IN ({ids:list})")
        .all(db)
        .await?;
    rows.iter()
        .map(|row| {
            Ok((
                get_int(row, "id")?,
                get_int(row, "runs")? as i32,
                row.try_get("", "state")?,
                row.try_get("", "worker_id")?,
            ))
        })
        .collect()
}

pub(crate) async fn ensure_queues(
    db: &impl ConnectionTrait,
    queues: &[String],
) -> Result<(), DbErr> {
    for queue in queues {
        let queue = queue.clone();
        sql!("INSERT INTO rwfw_job_queues (name) VALUES ({queue}) ON CONFLICT (name) DO NOTHING")
            .execute(db)
            .await?;
    }
    Ok(())
}

pub(crate) async fn worked(
    db: &impl ConnectionTrait,
    queues: &[String],
    by: &str,
    now: Option<DateTime<Utc>>,
) -> Result<(), DbErr> {
    if queues.is_empty() {
        return Ok(());
    }
    let by = by.to_string();
    let now = Sql::time(at(now));
    sql!("UPDATE rwfw_job_queues SET worked_at = {now}, worked_by = {by} WHERE name IN ({queues:list})")
        .execute(db)
        .await?;
    Ok(())
}

pub(crate) async fn served_by_others(
    db: &impl ConnectionTrait,
    queues: &[String],
    by: &str,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<(String, String)>, DbErr> {
    if queues.is_empty() {
        return Ok(Vec::new());
    }
    let by = by.to_string();
    let since = Sql::time(at(now) - Duration::minutes(2));
    let rows = sql!(
        "SELECT name, worked_by FROM rwfw_job_queues
          WHERE name IN ({queues:list}) AND worked_by IS NOT NULL AND worked_by <> {by}
            AND worked_at > {since}
          ORDER BY name"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| Ok((row.try_get("", "name")?, row.try_get("", "worked_by")?)))
        .collect()
}

pub(crate) async fn complete(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    delete: bool,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<Option<bool>, DbErr> {
    let fence = self::fence(fence);
    let now = Sql::time(at(now));
    let counted = counted(count);
    let row = if delete {
        sql!(
            "DELETE FROM rwfw_jobs WHERE {fence}
             RETURNING cancel_requested_at IS NOT NULL AS cancel"
        )
        .optional(conn)
        .await?
    } else {
        sql!(
            "UPDATE rwfw_jobs
                SET state = 'completed', finished_at = {now}, worker_id = NULL, lease_until = NULL,
                    args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END, chain = NULL{counted}
              WHERE {fence}
             RETURNING cancel_requested_at IS NOT NULL AS cancel"
        )
        .optional(conn)
        .await?
    };
    row.map(|row| get_bool(&row, "cancel")).transpose()
}

pub(crate) async fn back(
    conn: &impl ConnectionTrait,
    fence_of: &Fence<'_>,
    back: &Back,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<BackDone, DbErr> {
    let now = at(now);
    let fence = self::fence(fence_of);
    let target = if back.available {
        "available"
    } else {
        "scheduled"
    };
    // The lease's end, for the forms that count from it.
    let lease_until = if back.after_lease_secs.is_some() || back.floor_after_lease_secs.is_some() {
        let id = fence_of.id;
        let row = sql!("SELECT lease_until FROM rwfw_jobs WHERE id = {id}")
            .optional(conn)
            .await?;
        match row {
            Some(row) => get_time(&row, "lease_until")?,
            None => None,
        }
    } else {
        None
    };
    let from_now = now + secs(back.delay_secs);
    let run_at = match (
        back.after_lease_secs,
        back.floor_after_lease_secs,
        lease_until,
    ) {
        (Some(after), _, Some(lease)) => lease + secs(after),
        (None, Some(floor), Some(lease)) => from_now.max(lease + secs(floor)),
        _ => from_now,
    };
    let run_at = Sql::time(run_at);
    let finished = Sql::time(now);
    let error = back.error.clone();
    let give_back = i32::from(back.give_back);
    // A sleep is not a failure: nothing of the attempts before it shows in the row.
    let (error, attempt) = if back.sleep {
        (sql!("NULL"), sql!("0"))
    } else {
        (
            sql!("COALESCE({error}, last_error)"),
            sql!("attempt - {give_back}"),
        )
    };
    let snooze = i32::from(back.snooze);
    let release = i32::from(back.release);
    let decode = i32::from(back.decode_failure);
    let lost = i32::from(back.lost);
    let retry = i32::from(back.is_retry());
    let waits = if back.wait {
        sql!(", waits = waits + 1")
    } else {
        Sql::new()
    };
    // Only the `cancelled` end of this statement is an end for the batch.
    let counted = if count {
        sql!(
            ", batch_counted = CASE WHEN cancel_requested_at IS NOT NULL THEN 1
                                    ELSE batch_counted END"
        )
    } else {
        Sql::new()
    };
    let row = sql!(
        "UPDATE rwfw_jobs SET
            state = CASE WHEN cancel_requested_at IS NOT NULL THEN 'cancelled' ELSE {target} END,
            run_at = CASE WHEN cancel_requested_at IS NOT NULL THEN run_at ELSE {run_at} END,
            finished_at = CASE WHEN cancel_requested_at IS NOT NULL THEN {finished} ELSE NULL END,
            last_error = CASE WHEN cancel_requested_at IS NOT NULL THEN 'cancel requested'
                              ELSE {error} END,
            args = CASE WHEN cancel_requested_at IS NOT NULL AND sensitive THEN NULL ELSE args END,
                steps = CASE WHEN cancel_requested_at IS NOT NULL AND sensitive THEN NULL ELSE steps END,
            chain = CASE WHEN cancel_requested_at IS NOT NULL AND {CHAIN_SENSITIVE:raw}
                         THEN NULL ELSE chain END,
            attempt = {attempt}, snoozes = snoozes + {snooze},
            releases = releases + {release}, decode_failures = decode_failures + {decode},
            losses = losses + {lost}, worker_id = NULL, lease_until = NULL,
            retry_wait = {retry}{waits}{counted}
          WHERE {fence}
         RETURNING state"
    )
    .optional(conn)
    .await?;
    match row {
        Some(row) => Ok(BackDone::State(row.try_get("", "state")?)),
        None => Ok(BackDone::Fenced),
    }
}

/// What a running job's steps recorded so far, in the transaction of the last one, or `None` when
/// another attempt owns the row. The attempt that runs becomes the first of what is left, the
/// counts of failures start again, and the job no longer expires.
pub(crate) async fn keep_steps(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    steps: &serde_json::Value,
) -> Result<Option<Owned>, DbErr> {
    let fence = self::fence(fence);
    let steps = json_text(steps);
    let row = sql!(
        "{OWN:raw} UPDATE rwfw_jobs
            SET steps = {steps}, attempt = 1, losses = 0, snoozes = 0, releases = 0, waits = 0,
                decode_failures = 0, expires_at = NULL, expire_after_ms = NULL
          WHERE {fence}
         RETURNING cancel_requested_at IS NOT NULL AS cancel, 0 AS nested"
    )
    .optional(conn)
    .await?;
    row.map(|row| Owned::read(&row)).transpose()
}

/// Whether this attempt still owns the row, which stays locked to the end of the transaction:
/// `None` when it does not.
pub(crate) async fn owned(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
) -> Result<Option<Owned>, DbErr> {
    let fence = self::fence(fence);
    let row = sql!(
        "{OWN:raw} UPDATE rwfw_jobs SET worker_id = worker_id WHERE {fence}
         RETURNING cancel_requested_at IS NOT NULL AS cancel, 0 AS nested"
    )
    .optional(conn)
    .await?;
    row.map(|row| Owned::read(&row)).transpose()
}

/// How many times a job waited for a budget or a rate limit: read only on that path, so a
/// schema without the column fails there and nowhere else.
pub(crate) async fn waits(conn: &impl ConnectionTrait, id: i64) -> Result<i64, DbErr> {
    let row = sql!("SELECT waits FROM rwfw_jobs WHERE id = {id}")
        .one(conn)
        .await?;
    row.try_get::<i32>("", "waits")
        .map(i64::from)
        .or_else(|_| row.try_get::<i64>("", "waits"))
}

pub(crate) async fn supersede(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<Option<i64>, DbErr> {
    let id = fence.id;
    let newer = sql!(
        "SELECT p.id AS id FROM rwfw_jobs p, rwfw_jobs j
          WHERE j.id = {id} AND p.name = j.name AND p.tenant_id = j.tenant_id
            AND p.unique_key = j.unique_key AND p.id <> j.id AND p.unique_mode IS NOT NULL
            AND p.state IN ('scheduled', 'available')
          ORDER BY p.id DESC LIMIT 1"
    )
    .optional(conn)
    .await?;
    let newer = match newer {
        Some(row) => get_int(&row, "id")?,
        None => 0,
    };
    let message = format!("superseded by job {newer}");
    let fence = self::fence(fence);
    let now = Sql::time(at(now));
    let counted = counted(count);
    let changed = sql!(
        "UPDATE rwfw_jobs
            SET state = 'cancelled', finished_at = {now}, worker_id = NULL, lease_until = NULL,
                last_error = {message}, args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END{counted}
          WHERE {fence}"
    )
    .execute(conn)
    .await?;
    Ok((changed > 0).then_some(newer))
}

fn dead_row(row: &sea_orm::QueryResult) -> Result<(String, DeadRow), DbErr> {
    Ok((
        row.try_get("", "state")?,
        DeadRow {
            queue: row.try_get("", "queue")?,
            tenant: row.try_get("", "tenant_id")?,
            user: row.try_get("", "user_id")?,
            values: get_json(row, "scope_values")?,
            runs: get_int(row, "runs")? as i32,
        },
    ))
}

pub(crate) async fn dead(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    reason: &str,
    error: &str,
    hook: bool,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<Option<(String, DeadRow)>, DbErr> {
    let fence = self::fence(fence);
    let now = Sql::time(at(now));
    let reason = reason.to_string();
    let error = error.to_string();
    let counted = counted(count);
    let row = sql!(
        "UPDATE rwfw_jobs SET
            state = CASE WHEN cancel_requested_at IS NOT NULL THEN 'cancelled' ELSE 'dead' END,
            dead_reason = CASE WHEN cancel_requested_at IS NOT NULL THEN NULL ELSE {reason} END,
            last_error = CASE WHEN cancel_requested_at IS NOT NULL THEN 'cancel requested'
                              ELSE {error} END,
            finished_at = {now}, worker_id = NULL, lease_until = NULL,
            args = CASE WHEN sensitive AND (cancel_requested_at IS NOT NULL OR NOT {hook})
                        THEN NULL ELSE args END,
                steps = CASE WHEN sensitive AND (cancel_requested_at IS NOT NULL OR NOT {hook}) THEN NULL ELSE steps END,
            chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END{counted}
          WHERE {fence}
         RETURNING state, queue, tenant_id, user_id, scope_values, runs"
    )
    .optional(conn)
    .await?;
    row.map(|row| dead_row(&row)).transpose()
}

pub(crate) async fn cancel_running(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    reason: &str,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let fence = self::fence(fence);
    let now = Sql::time(at(now));
    let reason = reason.to_string();
    let counted = counted(count);
    let changed = sql!(
        "UPDATE rwfw_jobs
            SET state = 'cancelled', finished_at = {now}, worker_id = NULL, lease_until = NULL,
                last_error = CASE WHEN cancel_requested_at IS NOT NULL THEN 'cancel requested'
                                  ELSE {reason} END,
                args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END{counted}
          WHERE {fence}"
    )
    .execute(conn)
    .await?;
    Ok(changed > 0)
}

pub(crate) async fn insert_hook(
    conn: &impl ConnectionTrait,
    dead_id: i64,
    row: &DeadRow,
    now: Option<DateTime<Utc>>,
) -> Result<i64, DbErr> {
    let now = Sql::time(at(now));
    let args = serde_json::json!({ "dead_id": dead_id, "runs": row.runs }).to_string();
    let name = crate::jobs::DEAD_HOOK.to_string();
    let queue = row.queue.clone();
    let tenant = row.tenant.clone();
    let user = row.user.clone();
    let values = row.values.as_ref().map(json_text);
    let created = now.clone();
    let inserted = sql!(
        "INSERT INTO rwfw_jobs (name, queue, state, args, tenant_id, user_id, scope_values, run_at,
                               created_at, trace)
         VALUES ({name}, {queue}, 'available', {args}, {tenant}, {user}, {values}, {now},
                 {created}, (SELECT trace FROM rwfw_jobs WHERE id = {dead_id}))
         RETURNING id"
    )
    .one(conn)
    .await?;
    get_int(&inserted, "id")
}

pub(crate) async fn lapsed(
    tx: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
    limit: u32,
) -> Result<Vec<Lapsed>, DbErr> {
    let now = Sql::time(at(now));
    let limit = i64::from(limit);
    let rows = sql!(
        "SELECT id, name, attempt, runs, losses, max_attempts, worker_id, lease_until,
                cancel_requested_at IS NOT NULL AS cancel, chain,
                CASE WHEN batch_counted THEN NULL ELSE batch_id END AS batch_id
           FROM rwfw_jobs
          WHERE state = 'running' AND lease_until < {now}
          ORDER BY id LIMIT {limit}"
    )
    .all(tx)
    .await?;
    rows.iter().map(lapsed_from).collect()
}

pub(crate) async fn expiring(
    tx: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
    limit: u32,
) -> Result<Vec<(i64, String)>, DbErr> {
    let now = Sql::time(at(now));
    let limit = i64::from(limit);
    let rows = sql!(
        "SELECT id, name FROM rwfw_jobs
          WHERE state IN ('scheduled', 'available') AND expires_at IS NOT NULL
            AND expires_at < {now}
          ORDER BY expires_at LIMIT {limit}"
    )
    .all(tx)
    .await?;
    rows.iter()
        .map(|row| Ok((get_int(row, "id")?, row.try_get("", "name")?)))
        .collect()
}

pub(crate) async fn dead_waiting(
    tx: &impl ConnectionTrait,
    id: i64,
    reason: &str,
    error: &str,
    hook: bool,
    now: Option<DateTime<Utc>>,
) -> Result<Option<ColdDead>, DbErr> {
    let now = Sql::time(at(now));
    let reason = reason.to_string();
    let error = error.to_string();
    // The old values: `RETURNING` sees the new ones, where the job is counted. Writes are
    // serial on SQLite, but the caller's transaction is what keeps the row as read.
    let old = sql!(
        "SELECT chain, CASE WHEN batch_counted THEN NULL ELSE batch_id END AS batch_id
           FROM rwfw_jobs WHERE id = {id} AND state IN ('scheduled', 'available')"
    )
    .optional(tx)
    .await?;
    let Some(old) = old else {
        return Ok(None);
    };
    let chain = get_json(&old, "chain")?;
    let batch: Option<String> = old.try_get("", "batch_id")?;
    let counted = counted(batch.is_some());
    let row = sql!(
        "UPDATE rwfw_jobs
            SET state = 'dead', dead_reason = {reason}, last_error = {error}, finished_at = {now},
                args = CASE WHEN sensitive AND NOT {hook} THEN NULL ELSE args END,
                steps = CASE WHEN sensitive AND NOT {hook} THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END
                {counted}
          WHERE id = {id} AND state IN ('scheduled', 'available')
         RETURNING state, queue, tenant_id, user_id, scope_values, runs"
    )
    .optional(tx)
    .await?;
    row.map(|row| dead_row(&row).map(|(_, row)| ColdDead { row, chain, batch }))
        .transpose()
}

pub(crate) async fn prune(
    db: &impl ConnectionTrait,
    state: &str,
    older_than_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let state = state.to_string();
    let cutoff = Sql::time(at(now) - secs(older_than_secs));
    sql!(
        "DELETE FROM rwfw_jobs
          WHERE id IN (SELECT j.id FROM rwfw_jobs j
                        WHERE j.state = {state} AND j.finished_at < {cutoff}
                          AND NOT (j.state = 'dead' AND EXISTS (
                                SELECT 1 FROM rwfw_jobs h
                                 WHERE h.name = 'rwfw.dead_hook'
                                   AND h.state IN ('scheduled', 'available', 'running')
                                   AND json_extract(h.args, '$.dead_id') = j.id))
                          AND NOT (j.batch_id IS NOT NULL AND j.batch_counted = 0)
                        ORDER BY j.finished_at LIMIT 1000)"
    )
    .execute(db)
    .await
}

pub(crate) async fn prune_throttles(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let cutoff = Sql::time(at(now) - Duration::days(1));
    sql!("DELETE FROM rwfw_job_throttles WHERE next_at < {cutoff}")
        .execute(db)
        .await
}

pub(crate) async fn front(
    db: &impl ConnectionTrait,
    queue: &str,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<(String, i64, f64)>, DbErr> {
    let now = at(now);
    let queue = queue.to_string();
    let rows = sql!(
        "SELECT name, count(*) AS n, min(run_at) AS oldest
           FROM (SELECT name, run_at FROM rwfw_jobs
                  WHERE state = 'available' AND queue = {queue}
                  ORDER BY priority DESC, run_at, id LIMIT 1000)
          GROUP BY name"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| {
            let oldest = get_time_required(row, "oldest")?;
            Ok((
                row.try_get("", "name")?,
                get_int(row, "n")?,
                (now - oldest).num_milliseconds() as f64 / 1000.0,
            ))
        })
        .collect()
}

/// The ids of the waiting jobs of `name`, in every queue: a type turned off by its `when`.
pub(crate) async fn waiting_of(db: &impl ConnectionTrait, name: &str) -> Result<Vec<i64>, DbErr> {
    let name = name.to_string();
    let rows = sql!(
        "SELECT id FROM rwfw_jobs
          WHERE state IN ('scheduled', 'available') AND name = {name}
          ORDER BY id LIMIT 1000"
    )
    .all(db)
    .await?;
    rows.iter().map(|row| get_int(row, "id")).collect()
}

pub(crate) async fn orphans(
    db: &impl ConnectionTrait,
    queue: &str,
    name: &str,
    secs_old: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<i64>, DbErr> {
    let queue = queue.to_string();
    let name = name.to_string();
    let cutoff = Sql::time(at(now) - secs(secs_old));
    let rows = sql!(
        "SELECT id FROM rwfw_jobs
          WHERE state = 'available' AND queue = {queue} AND name = {name} AND run_at < {cutoff}
          ORDER BY id LIMIT 1000"
    )
    .all(db)
    .await?;
    rows.iter().map(|row| get_int(row, "id")).collect()
}

pub(crate) async fn count(
    db: &impl ConnectionTrait,
    queue: &str,
    state: &'static str,
    cap: u64,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let queue = queue.to_string();
    let cap = cap as i64;
    let horizon = if state == "scheduled" {
        let until = Sql::time(at(now) + Duration::hours(24));
        sql!(" AND run_at < {until}")
    } else {
        Sql::new()
    };
    let row = sql!(
        "SELECT count(*) AS n FROM (SELECT 1 FROM rwfw_jobs
                                     WHERE state = {state} AND queue = {queue}{horizon}
                                     LIMIT {cap})"
    )
    .one(db)
    .await?;
    Ok(get_int(&row, "n")?.max(0) as u64)
}

pub(crate) async fn head_wait(
    db: &impl ConnectionTrait,
    queue: &str,
    now: Option<DateTime<Utc>>,
) -> Result<Option<f64>, DbErr> {
    let queue = queue.to_string();
    let row = sql!(
        "SELECT run_at FROM rwfw_jobs WHERE state = 'available' AND queue = {queue}
          ORDER BY priority DESC, run_at, id LIMIT 1"
    )
    .optional(db)
    .await?;
    match row {
        Some(row) => {
            let run_at = get_time_required(&row, "run_at")?;
            Ok(Some((at(now) - run_at).num_milliseconds() as f64 / 1000.0))
        }
        None => Ok(None),
    }
}

pub(crate) async fn take_turn(
    db: &impl ConnectionTrait,
    queue: &str,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let now = at(now);
    let queue = queue.to_string();
    let sampled = Sql::time(now);
    let before = Sql::time(now - Duration::minutes(1));
    let row = sql!(
        "INSERT INTO rwfw_job_queues (name, sampled_at) VALUES ({queue}, {sampled})
         ON CONFLICT (name) DO UPDATE SET sampled_at = excluded.sampled_at
          WHERE rwfw_job_queues.sampled_at IS NULL OR rwfw_job_queues.sampled_at < {before}
         RETURNING name"
    )
    .optional(db)
    .await?;
    Ok(row.is_some())
}

pub(crate) async fn write_waiting(
    db: &impl ConnectionTrait,
    queue: &str,
    waiting: u64,
) -> Result<(), DbErr> {
    let queue = queue.to_string();
    let waiting = waiting as i64;
    sql!("UPDATE rwfw_job_queues SET waiting = {waiting} WHERE name = {queue}")
        .execute(db)
        .await?;
    Ok(())
}

pub(crate) async fn queue_rows(db: &impl ConnectionTrait) -> Result<Vec<QueueRow>, DbErr> {
    let rows = sql!(
        "SELECT name, paused_at, paused_reason, worked_at, worked_by, waiting, sampled_at
           FROM rwfw_job_queues ORDER BY name"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(QueueRow {
                name: row.try_get("", "name")?,
                paused_at: get_time(row, "paused_at")?,
                paused_reason: row.try_get("", "paused_reason")?,
                worked_at: get_time(row, "worked_at")?,
                worked_by: row.try_get("", "worked_by")?,
                waiting: get_int_opt(row, "waiting")?,
                sampled_at: get_time(row, "sampled_at")?,
            })
        })
        .collect()
}

pub(crate) async fn pause(
    db: &impl ConnectionTrait,
    queue: &str,
    reason: &str,
    now: Option<DateTime<Utc>>,
) -> Result<(), DbErr> {
    let queue = queue.to_string();
    let reason = reason.to_string();
    let now = Sql::time(at(now));
    sql!(
        "INSERT INTO rwfw_job_queues (name, paused_at, paused_reason) VALUES ({queue}, {now}, {reason})
         ON CONFLICT (name) DO UPDATE SET paused_at = excluded.paused_at,
                                          paused_reason = excluded.paused_reason"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn resume(db: &impl ConnectionTrait, queue: &str) -> Result<(), DbErr> {
    let queue = queue.to_string();
    sql!("UPDATE rwfw_job_queues SET paused_at = NULL, paused_reason = NULL WHERE name = {queue}")
        .execute(db)
        .await?;
    Ok(())
}

/// A raw SQLite connection is the empty scope.
pub(crate) async fn caller_filter(_conn: &impl ConnectionTrait) -> Result<Filter, DbErr> {
    Ok(Filter {
        all: false,
        tenant: String::new(),
    })
}

fn filter(filter: &Filter) -> Sql {
    let all = filter.all;
    let tenant = filter.tenant.clone();
    sql!("({all} OR tenant_id = {tenant})")
}

pub(crate) async fn status(
    conn: &impl ConnectionTrait,
    id: i64,
    who: &Filter,
) -> Result<Option<JobInfo>, DbErr> {
    let who = filter(who);
    let columns = super::INFO_COLUMNS;
    let row = sql!("SELECT {columns:raw} FROM rwfw_jobs WHERE id = {id} AND {who}")
        .optional(conn)
        .await?;
    row.as_ref().map(info_from).transpose()
}

pub(crate) async fn cancel_waiting(
    conn: &impl ConnectionTrait,
    id: i64,
    who: &Filter,
    reason: &str,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let who = filter(who);
    let now = Sql::time(at(now));
    let reason = reason.to_string();
    let changed = sql!(
        "UPDATE rwfw_jobs
            SET state = 'cancelled', finished_at = {now}, last_error = {reason},
                args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END
          WHERE id = {id} AND state IN ('scheduled', 'available') AND {who}"
    )
    .execute(conn)
    .await?;
    Ok(changed > 0)
}

pub(crate) async fn request_cancel(
    conn: &impl ConnectionTrait,
    id: i64,
    who: &Filter,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let who = filter(who);
    let now = Sql::time(at(now));
    let changed = sql!(
        "UPDATE rwfw_jobs SET cancel_requested_at = COALESCE(cancel_requested_at, {now})
          WHERE id = {id} AND state = 'running' AND {who}"
    )
    .execute(conn)
    .await?;
    Ok(changed > 0)
}

pub(crate) async fn dead_for_hook(
    conn: &impl ConnectionTrait,
    dead_id: i64,
    runs: i32,
) -> Result<Option<HookTarget>, DbErr> {
    let row = sql!(
        "SELECT name, args, dead_reason, last_error, attempt, sensitive,
                {CHAIN_SENSITIVE:raw} AS chain_sensitive
           FROM rwfw_jobs
          WHERE id = {dead_id} AND state = 'dead' AND runs = {runs}"
    )
    .optional(conn)
    .await?;
    row.map(|row| hook_target(&row)).transpose()
}

pub(crate) async fn clear_dead_args(
    conn: &impl ConnectionTrait,
    dead_id: i64,
    runs: i32,
) -> Result<(), DbErr> {
    sql!(
        "UPDATE rwfw_jobs
            SET args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END
          WHERE id = {dead_id} AND state = 'dead' AND runs = {runs}
            AND (sensitive OR {CHAIN_SENSITIVE:raw})"
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub(crate) async fn table_exists(db: &impl ConnectionTrait) -> Result<bool, DbErr> {
    let row =
        sql!("SELECT count(*) AS n FROM sqlite_master WHERE type = 'table' AND name = 'rwfw_jobs'")
            .one(db)
            .await?;
    Ok(get_int(&row, "n")? > 0)
}

/// Whether R20's migration ran: `rwfw_schedules` comes with the columns of `rwfw_jobs`.
pub(crate) async fn schedules_exist(db: &impl ConnectionTrait) -> Result<bool, DbErr> {
    let row = sql!(
        "SELECT count(*) AS n FROM sqlite_master WHERE type = 'table' AND name = 'rwfw_schedules'"
    )
    .one(db)
    .await?;
    Ok(get_int(&row, "n")? > 0)
}

/// The trace of the first attempt of a job whose row had none.
pub(crate) async fn keep_trace(
    conn: &impl ConnectionTrait,
    id: i64,
    runs: i32,
    trace: &str,
) -> Result<(), DbErr> {
    sql!(
        "UPDATE rwfw_jobs SET trace = {trace}
          WHERE id = {id} AND runs = {runs} AND state = 'running'"
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// The trace of the job `id`.
pub(crate) async fn trace_of(
    conn: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<String>, DbErr> {
    let row = sql!("SELECT trace FROM rwfw_jobs WHERE id = {id}")
        .optional(conn)
        .await?;
    row.map_or(Ok(None), |row| row.try_get("", "trace"))
}

/// The trace of the batch `id`: its members have the one of whoever enqueued it.
pub(crate) async fn trace_of_batch(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<String>, DbErr> {
    let row =
        sql!("SELECT trace FROM rwfw_jobs WHERE batch_id = {id} AND trace IS NOT NULL LIMIT 1")
            .optional(conn)
            .await?;
    row.map_or(Ok(None), |row| row.try_get("", "trace"))
}

/// The `catch` of the chain of `id` was enqueued: a retry and a second death do not enqueue it
/// again.
pub(crate) async fn mark_caught(conn: &impl ConnectionTrait, id: i64) -> Result<(), DbErr> {
    sql!(
        "UPDATE rwfw_jobs SET chain = json_set(chain, '$.caught', json('true'))
          WHERE id = {id} AND chain IS NOT NULL"
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Whether the migrations of R28 (`rwfw_job_batches`, with its columns of `rwfw_jobs`), of R32
/// (`trace`) and of R29 (`steps`) ran.
pub(crate) async fn batches_exist(db: &impl ConnectionTrait) -> Result<bool, DbErr> {
    let row = sql!(
        "SELECT (SELECT count(*) FROM sqlite_master
                  WHERE type = 'table' AND name = 'rwfw_job_batches') = 1
                AND (SELECT count(*) FROM pragma_table_info('rwfw_jobs')
                      WHERE name IN ('chain', 'batch_id', 'batch_counted', 'trace', 'steps')) = 5
                AS present"
    )
    .one(db)
    .await?;
    get_bool(&row, "present")
}

/// SQLite has no notification queue.
pub(crate) async fn notification_usage(_db: &impl ConnectionTrait) -> Result<f64, DbErr> {
    Ok(0.0)
}

/// SQLite has no dead tuples to watch.
pub(crate) async fn tuples(
    _db: &impl ConnectionTrait,
) -> Result<Option<(i64, i64, Option<f64>)>, DbErr> {
    Ok(None)
}

#[cfg(feature = "testing")]
/// The rows of `name` (every row with `None`), in any state, oldest first, with their args:
/// the asserts of the tests.
pub(crate) async fn rows_named(
    db: &impl ConnectionTrait,
    name: Option<&str>,
) -> Result<Vec<(JobInfo, Option<serde_json::Value>)>, DbErr> {
    let columns = super::INFO_COLUMNS;
    let mut query = sql!("SELECT {columns:raw}, args FROM rwfw_jobs");
    if let Some(name) = name {
        let name = name.to_string();
        query.push(sql!(" WHERE name = {name}"));
    }
    query.push(sql!(" ORDER BY id"));
    let rows = query.all(db).await?;
    rows.iter()
        .map(|row| Ok((info_from(row)?, super::get_json(row, "args")?)))
        .collect()
}

#[cfg(feature = "testing")]
/// Set a waiting job's attempt count, so its next claim is attempt `attempt + 1`: the
/// `perform(..).attempt(n)` of the tests.
pub(crate) async fn set_attempt(
    db: &impl ConnectionTrait,
    id: i64,
    attempt: i32,
) -> Result<bool, DbErr> {
    let changed = sql!(
        "UPDATE rwfw_jobs SET attempt = {attempt}
          WHERE id = {id} AND state IN ('scheduled', 'available')"
    )
    .execute(db)
    .await?;
    Ok(changed == 1)
}

// --- the jobs:* commands ---------------------------------------------------------------------

/// Whether a `rwfw.dead_hook` for the row `j` waits or runs.
const HOOK_PENDING: &str = "EXISTS (SELECT 1 FROM rwfw_jobs h
                                    WHERE h.name = 'rwfw.dead_hook'
                                      AND h.state IN ('scheduled', 'available', 'running')
                                      AND json_extract(h.args, '$.dead_id') = j.id)";

pub(crate) async fn list(
    db: &impl ConnectionTrait,
    state: Option<&str>,
    queue: Option<&str>,
    name: Option<&str>,
    limit: u32,
) -> Result<Vec<(JobInfo, Option<serde_json::Value>, bool)>, DbErr> {
    let columns = super::INFO_COLUMNS;
    let mut query = sql!("SELECT {columns:raw}, args, sensitive FROM rwfw_jobs WHERE 1 = 1");
    if let Some(state) = state {
        let state = state.to_string();
        query.push(sql!(" AND state = {state}"));
    }
    if let Some(queue) = queue {
        let queue = queue.to_string();
        query.push(sql!(" AND queue = {queue}"));
    }
    if let Some(name) = name {
        let name = name.to_string();
        query.push(sql!(" AND name = {name}"));
    }
    let limit = i64::from(limit);
    query.push(sql!(" ORDER BY id DESC LIMIT {limit}"));
    let rows = query.all(db).await?;
    rows.iter()
        .map(|row| {
            Ok((
                info_from(row)?,
                super::get_json(row, "args")?,
                super::get_bool(row, "sensitive")?,
            ))
        })
        .collect()
}

pub(crate) async fn show(
    db: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<Vec<(&'static str, Option<String>)>>, DbErr> {
    let columns = Sql::join(
        super::SHOW_COLUMNS.iter().map(|column| {
            let column: &'static str = column;
            sql!("CAST({column:raw} AS TEXT) AS {column:raw}")
        }),
        ", ",
    );
    let query = sql!("SELECT {columns} FROM rwfw_jobs WHERE id = {id}");
    let Some(row) = query.optional(db).await? else {
        return Ok(None);
    };
    super::SHOW_COLUMNS
        .iter()
        .map(|column| Ok((*column, row.try_get::<Option<String>>("", column)?)))
        .collect::<Result<Vec<_>, DbErr>>()
        .map(Some)
}

pub(crate) async fn retry_target(
    db: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<super::RetryTarget>, DbErr> {
    let row = sql!(
        "SELECT j.state, j.name, j.args IS NOT NULL AS has_args, j.sensitive, j.queue,
                {HOOK_PENDING:raw} AS hook_pending
           FROM rwfw_jobs j WHERE j.id = {id}"
    )
    .optional(db)
    .await?;
    row.map(|row| {
        Ok(super::RetryTarget {
            state: row.try_get("", "state")?,
            name: row.try_get("", "name")?,
            has_args: super::get_bool(&row, "has_args")?,
            sensitive: super::get_bool(&row, "sensitive")?,
            queue: row.try_get("", "queue")?,
            hook_pending: super::get_bool(&row, "hook_pending")?,
        })
    })
    .transpose()
}

pub(crate) async fn retry(
    db: &impl ConnectionTrait,
    id: i64,
    no_expire: bool,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let now = at(now);
    let run_at = Sql::time(now);
    let keep = i32::from(!no_expire);
    let row = sql!("SELECT expire_after_ms FROM rwfw_jobs WHERE id = {id}")
        .optional(db)
        .await?;
    let after: Option<i64> = match &row {
        Some(row) => row.try_get("", "expire_after_ms")?,
        None => return Ok(false),
    };
    let expires_at = match after {
        Some(ms) if !no_expire => Some(Sql::time(now + Duration::milliseconds(ms))),
        _ => None,
    };
    let expires_at = expires_at.unwrap_or_else(|| sql!("NULL"));
    let changed = sql!(
        "UPDATE rwfw_jobs
            SET state = 'available', run_at = {run_at}, attempt = 0, losses = 0, snoozes = 0,
                releases = 0, waits = 0, decode_failures = 0, cancel_requested_at = NULL,
                dead_reason = NULL, finished_at = NULL, worker_id = NULL, lease_until = NULL,
                last_error = NULL, expires_at = {expires_at},
                expire_after_ms = CASE WHEN {keep} = 1 THEN expire_after_ms ELSE NULL END
          WHERE id = {id} AND state IN ('dead', 'cancelled') AND args IS NOT NULL"
    )
    .execute(db)
    .await?;
    Ok(changed == 1)
}

pub(crate) async fn key_holder(db: &impl ConnectionTrait, id: i64) -> Result<Option<i64>, DbErr> {
    let row = sql!(
        "SELECT p.id FROM rwfw_jobs p, rwfw_jobs j
          WHERE j.id = {id} AND p.id <> j.id AND p.name = j.name AND p.tenant_id = j.tenant_id
            AND p.unique_key = j.unique_key AND p.unique_mode IS NOT NULL
            AND (p.state IN ('scheduled', 'available')
                 OR (p.state = 'running' AND p.unique_mode = 'active'))
          ORDER BY p.id LIMIT 1"
    )
    .optional(db)
    .await?;
    row.map(|row| get_int(&row, "id")).transpose()
}

pub(crate) async fn dead_ids(
    db: &impl ConnectionTrait,
    name: Option<&str>,
    since_secs: Option<f64>,
    limit: u32,
    now: Option<DateTime<Utc>>,
) -> Result<(u64, Vec<i64>), DbErr> {
    let mut filter = sql!("state = 'dead'");
    if let Some(name) = name {
        let name = name.to_string();
        filter.push(sql!(" AND name = {name}"));
    }
    if let Some(since) = since_secs {
        let cutoff = Sql::time(at(now) - secs(since));
        filter.push(sql!(" AND finished_at >= {cutoff}"));
    }
    let count = sql!("SELECT count(*) AS n FROM rwfw_jobs WHERE {filter}")
        .one(db)
        .await?;
    let total = get_int(&count, "n")?.max(0) as u64;
    let limit = i64::from(limit);
    let rows = sql!("SELECT id FROM rwfw_jobs WHERE {filter} ORDER BY id LIMIT {limit}")
        .all(db)
        .await?;
    let ids = rows
        .iter()
        .map(|row| get_int(row, "id"))
        .collect::<Result<Vec<_>, DbErr>>()?;
    Ok((total, ids))
}

pub(crate) async fn cancel_named(
    db: &impl ConnectionTrait,
    name: &str,
    state: Option<&str>,
    reason: &str,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<String>, DbErr> {
    let name = name.to_string();
    let reason = reason.to_string();
    let finished = Sql::time(at(now));
    let states: Vec<String> = match state {
        Some(state) => vec![state.to_string()],
        None => vec!["scheduled".into(), "available".into()],
    };
    let rows = sql!(
        "UPDATE rwfw_jobs
            SET state = 'cancelled', finished_at = {finished}, last_error = {reason},
                args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END
          WHERE name = {name} AND state IN ({states:list})
         RETURNING queue"
    )
    .all(db)
    .await?;
    rows.iter().map(|row| row.try_get("", "queue")).collect()
}

pub(crate) async fn request_cancel_named(
    db: &impl ConnectionTrait,
    name: &str,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let name = name.to_string();
    let asked = Sql::time(at(now));
    sql!(
        "UPDATE rwfw_jobs SET cancel_requested_at = COALESCE(cancel_requested_at, {asked})
          WHERE name = {name} AND state = 'running'"
    )
    .execute(db)
    .await
}

pub(crate) async fn purge_count(
    db: &impl ConnectionTrait,
    state: &str,
    name: Option<&str>,
    before_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let filter = purge_filter(state, name, before_secs, now);
    let row = sql!("SELECT count(*) AS n FROM rwfw_jobs j WHERE {filter}")
        .one(db)
        .await?;
    Ok(get_int(&row, "n")?.max(0) as u64)
}

pub(crate) async fn purge(
    db: &impl ConnectionTrait,
    state: &str,
    name: Option<&str>,
    before_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let filter = purge_filter(state, name, before_secs, now);
    sql!(
        "DELETE FROM rwfw_jobs
          WHERE id IN (SELECT j.id FROM rwfw_jobs j WHERE {filter}
                        ORDER BY j.finished_at LIMIT 1000)"
    )
    .execute(db)
    .await
}

fn purge_filter(
    state: &str,
    name: Option<&str>,
    before_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Sql {
    let state = state.to_string();
    let cutoff = Sql::time(at(now) - secs(before_secs));
    let mut filter = sql!(
        "j.state = {state} AND j.finished_at < {cutoff}
         AND NOT (j.state = 'dead' AND {HOOK_PENDING:raw})
         AND NOT (j.batch_id IS NOT NULL AND j.batch_counted = 0)"
    );
    if let Some(name) = name {
        let name = name.to_string();
        filter.push(sql!(" AND j.name = {name}"));
    }
    filter
}

// --- batches (R28) -----------------------------------------------------------------------------

fn counted_from(row: &sea_orm::QueryResult) -> Result<Counted, DbErr> {
    Ok(Counted {
        pending: get_int(row, "pending")?,
        completed: get_int(row, "completed")?,
        total: get_int(row, "total")?,
        cancelled_at: get_bool(row, "cancelled_at")?,
        fire_catch: get_bool(row, "fire_catch")?,
        callbacks: get_json(row, "callbacks")?,
    })
}

fn unsettled_from(row: &sea_orm::QueryResult) -> Result<Unsettled, DbErr> {
    Ok(Unsettled {
        id: get_int(row, "id")?,
        state: row.try_get("", "state")?,
        unfinished_chain: row.try_get("", "chain_id")?,
    })
}

/// The row of a batch.
pub(crate) async fn insert_batch(
    conn: &impl ConnectionTrait,
    batch: &NewBatch,
    now: Option<DateTime<Utc>>,
) -> Result<(), DbErr> {
    let created = Sql::time(at(now));
    let finished_at = if batch.finished {
        Sql::time(at(now))
    } else {
        sql!("NULL")
    };
    let NewBatch {
        id,
        name,
        tenant,
        user,
        values,
        total,
        callbacks,
        finished,
    } = batch.clone();
    let pending = if finished { 0 } else { total };
    let values = values.as_ref().map(json_text);
    let callbacks = callbacks.as_ref().map(json_text);
    sql!(
        "INSERT INTO rwfw_job_batches
                (id, name, tenant_id, user_id, scope_values, total, pending, callbacks,
                 finished_at, created_at)
         VALUES ({id}, {name}, {tenant}, {user}, {values}, {total}, {pending}, {callbacks},
                 {finished_at}, {created})"
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Count members that ended, in one statement (after reading the callbacks as they were).
/// They come back only when this count makes one due, and the `catch` and the `then` leave the
/// stored ones at the first failure. `None` when the batch has no row, is finished, or has
/// fewer pending than `tally` (nothing changed).
pub(crate) async fn count_batch(
    conn: &impl ConnectionTrait,
    id: &str,
    tally: &Tally,
    now: Option<DateTime<Utc>>,
) -> Result<Option<Counted>, DbErr> {
    let ts = Sql::time(at(now));
    let id = id.to_string();
    let n = tally.total();
    let (c, f, x) = (tally.completed, tally.failed, tally.cancelled);
    let old = sql!("SELECT callbacks FROM rwfw_job_batches WHERE id = {id}")
        .optional(conn)
        .await?;
    let Some(old) = old else {
        return Ok(None);
    };
    let before = get_json(&old, "callbacks")?;
    let row = sql!(
        "UPDATE rwfw_job_batches
            SET pending = pending - {n}, completed = completed + {c}, failed = failed + {f},
                cancelled = cancelled + {x},
                caught_at = CASE WHEN {f} > 0 AND failed = 0 AND caught_at IS NULL
                                 THEN {ts} ELSE caught_at END,
                finished_at = CASE WHEN pending - {n} = 0 THEN {ts} ELSE finished_at END,
                callbacks = CASE WHEN {f} > 0 AND failed = 0
                                 THEN json_remove(callbacks, '$.catch', '$.then')
                                 ELSE callbacks END
          WHERE id = {id} AND finished_at IS NULL AND pending >= {n}
         RETURNING pending, completed, total, cancelled_at IS NOT NULL AS cancelled_at,
                   ({f} > 0 AND failed = {f}) AS fire_catch, NULL AS callbacks"
    )
    .optional(conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut counted = counted_from(&row)?;
    if counted.fire_catch || counted.pending == 0 {
        counted.callbacks = before;
    }
    Ok(Some(counted))
}

/// The batch was asked to cancel: `cancelled_at`, and no `then` any more. A statement that
/// touches no member. Nothing for a finished batch.
pub(crate) async fn mark_batch_cancelled(
    conn: &impl ConnectionTrait,
    id: &str,
    now: Option<DateTime<Utc>>,
) -> Result<(), DbErr> {
    let ts = Sql::time(at(now));
    let id = id.to_string();
    sql!(
        "UPDATE rwfw_job_batches
            SET cancelled_at = COALESCE(cancelled_at, {ts}),
                callbacks = json_remove(callbacks, '$.then')
          WHERE id = {id} AND finished_at IS NULL"
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// A member that ended and was not counted, marked counted, with its state and its batch:
/// `jobs:retry` counts it before it runs again.
pub(crate) async fn take_unsettled_job(
    conn: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<(String, String)>, DbErr> {
    let row = sql!(
        "UPDATE rwfw_jobs SET batch_counted = 1
          WHERE id = {id} AND batch_id IS NOT NULL AND batch_counted = 0
            AND state IN ('dead', 'cancelled')
         RETURNING state, batch_id"
    )
    .optional(conn)
    .await?;
    row.map(|row| Ok((row.try_get("", "state")?, row.try_get("", "batch_id")?)))
        .transpose()
}

/// A finished batch keeps no callbacks: its jobs were enqueued.
pub(crate) async fn clear_callbacks(conn: &impl ConnectionTrait, id: &str) -> Result<(), DbErr> {
    let id = id.to_string();
    sql!(
        "UPDATE rwfw_job_batches SET callbacks = NULL
          WHERE id = {id} AND finished_at IS NOT NULL AND callbacks IS NOT NULL"
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Whether the batch was asked to cancel, `None` without a row.
pub(crate) async fn batch_cancelled(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<bool>, DbErr> {
    let id = id.to_string();
    let row =
        sql!("SELECT cancelled_at IS NOT NULL AS cancelled FROM rwfw_job_batches WHERE id = {id}")
            .optional(conn)
            .await?;
    row.map(|row| get_bool(&row, "cancelled")).transpose()
}

/// Whether the caller sees the batch.
pub(crate) async fn batch_visible(
    conn: &impl ConnectionTrait,
    id: &str,
    who: &Filter,
) -> Result<bool, DbErr> {
    let id = id.to_string();
    let who = filter(who);
    let row = sql!("SELECT 1 AS one FROM rwfw_job_batches WHERE id = {id} AND {who}")
        .optional(conn)
        .await?;
    Ok(row.is_some())
}

/// Cancel the members of a batch that wait, counted in the same statement: how many.
pub(crate) async fn cancel_batch_waiting(
    conn: &impl ConnectionTrait,
    id: &str,
    now: Option<DateTime<Utc>>,
) -> Result<i64, DbErr> {
    let ts = Sql::time(at(now));
    let id = id.to_string();
    let changed = sql!(
        "UPDATE rwfw_jobs
            SET state = 'cancelled', finished_at = {ts}, last_error = 'batch cancelled',
                batch_counted = 1,
                args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END
          WHERE batch_id = {id} AND batch_counted = 0 AND state IN ('scheduled', 'available')"
    )
    .execute(conn)
    .await?;
    Ok(changed as i64)
}

/// Ask the running members of a batch to cancel.
pub(crate) async fn request_cancel_batch(
    conn: &impl ConnectionTrait,
    id: &str,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let ts = Sql::time(at(now));
    let id = id.to_string();
    sql!(
        "UPDATE rwfw_jobs SET cancel_requested_at = COALESCE(cancel_requested_at, {ts})
          WHERE batch_id = {id} AND batch_counted = 0 AND state = 'running'"
    )
    .execute(conn)
    .await
}

/// The batches that have members that ended and were not counted.
pub(crate) async fn unsettled_batches(
    conn: &impl ConnectionTrait,
    limit: i64,
) -> Result<Vec<String>, DbErr> {
    let rows = sql!(
        "SELECT DISTINCT batch_id FROM (
             SELECT batch_id FROM rwfw_jobs
              WHERE batch_id IS NOT NULL AND batch_counted = 0
                AND state IN ('completed', 'dead', 'cancelled')
              LIMIT {limit}) u"
    )
    .all(conn)
    .await?;
    rows.iter().map(|row| row.try_get("", "batch_id")).collect()
}

/// Mark the uncounted members of a batch that ended as counted, and say what they were.
pub(crate) async fn take_unsettled(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Vec<Unsettled>, DbErr> {
    let id = id.to_string();
    let rows = sql!(
        "UPDATE rwfw_jobs SET batch_counted = 1
          WHERE batch_id = {id} AND batch_counted = 0
            AND state IN ('completed', 'dead', 'cancelled')
         RETURNING id, state,
                   CASE WHEN json_array_length(COALESCE(json_extract(chain, '$.steps'), '[]')) > 0
                        THEN json_extract(chain, '$.id') END AS chain_id"
    )
    .all(conn)
    .await?;
    rows.iter().map(unsettled_from).collect()
}

/// How many members ended before `before` and are still not counted.
pub(crate) async fn stale_unsettled(
    conn: &impl ConnectionTrait,
    before: DateTime<Utc>,
) -> Result<i64, DbErr> {
    let before = Sql::time(before);
    let row = sql!(
        "SELECT COUNT(*) AS n FROM rwfw_jobs
          WHERE batch_id IS NOT NULL AND batch_counted = 0
            AND state IN ('completed', 'dead', 'cancelled') AND finished_at < {before}"
    )
    .one(conn)
    .await?;
    get_int(&row, "n")
}

/// Open batches created before `before` that count members still to end.
pub(crate) async fn open_batches(
    conn: &impl ConnectionTrait,
    before: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<String>, DbErr> {
    let before = Sql::time(before);
    let rows = sql!(
        "SELECT id FROM rwfw_job_batches
          WHERE finished_at IS NULL AND pending > 0 AND created_at < {before}
            AND NOT EXISTS (SELECT 1 FROM rwfw_jobs j
                             WHERE j.batch_id = rwfw_job_batches.id AND j.batch_counted = 0)
          ORDER BY created_at LIMIT {limit}"
    )
    .all(conn)
    .await?;
    rows.iter().map(|row| row.try_get("", "id")).collect()
}

/// The pending count of an open batch with no member left that is not counted.
pub(crate) async fn orphaned_pending(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<i64>, DbErr> {
    let id = id.to_string();
    let row = sql!(
        "SELECT pending FROM rwfw_job_batches b
          WHERE b.id = {id} AND b.finished_at IS NULL AND b.pending > 0
            AND NOT EXISTS (SELECT 1 FROM rwfw_jobs j
                             WHERE j.batch_id = b.id AND j.batch_counted = 0)"
    )
    .optional(conn)
    .await?;
    row.map(|row| get_int(&row, "pending")).transpose()
}

/// Delete finished batches that ended before `before`: how many (1000 at most).
pub(crate) async fn purge_batches(
    conn: &impl ConnectionTrait,
    before: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let before = Sql::time(before);
    sql!(
        "DELETE FROM rwfw_job_batches
          WHERE id IN (SELECT id FROM rwfw_job_batches
                        WHERE finished_at IS NOT NULL AND finished_at <= {before}
                        ORDER BY finished_at LIMIT 1000)"
    )
    .execute(conn)
    .await
}

/// A batch's counters, for the test harness.
#[cfg(feature = "testing")]
pub(crate) async fn batch_row(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<super::BatchRow>, DbErr> {
    let id = id.to_string();
    let row = sql!(
        "SELECT name, total, pending, completed, failed, cancelled, caught_at, cancelled_at,
                finished_at
           FROM rwfw_job_batches WHERE id = {id}"
    )
    .optional(conn)
    .await?;
    row.as_ref().map(super::batch_row_from).transpose()
}

/// How many jobs named `first` have a chain whose next step is named `next`.
#[cfg(feature = "testing")]
pub(crate) async fn chained_count(
    conn: &impl ConnectionTrait,
    first: &str,
    next: &str,
) -> Result<i64, DbErr> {
    let (first, next) = (first.to_string(), next.to_string());
    let row = sql!(
        "SELECT COUNT(*) AS n FROM rwfw_jobs
          WHERE name = {first} AND json_extract(chain, '$.steps[0].name') = {next}"
    )
    .one(conn)
    .await?;
    get_int(&row, "n")
}

// --- the CLI of chains and batches (`admin_groups`) --------------------------------------------

/// `jobs:batches`: the newest first.
pub(crate) async fn batches(
    db: &impl ConnectionTrait,
    open: bool,
    name: Option<&str>,
    limit: u32,
) -> Result<Vec<crate::jobs::admin_groups::BatchLine>, DbErr> {
    let columns = crate::jobs::admin_groups::BATCH_COLUMNS;
    let mut query = sql!("SELECT {columns:raw} FROM rwfw_job_batches WHERE 1 = 1");
    if open {
        query.push(sql!(" AND finished_at IS NULL"));
    }
    if let Some(name) = name {
        let name = name.to_string();
        query.push(sql!(" AND name = {name}"));
    }
    let limit = i64::from(limit);
    query.push(sql!(" ORDER BY created_at DESC, id DESC LIMIT {limit}"));
    let rows = query.all(db).await?;
    rows.iter()
        .map(crate::jobs::admin_groups::BatchLine::read)
        .collect()
}

/// `jobs:batch`: one batch, with its callbacks.
pub(crate) async fn batch_line(
    db: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<crate::jobs::admin_groups::BatchLine>, DbErr> {
    let columns = crate::jobs::admin_groups::BATCH_COLUMNS;
    let id = id.to_string();
    let row = sql!("SELECT {columns:raw}, callbacks FROM rwfw_job_batches WHERE id = {id}")
        .optional(db)
        .await?;
    row.as_ref()
        .map(crate::jobs::admin_groups::BatchLine::read)
        .transpose()
}

/// `jobs:batch`: the first members that did not complete.
pub(crate) async fn batch_members(
    db: &impl ConnectionTrait,
    id: &str,
    limit: i64,
) -> Result<Vec<crate::jobs::admin_groups::Member>, DbErr> {
    let id = id.to_string();
    let rows = sql!(
        "SELECT id, name, state, dead_reason FROM rwfw_jobs
          WHERE batch_id = {id} AND state <> 'completed' ORDER BY id LIMIT {limit}"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(crate::jobs::admin_groups::Member::read)
        .collect()
}

/// `jobs:cancel --batch`: the members that wait and the ones that run, before the cancel.
pub(crate) async fn batch_live(
    db: &impl ConnectionTrait,
    id: &str,
) -> Result<crate::jobs::admin_groups::Live, DbErr> {
    let id = id.to_string();
    let row = sql!(
        "SELECT COUNT(CASE WHEN state IN ('scheduled', 'available') THEN 1 END) AS waiting,
                COUNT(CASE WHEN state = 'running' THEN 1 END) AS running
           FROM rwfw_jobs WHERE batch_id = {id}"
    )
    .one(db)
    .await?;
    crate::jobs::admin_groups::Live::read(&row)
}

/// `jobs:show` and `jobs:retry`: the chain and the batch of a row.
pub(crate) async fn grouped(
    db: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<crate::jobs::admin_groups::Grouped>, DbErr> {
    let row = sql!(
        "SELECT j.chain, j.batch_id, j.batch_counted, b.name AS batch_name
           FROM rwfw_jobs j LEFT JOIN rwfw_job_batches b ON b.id = j.batch_id
          WHERE j.id = {id}"
    )
    .optional(db)
    .await?;
    row.as_ref()
        .map(crate::jobs::admin_groups::Grouped::read)
        .transpose()
}
