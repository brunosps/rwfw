//! The queue's SQL on Postgres. Names go qualified by `public.`, as the ledger's, since an app's
//! `search_path` may put another schema first.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbErr};

use super::{
    Back, BackDone, Claimed, ColdDead, Conflict, Counted, DeadRow, Dropped, Fence, Filter,
    HookTarget, Inserted, Lapsed, NewBatch, NewJob, Owned, QueueRow, Tally, Unsettled,
    claimed_from, get_bool, get_int, get_int_opt, get_json, get_time, get_time_required,
    hook_target, info_from, lapsed_from,
};
use crate::jobs::JobInfo;
use crate::sql::{Sql, sql};
use crate::trace::OWN;

/// The time of a statement: the test clock's when set, else the statement's own.
fn ts(now: Option<DateTime<Utc>>) -> Sql {
    sql!("COALESCE({now}::timestamptz, statement_timestamp())")
}

/// The fence: `id`, `runs`, `running` and, unless the reaper, the worker.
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

/// Whether the row's `chain` holds a sensitive step's args (R28): the twin of `sensitive` for
/// every statement that clears `args`.
const CHAIN_SENSITIVE: &str = "COALESCE((chain ->> 'sensitive')::boolean, false)";

/// `batch_counted = TRUE` in the statement that ends a job that owes a count.
fn counted(count: bool) -> Sql {
    if count {
        sql!(", batch_counted = TRUE")
    } else {
        Sql::new()
    }
}

/// The tenant guard of an insert.
fn guard(job: &NewJob) -> Sql {
    let free = job.guard_free;
    let tenant = job.tenant.clone();
    sql!(
        "({free} OR NULLIF(current_setting('rwfw.tenant_id', true), '') IS NULL
          OR current_setting('rwfw.tenant_id', true) = {tenant})"
    )
}

/// A dead job of the key inside the `after_dead` window, as of `at` (an SQL time).
fn dead_in_window(job: &NewJob, at: Sql) -> Option<Sql> {
    let window = job.after_dead_secs?;
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    Some(sql!(
        "EXISTS (SELECT 1 FROM public.rwfw_jobs d
                  WHERE d.state = 'dead' AND d.name = {name} AND d.tenant_id = {tenant}
                    AND d.unique_key = {key}
                    AND d.finished_at > {at} - make_interval(secs => {window}::float8))"
    ))
}

/// A pending job of the key.
fn pending_exists(job: &NewJob) -> Sql {
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    sql!(
        "EXISTS (SELECT 1 FROM public.rwfw_jobs p
                  WHERE p.name = {name} AND p.tenant_id = {tenant} AND p.unique_key = {key}
                    AND p.unique_mode IS NOT NULL AND p.state IN ('scheduled', 'available'))"
    )
}

/// `expire_after_ms` as seconds, for `make_interval`; NULL without one.
fn expire_secs(job: &NewJob) -> Sql {
    let ms = job.expire_after_ms;
    sql!("({ms}::bigint / 1000.0)::float8")
}

/// The plain and unique insert: never check and then insert.
pub(crate) async fn insert(
    conn: &impl ConnectionTrait,
    job: &NewJob,
    now: Option<DateTime<Utc>>,
) -> Result<Inserted, DbErr> {
    let ts = ts(now);
    let run_at = job.run_at;
    let delay = job.delay_secs;
    let guard = guard(job);
    let dead = match dead_in_window(job, sql!("c.ts")) {
        Some(exists) => sql!(" AND NOT {exists}"),
        None => Sql::new(),
    };
    let expire = expire_secs(job);
    let NewJob {
        name,
        queue,
        priority,
        args,
        tenant,
        user,
        values,
        key,
        expire_after_ms,
        max_attempts,
        timeout_ms,
        sensitive,
        chain,
        batch_id,
        trace,
        ..
    } = job.clone();
    let mode = job.mode.map(str::to_string);
    let schedule = job.schedule.clone();
    let scheduled_for = job.scheduled_for;
    let row = sql!(
        "WITH t AS (SELECT {ts} AS ts),
              c AS (SELECT ts, COALESCE({run_at}::timestamptz,
                                        ts + make_interval(secs => {delay}::float8)) AS run_at
                      FROM t)
         INSERT INTO public.rwfw_jobs (name, queue, state, priority, args, tenant_id, user_id,
                                       scope_values, unique_key, unique_mode, run_at, expires_at,
                                       expire_after_ms, max_attempts, timeout_ms, sensitive,
                                       created_at, schedule, scheduled_for, chain, batch_id,
                                       trace)
         SELECT {name}, {queue}, CASE WHEN c.run_at <= c.ts THEN 'available' ELSE 'scheduled' END,
                {priority}, {args}, {tenant}, {user}, {values}, {key}, {mode}, c.run_at,
                c.run_at + make_interval(secs => {expire}), {expire_after_ms}, {max_attempts},
                {timeout_ms}, {sensitive}, c.ts, {schedule}, {scheduled_for}::timestamptz,
                {chain}::jsonb, {batch_id}::text, {trace}::text
           FROM c
          WHERE {guard}{dead}
         ON CONFLICT DO NOTHING
         RETURNING id, state"
    )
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
    let ts = ts(now);
    let mut rows = Vec::with_capacity(jobs.len());
    for (ordinal, job) in jobs.iter().enumerate() {
        let ordinal = ordinal as i64;
        let NewJob {
            name,
            queue,
            priority,
            args,
            tenant,
            user,
            values,
            expire_after_ms,
            max_attempts,
            timeout_ms,
            sensitive,
            run_at,
            delay_secs,
            chain,
            batch_id,
            trace,
            ..
        } = job.clone();
        rows.push(sql!(
            "({ordinal}::bigint, {name}::text, {queue}::text, {priority}::smallint, {args}::jsonb,
              {tenant}::text, {user}::text, {values}::jsonb, {run_at}::timestamptz,
              {delay_secs}::float8, {expire_after_ms}::bigint, {max_attempts}::integer,
              {timeout_ms}::integer, {sensitive}::boolean, {chain}::jsonb, {batch_id}::text,
              {trace}::text)"
        ));
    }
    let values = Sql::join(rows, ", ");
    let rows = sql!(
        "WITH t AS (SELECT {ts} AS ts),
              v (ordinal, name, queue, priority, args, tenant_id, user_id, scope_values, run_at,
                 delay, expire_after_ms, max_attempts, timeout_ms, sensitive, chain, batch_id,
                 trace)
                 AS (VALUES {values}),
              c AS (SELECT v.*, t.ts,
                           COALESCE(v.run_at, t.ts + make_interval(secs => v.delay)) AS at
                      FROM v, t)
         INSERT INTO public.rwfw_jobs (name, queue, state, priority, args, tenant_id, user_id,
                                       scope_values, run_at, expires_at, expire_after_ms,
                                       max_attempts, timeout_ms, sensitive, created_at, chain,
                                       batch_id, trace)
         SELECT name, queue, CASE WHEN at <= ts THEN 'available' ELSE 'scheduled' END, priority,
                args, tenant_id, user_id, scope_values, at,
                at + make_interval(secs => (expire_after_ms / 1000.0)::float8), expire_after_ms,
                max_attempts, timeout_ms, sensitive, ts, chain, batch_id, trace
           FROM c
          ORDER BY ordinal
         RETURNING id, state"
    )
    .all(conn)
    .await?;
    let mut out = rows
        .iter()
        .map(|row| {
            let state: String = row.try_get("", "state")?;
            Ok((get_int(row, "id")?, state == "available"))
        })
        .collect::<Result<Vec<_>, DbErr>>()?;
    // The ids follow the order of the rows, which follows the ordinals.
    out.sort_by_key(|(id, _)| *id);
    Ok(out)
}

/// Why an insert gave no row.
pub(crate) async fn conflict(
    conn: &impl ConnectionTrait,
    job: &NewJob,
    now: Option<DateTime<Utc>>,
) -> Result<Conflict, DbErr> {
    let ts = ts(now);
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    let active = job.mode == Some("active");
    let window = job.after_dead_secs;
    let row = sql!(
        "SELECT NULLIF(current_setting('rwfw.tenant_id', true), '') AS session_tenant,
                (SELECT id FROM public.rwfw_jobs
                  WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}
                    AND ((unique_mode IS NOT NULL AND state IN ('scheduled', 'available'))
                         OR ({active} AND unique_mode = 'active' AND state = 'running'))
                  ORDER BY id LIMIT 1) AS holder,
                d.id AS dead_id,
                d.finished_at + make_interval(secs => {window}::float8) AS dead_until
           FROM (SELECT 1) one
           LEFT JOIN LATERAL (
                SELECT id, finished_at FROM public.rwfw_jobs
                 WHERE {window}::float8 IS NOT NULL AND state = 'dead' AND name = {name}
                   AND tenant_id = {tenant} AND unique_key = {key}
                   AND finished_at > {ts} - make_interval(secs => {window}::float8)
                 ORDER BY finished_at DESC LIMIT 1) d ON true"
    )
    .one(conn)
    .await?;
    let session: Option<String> = row.try_get("", "session_tenant")?;
    if !job.guard_free
        && let Some(session) = session
        && session != job.tenant
    {
        return Ok(Conflict::Tenant(session));
    }
    if let Some(holder) = get_int_opt(&row, "holder")? {
        return Ok(Conflict::Holder(holder));
    }
    if let (Some(dead), Some(until)) =
        (get_int_opt(&row, "dead_id")?, get_time(&row, "dead_until")?)
    {
        return Ok(Conflict::Dead(dead, until));
    }
    Ok(Conflict::Gone)
}

/// The tenant of the session, `None` without one.
pub(crate) async fn session_tenant(conn: &impl ConnectionTrait) -> Result<Option<String>, DbErr> {
    let row = sql!("SELECT NULLIF(current_setting('rwfw.tenant_id', true), '') AS t")
        .one(conn)
        .await?;
    row.try_get("", "t")
}

/// The debounce: a waiting job of the key always takes the args, even inside `after_dead`.
/// `Some((id, inserted))`, or `None` when a dead job of the key holds it or the guard refused.
pub(crate) async fn debounce(
    conn: &impl ConnectionTrait,
    job: &NewJob,
    wait_secs: f64,
    max_wait_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Option<(i64, bool)>, DbErr> {
    let ts = ts(now);
    let guard = guard(job);
    let dead = match dead_in_window(job, sql!("c.ts")) {
        Some(exists) => {
            let pending = pending_exists(job);
            sql!(" AND (NOT {exists} OR {pending})")
        }
        None => Sql::new(),
    };
    let expire = expire_secs(job);
    let NewJob {
        name,
        queue,
        priority,
        args,
        tenant,
        user,
        values,
        key,
        expire_after_ms,
        max_attempts,
        timeout_ms,
        sensitive,
        schedule,
        scheduled_for,
        trace,
        ..
    } = job.clone();
    let row = sql!(
        "WITH c AS (SELECT {ts} AS ts)
         INSERT INTO public.rwfw_jobs (name, queue, state, priority, args, tenant_id, user_id,
                                       scope_values, unique_key, unique_mode, run_at, run_by,
                                       expires_at, expire_after_ms, max_attempts, timeout_ms,
                                       sensitive, created_at, schedule, scheduled_for, trace)
         SELECT {name}, {queue}, 'scheduled', {priority}, {args}, {tenant}, {user}, {values},
                {key}, 'pending', c.ts + make_interval(secs => {wait_secs}::float8),
                c.ts + make_interval(secs => {max_wait_secs}::float8),
                c.ts + make_interval(secs => {wait_secs}::float8) + make_interval(secs => {expire}),
                {expire_after_ms}, {max_attempts}, {timeout_ms}, {sensitive}, c.ts, {schedule},
                {scheduled_for}::timestamptz, {trace}::text
           FROM c
          WHERE {guard}{dead}
         ON CONFLICT (name, tenant_id, unique_key)
            WHERE unique_mode IS NOT NULL AND state IN ('scheduled', 'available')
         DO UPDATE SET
            args = EXCLUDED.args,
            schedule = EXCLUDED.schedule,
            scheduled_for = EXCLUDED.scheduled_for,
            trace = EXCLUDED.trace,
            run_at = CASE WHEN rwfw_jobs.state = 'scheduled' AND rwfw_jobs.runs = 0
                          THEN LEAST(EXCLUDED.run_at, rwfw_jobs.run_by) ELSE rwfw_jobs.run_at END,
            expire_after_ms = EXCLUDED.expire_after_ms,
            expires_at = CASE WHEN rwfw_jobs.state = 'scheduled' AND rwfw_jobs.runs = 0
                              THEN LEAST(EXCLUDED.run_at, rwfw_jobs.run_by)
                              ELSE rwfw_jobs.run_at END
                         + make_interval(secs => (EXCLUDED.expire_after_ms / 1000.0)::float8)
         RETURNING id, (xmax = 0) AS inserted"
    )
    .optional(conn)
    .await?;
    row.map(|row| Ok((get_int(&row, "id")?, get_bool(&row, "inserted")?)))
        .transpose()
}

/// The throttle that merges, in the caller's transaction: lock the key's window, put the job
/// in the next slot or give the waiting one the args. `(id, inserted, available)`.
pub(crate) async fn throttle_merge(
    conn: &impl ConnectionTrait,
    job: &NewJob,
    period_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<(i64, bool, bool), DbErr> {
    let ts = ts(now);
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    let window = sql!(
        "INSERT INTO public.rwfw_job_throttles (name, tenant_id, unique_key, next_at)
         VALUES ({name}, {tenant}, {key}, '1970-01-01T00:00:00Z'::timestamptz)
         ON CONFLICT (name, tenant_id, unique_key) DO UPDATE SET next_at = rwfw_job_throttles.next_at
         RETURNING next_at"
    )
    .one(conn)
    .await?;
    let next_at = get_time(&window, "next_at")?;
    let expire = expire_secs(job);
    let NewJob {
        queue,
        priority,
        args,
        user,
        values,
        expire_after_ms,
        max_attempts,
        timeout_ms,
        sensitive,
        schedule,
        scheduled_for,
        trace,
        ..
    } = job.clone();
    let row = sql!(
        "WITH c AS (SELECT {ts} AS ts),
              s AS (SELECT ts, GREATEST(ts, {next_at}::timestamptz) AS run_at FROM c)
         INSERT INTO public.rwfw_jobs (name, queue, state, priority, args, tenant_id, user_id,
                                       scope_values, unique_key, unique_mode, run_at, expires_at,
                                       expire_after_ms, max_attempts, timeout_ms, sensitive,
                                       created_at, schedule, scheduled_for, trace)
         SELECT {name}, {queue}, CASE WHEN s.run_at <= s.ts THEN 'available' ELSE 'scheduled' END,
                {priority}, {args}, {tenant}, {user}, {values}, {key}, 'pending', s.run_at,
                s.run_at + make_interval(secs => {expire}), {expire_after_ms}, {max_attempts},
                {timeout_ms}, {sensitive}, s.ts, {schedule}, {scheduled_for}::timestamptz,
                {trace}::text
           FROM s
         ON CONFLICT (name, tenant_id, unique_key)
            WHERE unique_mode IS NOT NULL AND state IN ('scheduled', 'available')
         DO UPDATE SET args = EXCLUDED.args, schedule = EXCLUDED.schedule,
                       scheduled_for = EXCLUDED.scheduled_for, trace = EXCLUDED.trace
         RETURNING id, (xmax = 0) AS inserted, run_at, state"
    )
    .one(conn)
    .await?;
    let id = get_int(&row, "id")?;
    let inserted = get_bool(&row, "inserted")?;
    let state: String = row.try_get("", "state")?;
    if inserted {
        let run_at = get_time_required(&row, "run_at")?;
        sql!(
            "UPDATE public.rwfw_job_throttles
                SET next_at = {run_at}::timestamptz + make_interval(secs => {period_secs}::float8)
              WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}"
        )
        .execute(conn)
        .await?;
    }
    Ok((id, inserted, inserted && state == "available"))
}

/// The throttle that drops: a read without a lock decides most refusals; the upsert of the
/// window takes the slot; a waiting job of the key holds it (`Duplicate`).
pub(crate) async fn throttle_drop(
    conn: &impl ConnectionTrait,
    job: &NewJob,
    period_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Dropped, DbErr> {
    let name = job.name.clone();
    let tenant = job.tenant.clone();
    let key = job.key.clone();
    let read_ts = ts(now);
    let window = sql!(
        "SELECT next_at, next_at > {read_ts} AS inside FROM public.rwfw_job_throttles
          WHERE name = {name} AND tenant_id = {tenant} AND unique_key = {key}"
    )
    .optional(conn)
    .await?;
    if let Some(row) = &window
        && get_bool(row, "inside")?
    {
        return Ok(Dropped::Throttled(get_time_required(row, "next_at")?));
    }
    let ts_a = ts(now);
    let ts_b = ts(now);
    let taken = sql!(
        "INSERT INTO public.rwfw_job_throttles (name, tenant_id, unique_key, next_at)
         VALUES ({name}, {tenant}, {key}, {ts_a} + make_interval(secs => {period_secs}::float8))
         ON CONFLICT (name, tenant_id, unique_key) DO UPDATE SET next_at = EXCLUDED.next_at
          WHERE rwfw_job_throttles.next_at <= {ts_b}
         RETURNING next_at"
    )
    .optional(conn)
    .await?;
    if taken.is_none() {
        let row = sql!(
            "SELECT next_at FROM public.rwfw_job_throttles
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

/// Promote what is due; the queues of the promoted jobs, one per job.
pub(crate) async fn stage(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<String>, DbErr> {
    let ts = ts(now);
    let rows = sql!(
        "UPDATE public.rwfw_jobs SET state = 'available'
          WHERE id = ANY(ARRAY(SELECT id FROM public.rwfw_jobs
                                WHERE state = 'scheduled' AND run_at <= {ts}
                                ORDER BY run_at LIMIT 1000 FOR UPDATE SKIP LOCKED))
         RETURNING queue"
    )
    .all(db)
    .await?;
    rows.iter().map(|row| row.try_get("", "queue")).collect()
}

/// Seconds until the next scheduled job is due, if there is one (negative when overdue).
pub(crate) async fn next_due(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<Option<f64>, DbErr> {
    let ts = ts(now);
    let row = sql!(
        "SELECT EXTRACT(EPOCH FROM (SELECT min(run_at) FROM public.rwfw_jobs
                                     WHERE state = 'scheduled') - {ts})::float8 AS secs"
    )
    .one(db)
    .await?;
    row.try_get("", "secs")
}

/// Claim up to `limit` jobs of `queue` whose names this binary knows, unless the queue is
/// paused.
pub(crate) async fn claim(
    db: &impl ConnectionTrait,
    queue: &str,
    names: &[String],
    limit: u32,
    worker: &str,
    lease_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<Claimed>, DbErr> {
    let queue = queue.to_string();
    let worker = worker.to_string();
    let limit = i64::from(limit);
    let ts_a = ts(now);
    let ts_b = ts(now);
    let rows = sql!(
        "WITH next AS MATERIALIZED (
           SELECT id FROM public.rwfw_jobs
            WHERE state = 'available' AND queue = {queue} AND name IN ({names:list})
              AND NOT EXISTS (SELECT 1 FROM public.rwfw_job_queues q
                               WHERE q.name = {queue} AND q.paused_at IS NOT NULL)
            ORDER BY priority DESC, run_at, id
            LIMIT {limit}
            FOR UPDATE SKIP LOCKED)
         UPDATE public.rwfw_jobs j
            SET state = 'running', attempt = j.attempt + 1, runs = j.runs + 1, worker_id = {worker},
                attempted_at = {ts_a},
                lease_until = {ts_b} + make_interval(secs => {lease_secs}::float8)
           FROM next WHERE j.id = next.id
         RETURNING j.id, j.name, j.queue, j.args, j.tenant_id, j.user_id, j.scope_values,
                   j.attempt, j.runs, j.max_attempts, j.timeout_ms, j.expires_at, j.created_at,
                   j.snoozes, j.releases, j.decode_failures, j.run_at, j.attempted_at,
                   j.schedule, j.scheduled_for, j.chain, j.trace, j.steps,
                   CASE WHEN j.batch_counted THEN NULL ELSE j.batch_id END AS batch_id"
    )
    .all(db)
    .await?;
    rows.iter().map(claimed_from).collect()
}

#[cfg(feature = "testing")]
/// Claim one job by id, whatever its queue: the harness's `perform`.
pub(crate) async fn claim_one(
    db: &impl ConnectionTrait,
    id: i64,
    worker: &str,
    lease_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Option<Claimed>, DbErr> {
    let worker = worker.to_string();
    let ts_a = ts(now);
    let ts_b = ts(now);
    let row = sql!(
        "UPDATE public.rwfw_jobs j
            SET state = 'running', attempt = j.attempt + 1, runs = j.runs + 1, worker_id = {worker},
                attempted_at = {ts_a},
                lease_until = {ts_b} + make_interval(secs => {lease_secs}::float8)
          WHERE j.id = {id} AND j.state IN ('scheduled', 'available')
         RETURNING j.id, j.name, j.queue, j.args, j.tenant_id, j.user_id, j.scope_values,
                   j.attempt, j.runs, j.max_attempts, j.timeout_ms, j.expires_at, j.created_at,
                   j.snoozes, j.releases, j.decode_failures, j.run_at, j.attempted_at,
                   j.schedule, j.scheduled_for, j.chain, j.trace, j.steps,
                   CASE WHEN j.batch_counted THEN NULL ELSE j.batch_id END AS batch_id"
    )
    .optional(db)
    .await?;
    row.as_ref().map(claimed_from).transpose()
}

/// Renew the leases of `ids` that are this worker's, skipping rows another transaction locks:
/// `(id, cancel asked)` for each renewed.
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
    let ts = ts(now);
    let rows = sql!(
        "WITH mine AS (
           SELECT id FROM public.rwfw_jobs
            WHERE state = 'running' AND worker_id = {worker} AND id IN ({ids:list})
            FOR UPDATE SKIP LOCKED)
         UPDATE public.rwfw_jobs j
            SET lease_until = {ts} + make_interval(secs => {lease_secs}::float8)
           FROM mine WHERE j.id = mine.id
         RETURNING j.id, j.cancel_requested_at IS NOT NULL AS cancel"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| Ok((get_int(row, "id")?, get_bool(row, "cancel")?)))
        .collect()
}

/// Who owns `ids` now: `(id, runs, state, worker)`, read without a lock.
pub(crate) async fn owners(
    db: &impl ConnectionTrait,
    ids: &[i64],
) -> Result<Vec<(i64, i32, String, Option<String>)>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows =
        sql!("SELECT id, runs, state, worker_id FROM public.rwfw_jobs WHERE id IN ({ids:list})")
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

/// A row in `rwfw_job_queues` for each queue, made when missing.
pub(crate) async fn ensure_queues(
    db: &impl ConnectionTrait,
    queues: &[String],
) -> Result<(), DbErr> {
    if queues.is_empty() {
        return Ok(());
    }
    let rows = Sql::join(
        queues.iter().map(|queue| {
            let queue = queue.clone();
            sql!("({queue})")
        }),
        ", ",
    );
    sql!("INSERT INTO public.rwfw_job_queues (name) VALUES {rows} ON CONFLICT (name) DO NOTHING")
        .execute(db)
        .await?;
    Ok(())
}

/// `worked_at` and `worked_by` of the queues this worker serves, skipping locked rows.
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
    let ts = ts(now);
    sql!(
        "UPDATE public.rwfw_job_queues SET worked_at = {ts}, worked_by = {by}
          WHERE name IN (SELECT name FROM public.rwfw_job_queues WHERE name IN ({queues:list})
                         FOR UPDATE SKIP LOCKED)"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The queues among `queues` another app or environment served in the last 2 minutes, with
/// who.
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
    let ts = ts(now);
    let rows = sql!(
        "SELECT name, worked_by FROM public.rwfw_job_queues
          WHERE name IN ({queues:list}) AND worked_by IS NOT NULL AND worked_by <> {by}
            AND worked_at > {ts} - interval '2 minutes'
          ORDER BY name"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| Ok((row.try_get("", "name")?, row.try_get("", "worked_by")?)))
        .collect()
}

/// `completed`, or the row deleted when completed jobs are not kept. Always clears `chain`: the
/// next step carries what is left. `None` when the fence found no row, else whether a cancel
/// had been requested. `count` marks the member as owing the batch nothing more.
pub(crate) async fn complete(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    delete: bool,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<Option<bool>, DbErr> {
    let fence = self::fence(fence);
    let ts = ts(now);
    let counted = counted(count);
    let row = if delete {
        sql!(
            "DELETE FROM public.rwfw_jobs WHERE {fence}
             RETURNING cancel_requested_at IS NOT NULL AS cancel"
        )
        .optional(conn)
        .await?
    } else {
        sql!(
            "UPDATE public.rwfw_jobs
                SET state = 'completed', finished_at = {ts}, worker_id = NULL, lease_until = NULL,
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

/// Back to wait (`scheduled` or `available`), or `cancelled` when a cancel was asked. A
/// unique violation comes back as the error: the caller supersedes the job.
pub(crate) async fn back(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    back: &Back,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<BackDone, DbErr> {
    let fence = self::fence(fence);
    let target = if back.available {
        "'available'"
    } else {
        "'scheduled'"
    };
    let delay = back.delay_secs;
    let ts_a = ts(now);
    let run_at = match (back.after_lease_secs, back.floor_after_lease_secs) {
        (Some(after), _) => sql!("lease_until + make_interval(secs => {after}::float8)"),
        (None, Some(floor)) => sql!(
            "GREATEST({ts_a} + make_interval(secs => {delay}::float8),
                      lease_until + make_interval(secs => {floor}::float8))"
        ),
        (None, None) => sql!("{ts_a} + make_interval(secs => {delay}::float8)"),
    };
    let ts_b = ts(now);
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
    let retry = back.is_retry();
    let waits = if back.wait {
        sql!(", waits = waits + 1")
    } else {
        Sql::new()
    };
    // Only the `cancelled` end of this statement is an end for the batch.
    let counted = if count {
        sql!(", batch_counted = batch_counted OR cancel_requested_at IS NOT NULL")
    } else {
        Sql::new()
    };
    let row = sql!(
        "UPDATE public.rwfw_jobs SET
            state = CASE WHEN cancel_requested_at IS NOT NULL THEN 'cancelled' ELSE {target:raw} END,
            run_at = CASE WHEN cancel_requested_at IS NOT NULL THEN run_at ELSE {run_at} END,
            finished_at = CASE WHEN cancel_requested_at IS NOT NULL THEN {ts_b} ELSE NULL END,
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
///
/// `nested`: the row was written in a savepoint, so the caller's commit would only release it.
pub(crate) async fn keep_steps(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    steps: &serde_json::Value,
) -> Result<Option<Owned>, DbErr> {
    let fence = self::fence(fence);
    let steps = steps.clone();
    let row = sql!(
        "{OWN:raw} UPDATE public.rwfw_jobs
            SET steps = {steps}, attempt = 1, losses = 0, snoozes = 0, releases = 0, waits = 0,
                decode_failures = 0, expires_at = NULL, expire_after_ms = NULL
          WHERE {fence}
         RETURNING cancel_requested_at IS NOT NULL AS cancel, xmin::text::bigint <> txid_current() % 4294967296 AS nested"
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
        "{OWN:raw} UPDATE public.rwfw_jobs SET worker_id = worker_id WHERE {fence}
         RETURNING cancel_requested_at IS NOT NULL AS cancel, xmin::text::bigint <> txid_current() % 4294967296 AS nested"
    )
    .optional(conn)
    .await?;
    row.map(|row| Owned::read(&row)).transpose()
}

/// How many times a job waited for a budget or a rate limit: read only on that path, so a
/// schema without the column fails there and nowhere else.
pub(crate) async fn waits(conn: &impl ConnectionTrait, id: i64) -> Result<i64, DbErr> {
    let row = sql!("SELECT waits FROM public.rwfw_jobs WHERE id = {id}")
        .one(conn)
        .await?;
    row.try_get::<i32>("", "waits")
        .map(i64::from)
        .or_else(|_| row.try_get::<i64>("", "waits"))
}

/// `cancelled`, superseded by the newer waiting job of the same key: after a unique violation
/// of [`back`]. The newer one's id, or `None` when the fence found no row.
pub(crate) async fn supersede(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<Option<i64>, DbErr> {
    let id = fence.id;
    let newer = sql!(
        "SELECT p.id FROM public.rwfw_jobs p, public.rwfw_jobs j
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
    let ts = ts(now);
    let counted = counted(count);
    let changed = sql!(
        "UPDATE public.rwfw_jobs
            SET state = 'cancelled', finished_at = {ts}, worker_id = NULL, lease_until = NULL,
                last_error = {message}, args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END{counted}
          WHERE {fence}"
    )
    .execute(conn)
    .await?;
    Ok((changed > 0).then_some(newer))
}

/// `dead`, or `cancelled` when a cancel was asked. The row, when it became dead.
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
    let ts = ts(now);
    let reason = reason.to_string();
    let error = error.to_string();
    let counted = counted(count);
    let row = sql!(
        "UPDATE public.rwfw_jobs SET
            state = CASE WHEN cancel_requested_at IS NOT NULL THEN 'cancelled' ELSE 'dead' END,
            dead_reason = CASE WHEN cancel_requested_at IS NOT NULL THEN NULL ELSE {reason} END,
            last_error = CASE WHEN cancel_requested_at IS NOT NULL THEN 'cancel requested'
                              ELSE {error} END,
            finished_at = {ts}, worker_id = NULL, lease_until = NULL,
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

/// `cancelled` with the job's own reason (`JobError::cancel`).
pub(crate) async fn cancel_running(
    conn: &impl ConnectionTrait,
    fence: &Fence<'_>,
    reason: &str,
    count: bool,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let fence = self::fence(fence);
    let ts = ts(now);
    let reason = reason.to_string();
    let counted = counted(count);
    let changed = sql!(
        "UPDATE public.rwfw_jobs
            SET state = 'cancelled', finished_at = {ts}, worker_id = NULL, lease_until = NULL,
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

/// The hook of a dead job: `rwfw.dead_hook` in the dead job's queue and scope.
pub(crate) async fn insert_hook(
    conn: &impl ConnectionTrait,
    dead_id: i64,
    row: &DeadRow,
    now: Option<DateTime<Utc>>,
) -> Result<i64, DbErr> {
    let ts = ts(now);
    let args = serde_json::json!({ "dead_id": dead_id, "runs": row.runs });
    let name = crate::jobs::DEAD_HOOK.to_string();
    let DeadRow {
        queue,
        tenant,
        user,
        values,
        ..
    } = row.clone();
    let inserted = sql!(
        "WITH c AS (SELECT {ts} AS ts)
         INSERT INTO public.rwfw_jobs (name, queue, state, args, tenant_id, user_id, scope_values,
                                       run_at, created_at, trace)
         SELECT {name}, {queue}, 'available', {args}, {tenant}, {user}, {values}, c.ts, c.ts,
                (SELECT d.trace FROM public.rwfw_jobs d WHERE d.id = {dead_id})
           FROM c
         RETURNING id"
    )
    .one(conn)
    .await?;
    get_int(&inserted, "id")
}

/// The running jobs whose lease lapsed, locked for the reaper's transaction.
pub(crate) async fn lapsed(
    tx: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
    limit: u32,
) -> Result<Vec<Lapsed>, DbErr> {
    let ts = ts(now);
    let limit = i64::from(limit);
    let rows = sql!(
        "SELECT id, name, attempt, runs, losses, max_attempts, worker_id, lease_until,
                cancel_requested_at IS NOT NULL AS cancel, chain,
                CASE WHEN batch_counted THEN NULL ELSE batch_id END AS batch_id
           FROM public.rwfw_jobs
          WHERE state = 'running' AND lease_until < {ts}
          ORDER BY id LIMIT {limit} FOR UPDATE SKIP LOCKED"
    )
    .all(tx)
    .await?;
    rows.iter().map(lapsed_from).collect()
}

/// The waiting jobs past their `expires_at`, locked: `(id, name)`.
pub(crate) async fn expiring(
    tx: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
    limit: u32,
) -> Result<Vec<(i64, String)>, DbErr> {
    let ts = ts(now);
    let limit = i64::from(limit);
    let rows = sql!(
        "SELECT id, name FROM public.rwfw_jobs
          WHERE state IN ('scheduled', 'available') AND expires_at IS NOT NULL
            AND expires_at < {ts}
          ORDER BY expires_at LIMIT {limit} FOR UPDATE SKIP LOCKED"
    )
    .all(tx)
    .await?;
    rows.iter()
        .map(|row| Ok((get_int(row, "id")?, row.try_get("", "name")?)))
        .collect()
}

/// A waiting job made dead without running (`expired`, `off`, `unknown_kind`), in the caller's
/// transaction. The row, when it changed, with the chain and the batch it owed a count to: the
/// statement counts the job, so the caller settles it. A member already counted (a retry that
/// waits) has no batch here.
pub(crate) async fn dead_waiting(
    tx: &impl ConnectionTrait,
    id: i64,
    reason: &str,
    error: &str,
    hook: bool,
    now: Option<DateTime<Utc>>,
) -> Result<Option<ColdDead>, DbErr> {
    let ts = ts(now);
    let reason = reason.to_string();
    let error = error.to_string();
    // The old values: `RETURNING` sees the new ones, where the job is counted. The lock keeps
    // the row as read until the statement below.
    let old = sql!(
        "SELECT chain, CASE WHEN batch_counted THEN NULL ELSE batch_id END AS batch_id
           FROM public.rwfw_jobs
          WHERE id = {id} AND state IN ('scheduled', 'available') FOR UPDATE"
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
        "UPDATE public.rwfw_jobs
            SET state = 'dead', dead_reason = {reason}, last_error = {error}, finished_at = {ts},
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

/// One batch of the purge of a finished state: the rows deleted.
pub(crate) async fn prune(
    db: &impl ConnectionTrait,
    state: &str,
    older_than_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let state = state.to_string();
    let ts = ts(now);
    sql!(
        "DELETE FROM public.rwfw_jobs
          WHERE id IN (SELECT j.id FROM public.rwfw_jobs j
                        WHERE j.state = {state}
                          AND j.finished_at
                              < {ts} - make_interval(secs => {older_than_secs}::float8)
                          AND NOT (j.state = 'dead' AND EXISTS (
                                SELECT 1 FROM public.rwfw_jobs h
                                 WHERE h.name = 'rwfw.dead_hook'
                                   AND h.state IN ('scheduled', 'available', 'running')
                                   AND (h.args ->> 'dead_id')::bigint = j.id))
                          AND NOT (j.batch_id IS NOT NULL AND NOT j.batch_counted)
                        ORDER BY j.finished_at LIMIT 1000 FOR UPDATE OF j SKIP LOCKED)"
    )
    .execute(db)
    .await
}

/// The throttle windows past for more than a day.
pub(crate) async fn prune_throttles(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let ts = ts(now);
    sql!("DELETE FROM public.rwfw_job_throttles WHERE next_at < {ts} - interval '1 day'")
        .execute(db)
        .await
}

/// The names at the front of `queue` (the first 1000 in the claim's order): `(name, count,
/// seconds the oldest has waited)`.
pub(crate) async fn front(
    db: &impl ConnectionTrait,
    queue: &str,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<(String, i64, f64)>, DbErr> {
    let queue = queue.to_string();
    let ts = ts(now);
    let rows = sql!(
        "SELECT name, count(*) AS n,
                EXTRACT(EPOCH FROM {ts} - min(run_at))::float8 AS waited
           FROM (SELECT name, run_at FROM public.rwfw_jobs
                  WHERE state = 'available' AND queue = {queue}
                  ORDER BY priority DESC, run_at, id LIMIT 1000) f
          GROUP BY name"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("", "name")?,
                get_int(row, "n")?,
                row.try_get::<Option<f64>>("", "waited")?.unwrap_or(0.0),
            ))
        })
        .collect()
}

/// The ids of the waiting jobs of `name`, in every queue: a type turned off by its `when`.
pub(crate) async fn waiting_of(db: &impl ConnectionTrait, name: &str) -> Result<Vec<i64>, DbErr> {
    let name = name.to_string();
    let rows = sql!(
        "SELECT id FROM public.rwfw_jobs
          WHERE state IN ('scheduled', 'available') AND name = {name}
          ORDER BY id LIMIT 1000"
    )
    .all(db)
    .await?;
    rows.iter().map(|row| get_int(row, "id")).collect()
}

/// The ids of the waiting jobs of `name` in `queue` older than `secs`.
pub(crate) async fn orphans(
    db: &impl ConnectionTrait,
    queue: &str,
    name: &str,
    secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<i64>, DbErr> {
    let queue = queue.to_string();
    let name = name.to_string();
    let ts = ts(now);
    let rows = sql!(
        "SELECT id FROM public.rwfw_jobs
          WHERE state = 'available' AND queue = {queue} AND name = {name}
            AND run_at < {ts} - make_interval(secs => {secs}::float8)
          ORDER BY id LIMIT 1000"
    )
    .all(db)
    .await?;
    rows.iter().map(|row| get_int(row, "id")).collect()
}

/// A count of the jobs of `queue` in `state` (`scheduled` counts the next 24 hours), up to
/// `cap`.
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
        let ts = ts(now);
        sql!(" AND run_at < {ts} + interval '24 hours'")
    } else {
        Sql::new()
    };
    let row = sql!(
        "SELECT count(*) AS n FROM (SELECT 1 FROM public.rwfw_jobs
                                     WHERE state = {state} AND queue = {queue}{horizon}
                                     LIMIT {cap}) s"
    )
    .one(db)
    .await?;
    Ok(get_int(&row, "n")?.max(0) as u64)
}

/// How long the job at the head of `queue` has waited, in seconds.
pub(crate) async fn head_wait(
    db: &impl ConnectionTrait,
    queue: &str,
    now: Option<DateTime<Utc>>,
) -> Result<Option<f64>, DbErr> {
    let queue = queue.to_string();
    let ts = ts(now);
    let row = sql!(
        "SELECT EXTRACT(EPOCH FROM {ts} - run_at)::float8 AS waited FROM public.rwfw_jobs
          WHERE state = 'available' AND queue = {queue}
          ORDER BY priority DESC, run_at, id LIMIT 1"
    )
    .optional(db)
    .await?;
    match row {
        Some(row) => row.try_get("", "waited"),
        None => Ok(None),
    }
}

/// The sample's turn on `queue`: true when this process takes it (autocommit).
pub(crate) async fn take_turn(
    db: &impl ConnectionTrait,
    queue: &str,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let queue = queue.to_string();
    let ts = ts(now);
    let row = sql!(
        "INSERT INTO public.rwfw_job_queues (name, sampled_at) VALUES ({queue}, {ts})
         ON CONFLICT (name) DO UPDATE SET sampled_at = EXCLUDED.sampled_at
          WHERE rwfw_job_queues.sampled_at IS NULL
             OR rwfw_job_queues.sampled_at < EXCLUDED.sampled_at - interval '1 minute'
         RETURNING name"
    )
    .optional(db)
    .await?;
    Ok(row.is_some())
}

/// Write the sample of `queue`.
pub(crate) async fn write_waiting(
    db: &impl ConnectionTrait,
    queue: &str,
    waiting: u64,
) -> Result<(), DbErr> {
    let queue = queue.to_string();
    let waiting = waiting as i64;
    sql!("UPDATE public.rwfw_job_queues SET waiting = {waiting} WHERE name = {queue}")
        .execute(db)
        .await?;
    Ok(())
}

/// Every row of `rwfw_job_queues`.
pub(crate) async fn queue_rows(db: &impl ConnectionTrait) -> Result<Vec<QueueRow>, DbErr> {
    let rows = sql!(
        "SELECT name, paused_at, paused_reason, worked_at, worked_by, waiting, sampled_at
           FROM public.rwfw_job_queues ORDER BY name"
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

/// How full the server's notification queue is, from 0 to 1.
pub(crate) async fn notification_usage(db: &impl ConnectionTrait) -> Result<f64, DbErr> {
    let row = sql!("SELECT pg_notification_queue_usage() AS usage")
        .one(db)
        .await?;
    row.try_get("", "usage")
}

/// `(dead tuples, live tuples, minutes since the last autovacuum)` of `rwfw_jobs`.
pub(crate) async fn tuples(
    db: &impl ConnectionTrait,
) -> Result<Option<(i64, i64, Option<f64>)>, DbErr> {
    let row = sql!(
        "SELECT n_dead_tup, n_live_tup,
                EXTRACT(EPOCH FROM now() - GREATEST(last_autovacuum, last_vacuum))::float8 / 60
                    AS minutes
           FROM pg_stat_user_tables WHERE schemaname = 'public' AND relname = 'rwfw_jobs'"
    )
    .optional(db)
    .await?;
    row.map(|row| {
        Ok((
            get_int(&row, "n_dead_tup")?,
            get_int(&row, "n_live_tup")?,
            row.try_get::<Option<f64>>("", "minutes")?,
        ))
    })
    .transpose()
}

pub(crate) async fn pause(
    db: &impl ConnectionTrait,
    queue: &str,
    reason: &str,
    now: Option<DateTime<Utc>>,
) -> Result<(), DbErr> {
    let queue = queue.to_string();
    let reason = reason.to_string();
    let ts = ts(now);
    sql!(
        "INSERT INTO public.rwfw_job_queues (name, paused_at, paused_reason)
         VALUES ({queue}, {ts}, {reason})
         ON CONFLICT (name) DO UPDATE SET paused_at = EXCLUDED.paused_at,
                                          paused_reason = EXCLUDED.paused_reason"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn resume(db: &impl ConnectionTrait, queue: &str) -> Result<(), DbErr> {
    let queue = queue.to_string();
    sql!(
        "UPDATE public.rwfw_job_queues SET paused_at = NULL, paused_reason = NULL
          WHERE name = {queue}"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Who a raw connection is: every tenant when it acts as the unscoped role, else the tenant of
/// the session (`''` for none).
pub(crate) async fn caller_filter(conn: &impl ConnectionTrait) -> Result<Filter, DbErr> {
    let row = sql!(
        "SELECT COALESCE(current_setting('rwfw.tenant_id', true), '') AS tenant,
                current_user = public.rwfw_unscoped_role() AS all_tenants"
    )
    .one(conn)
    .await?;
    Ok(Filter {
        all: get_bool(&row, "all_tenants")?,
        tenant: row.try_get("", "tenant")?,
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
    let row = sql!("SELECT {columns:raw} FROM public.rwfw_jobs WHERE id = {id} AND {who}")
        .optional(conn)
        .await?;
    row.as_ref().map(info_from).transpose()
}

/// Cancel a waiting job, in the caller's transaction.
pub(crate) async fn cancel_waiting(
    conn: &impl ConnectionTrait,
    id: i64,
    who: &Filter,
    reason: &str,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let who = filter(who);
    let ts = ts(now);
    let reason = reason.to_string();
    let changed = sql!(
        "UPDATE public.rwfw_jobs
            SET state = 'cancelled', finished_at = {ts}, last_error = {reason},
                args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END
          WHERE id = {id} AND state IN ('scheduled', 'available') AND {who}"
    )
    .execute(conn)
    .await?;
    Ok(changed > 0)
}

/// Ask a running job to cancel: its next heartbeat fires its token.
pub(crate) async fn request_cancel(
    conn: &impl ConnectionTrait,
    id: i64,
    who: &Filter,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let who = filter(who);
    let ts = ts(now);
    let changed = sql!(
        "UPDATE public.rwfw_jobs SET cancel_requested_at = COALESCE(cancel_requested_at, {ts})
          WHERE id = {id} AND state = 'running' AND {who}"
    )
    .execute(conn)
    .await?;
    Ok(changed > 0)
}

/// The dead row a hook runs for, when it is still dead with the same run: `(name, args,
/// dead_reason, last_error, attempt, sensitive)`.
pub(crate) async fn dead_for_hook(
    conn: &impl ConnectionTrait,
    dead_id: i64,
    runs: i32,
) -> Result<Option<HookTarget>, DbErr> {
    let row = sql!(
        "SELECT name, args, dead_reason, last_error, attempt, sensitive,
                {CHAIN_SENSITIVE:raw} AS chain_sensitive
           FROM public.rwfw_jobs
          WHERE id = {dead_id} AND state = 'dead' AND runs = {runs}"
    )
    .optional(conn)
    .await?;
    row.map(|row| hook_target(&row)).transpose()
}

/// A sensitive dead job's args leave once its hook ran, with the same fence; so does a chain
/// that holds a sensitive step's.
pub(crate) async fn clear_dead_args(
    conn: &impl ConnectionTrait,
    dead_id: i64,
    runs: i32,
) -> Result<(), DbErr> {
    sql!(
        "UPDATE public.rwfw_jobs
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

/// Whether the queue's table is there.
pub(crate) async fn table_exists(db: &impl ConnectionTrait) -> Result<bool, DbErr> {
    let row = sql!("SELECT to_regclass('public.rwfw_jobs') IS NOT NULL AS present")
        .one(db)
        .await?;
    get_bool(&row, "present")
}

/// Whether R20's migration ran: `rwfw_schedules` comes with the columns of `rwfw_jobs`.
pub(crate) async fn schedules_exist(db: &impl ConnectionTrait) -> Result<bool, DbErr> {
    let row = sql!("SELECT to_regclass('public.rwfw_schedules') IS NOT NULL AS present")
        .one(db)
        .await?;
    get_bool(&row, "present")
}

/// The trace of the first attempt of a job whose row had none.
pub(crate) async fn keep_trace(
    conn: &impl ConnectionTrait,
    id: i64,
    runs: i32,
    trace: &str,
) -> Result<(), DbErr> {
    sql!(
        "UPDATE public.rwfw_jobs SET trace = {trace}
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
    let row = sql!("SELECT trace FROM public.rwfw_jobs WHERE id = {id}")
        .optional(conn)
        .await?;
    row.map_or(Ok(None), |row| row.try_get("", "trace"))
}

/// The trace of the batch `id`: its members have the one of whoever enqueued it.
pub(crate) async fn trace_of_batch(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<String>, DbErr> {
    let row = sql!(
        "SELECT trace FROM public.rwfw_jobs WHERE batch_id = {id} AND trace IS NOT NULL LIMIT 1"
    )
    .optional(conn)
    .await?;
    row.map_or(Ok(None), |row| row.try_get("", "trace"))
}

/// The `catch` of the chain of `id` was enqueued: a retry and a second death do not enqueue it
/// again.
pub(crate) async fn mark_caught(conn: &impl ConnectionTrait, id: i64) -> Result<(), DbErr> {
    sql!(
        "UPDATE public.rwfw_jobs SET chain = jsonb_set(chain, ARRAY['caught'], 'true'::jsonb)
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
        "SELECT to_regclass('public.rwfw_job_batches') IS NOT NULL
                AND (SELECT count(*) FROM information_schema.columns
                      WHERE table_schema = 'public' AND table_name = 'rwfw_jobs'
                        AND column_name IN ('chain', 'batch_id', 'batch_counted', 'trace', 'steps')) = 5
                AS present"
    )
    .one(db)
    .await?;
    get_bool(&row, "present")
}

#[cfg(feature = "testing")]
/// The rows of `name` (every row with `None`), in any state, oldest first, with their args:
/// the asserts of the tests.
pub(crate) async fn rows_named(
    db: &impl ConnectionTrait,
    name: Option<&str>,
) -> Result<Vec<(JobInfo, Option<serde_json::Value>)>, DbErr> {
    let columns = super::INFO_COLUMNS;
    let mut query = sql!("SELECT {columns:raw}, args FROM public.rwfw_jobs");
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
        "UPDATE public.rwfw_jobs SET attempt = {attempt}
          WHERE id = {id} AND state IN ('scheduled', 'available')"
    )
    .execute(db)
    .await?;
    Ok(changed == 1)
}

// --- the jobs:* commands ---------------------------------------------------------------------

/// Whether a `rwfw.dead_hook` for the row `j` waits or runs.
const HOOK_PENDING: &str = "EXISTS (SELECT 1 FROM public.rwfw_jobs h
                                    WHERE h.name = 'rwfw.dead_hook'
                                      AND h.state IN ('scheduled', 'available', 'running')
                                      AND (h.args ->> 'dead_id')::bigint = j.id)";

/// `jobs:list`: the newest rows first, with their args and whether they are sensitive.
pub(crate) async fn list(
    db: &impl ConnectionTrait,
    state: Option<&str>,
    queue: Option<&str>,
    name: Option<&str>,
    limit: u32,
) -> Result<Vec<(JobInfo, Option<serde_json::Value>, bool)>, DbErr> {
    let columns = super::INFO_COLUMNS;
    let mut query = sql!("SELECT {columns:raw}, args, sensitive FROM public.rwfw_jobs WHERE true");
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

/// `jobs:show`: every column as text.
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
    let query = sql!("SELECT {columns} FROM public.rwfw_jobs WHERE id = {id}");
    let Some(row) = query.optional(db).await? else {
        return Ok(None);
    };
    super::SHOW_COLUMNS
        .iter()
        .map(|column| Ok((*column, row.try_get::<Option<String>>("", column)?)))
        .collect::<Result<Vec<_>, DbErr>>()
        .map(Some)
}

/// `jobs:retry`: what the row is, before the retry.
pub(crate) async fn retry_target(
    db: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<super::RetryTarget>, DbErr> {
    let row = sql!(
        "SELECT j.state, j.name, j.args IS NOT NULL AS has_args, j.sensitive, j.queue,
                {HOOK_PENDING:raw} AS hook_pending
           FROM public.rwfw_jobs j WHERE j.id = {id}"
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

/// `jobs:retry`: a dead or cancelled job back to `available`, now. A unique violation means
/// another job holds its key.
pub(crate) async fn retry(
    db: &impl ConnectionTrait,
    id: i64,
    no_expire: bool,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let ts_a = ts(now);
    let ts_b = ts(now);
    let keep = i32::from(!no_expire);
    let changed = sql!(
        "UPDATE public.rwfw_jobs
            SET state = 'available', run_at = {ts_a}, attempt = 0, losses = 0, snoozes = 0,
                releases = 0, waits = 0, decode_failures = 0, cancel_requested_at = NULL,
                dead_reason = NULL, finished_at = NULL, worker_id = NULL, lease_until = NULL,
                last_error = NULL,
                expires_at = CASE WHEN {keep} = 1 AND expire_after_ms IS NOT NULL
                                  THEN {ts_b} + make_interval(secs => expire_after_ms / 1000.0)
                                  ELSE NULL END,
                expire_after_ms = CASE WHEN {keep} = 1 THEN expire_after_ms ELSE NULL END
          WHERE id = {id} AND state IN ('dead', 'cancelled') AND args IS NOT NULL"
    )
    .execute(db)
    .await?;
    Ok(changed == 1)
}

/// The job that holds the key of `id`: waiting, or running under `unique = "active"`.
pub(crate) async fn key_holder(db: &impl ConnectionTrait, id: i64) -> Result<Option<i64>, DbErr> {
    let row = sql!(
        "SELECT p.id FROM public.rwfw_jobs p, public.rwfw_jobs j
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

/// `jobs:retry --dead`: how many dead jobs match, and the oldest `limit` of them.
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
        let ts = ts(now);
        filter.push(sql!(
            " AND finished_at >= {ts} - make_interval(secs => {since}::float8)"
        ));
    }
    let count = sql!("SELECT count(*) AS n FROM public.rwfw_jobs WHERE {filter}")
        .one(db)
        .await?;
    let total = get_int(&count, "n")?.max(0) as u64;
    let limit = i64::from(limit);
    let rows = sql!("SELECT id FROM public.rwfw_jobs WHERE {filter} ORDER BY id LIMIT {limit}")
        .all(db)
        .await?;
    let ids = rows
        .iter()
        .map(|row| get_int(row, "id"))
        .collect::<Result<Vec<_>, DbErr>>()?;
    Ok((total, ids))
}

/// `jobs:cancel --name`: the waiting jobs of `name` (in `state`, if given) cancelled. Their
/// queues.
pub(crate) async fn cancel_named(
    db: &impl ConnectionTrait,
    name: &str,
    state: Option<&str>,
    reason: &str,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<String>, DbErr> {
    let name = name.to_string();
    let reason = reason.to_string();
    let ts = ts(now);
    let states: Vec<String> = match state {
        Some(state) => vec![state.to_string()],
        None => vec!["scheduled".into(), "available".into()],
    };
    let rows = sql!(
        "UPDATE public.rwfw_jobs
            SET state = 'cancelled', finished_at = {ts}, last_error = {reason},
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

/// `jobs:cancel --name`: the cancellation asked of the running jobs of `name`.
pub(crate) async fn request_cancel_named(
    db: &impl ConnectionTrait,
    name: &str,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let name = name.to_string();
    let ts = ts(now);
    sql!(
        "UPDATE public.rwfw_jobs SET cancel_requested_at = COALESCE(cancel_requested_at, {ts})
          WHERE name = {name} AND state = 'running'"
    )
    .execute(db)
    .await
}

/// `jobs:purge`: how many finished jobs match.
pub(crate) async fn purge_count(
    db: &impl ConnectionTrait,
    state: &str,
    name: Option<&str>,
    before_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let filter = purge_filter(state, name, before_secs, now);
    let row = sql!("SELECT count(*) AS n FROM public.rwfw_jobs j WHERE {filter}")
        .one(db)
        .await?;
    Ok(get_int(&row, "n")?.max(0) as u64)
}

/// `jobs:purge`: one batch of 1000 deleted. A dead job whose `on_dead` waits stays.
pub(crate) async fn purge(
    db: &impl ConnectionTrait,
    state: &str,
    name: Option<&str>,
    before_secs: f64,
    now: Option<DateTime<Utc>>,
) -> Result<u64, DbErr> {
    let filter = purge_filter(state, name, before_secs, now);
    sql!(
        "DELETE FROM public.rwfw_jobs
          WHERE id IN (SELECT j.id FROM public.rwfw_jobs j WHERE {filter}
                        ORDER BY j.finished_at LIMIT 1000 FOR UPDATE OF j SKIP LOCKED)"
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
    let ts = ts(now);
    let mut filter = sql!(
        "j.state = {state} AND j.finished_at < {ts} - make_interval(secs => {before_secs}::float8)
         AND NOT (j.state = 'dead' AND {HOOK_PENDING:raw})
         AND NOT (j.batch_id IS NOT NULL AND NOT j.batch_counted)"
    );
    if let Some(name) = name {
        let name = name.to_string();
        filter.push(sql!(" AND j.name = {name}"));
    }
    filter
}

// --- batches (R28) -----------------------------------------------------------------------------

/// The row of a batch.
pub(crate) async fn insert_batch(
    conn: &impl ConnectionTrait,
    batch: &NewBatch,
    now: Option<DateTime<Utc>>,
) -> Result<(), DbErr> {
    let ts = ts(now);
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
    sql!(
        "INSERT INTO public.rwfw_job_batches
                (id, name, tenant_id, user_id, scope_values, total, pending, callbacks,
                 finished_at, created_at)
         SELECT {id}, {name}, {tenant}, {user}, {values}::jsonb, {total}::bigint, {pending}::bigint,
                {callbacks}::jsonb, CASE WHEN {finished} THEN t.ts END, t.ts
           FROM (SELECT {ts} AS ts) t"
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Count members that ended, in one statement: the batch row is the last this transaction
/// locks. The callbacks come back (as they were) only when this count makes one due, and the
/// `catch` and the `then` leave the stored ones at the first failure, which fires the `catch`
/// once and makes the `then` impossible. `None` when the batch has no row, is finished, or has
/// fewer pending than `tally` (nothing changed).
pub(crate) async fn count_batch(
    conn: &impl ConnectionTrait,
    id: &str,
    tally: &Tally,
    now: Option<DateTime<Utc>>,
) -> Result<Option<Counted>, DbErr> {
    let ts = ts(now);
    let id = id.to_string();
    let n = tally.total();
    let (c, f, x) = (tally.completed, tally.failed, tally.cancelled);
    let row = sql!(
        "WITH t AS (SELECT {ts} AS ts)
         UPDATE public.rwfw_job_batches b
            SET pending = b.pending - {n}, completed = b.completed + {c}, failed = b.failed + {f},
                cancelled = b.cancelled + {x},
                caught_at = CASE WHEN {f} > 0 AND b.failed = 0 AND b.caught_at IS NULL
                                 THEN t.ts ELSE b.caught_at END,
                finished_at = CASE WHEN b.pending - {n} = 0 THEN t.ts ELSE b.finished_at END,
                callbacks = CASE WHEN {f} > 0 AND b.failed = 0
                                 THEN b.callbacks - 'catch' - 'then' ELSE b.callbacks END
           FROM t, (SELECT id, callbacks FROM public.rwfw_job_batches
                     WHERE id = {id} FOR UPDATE) o
          WHERE b.id = o.id AND b.finished_at IS NULL AND b.pending >= {n}
         RETURNING b.pending, b.completed, b.total, b.cancelled_at IS NOT NULL AS cancelled_at,
                   ({f} > 0 AND b.failed = {f}) AS fire_catch,
                   CASE WHEN ({f} > 0 AND b.failed = {f}) OR b.pending = 0
                        THEN o.callbacks END AS callbacks"
    )
    .optional(conn)
    .await?;
    row.map(|row| counted_from(&row)).transpose()
}

/// The batch was asked to cancel: `cancelled_at`, and no `then` any more. A statement that
/// touches no member. Nothing for a finished batch.
pub(crate) async fn mark_batch_cancelled(
    conn: &impl ConnectionTrait,
    id: &str,
    now: Option<DateTime<Utc>>,
) -> Result<(), DbErr> {
    let ts = ts(now);
    let id = id.to_string();
    sql!(
        "UPDATE public.rwfw_job_batches
            SET cancelled_at = COALESCE(cancelled_at, {ts}), callbacks = callbacks - 'then'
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
        "UPDATE public.rwfw_jobs SET batch_counted = TRUE
          WHERE id = {id} AND batch_id IS NOT NULL AND NOT batch_counted
            AND state IN ('dead', 'cancelled')
         RETURNING state, batch_id"
    )
    .optional(conn)
    .await?;
    row.map(|row| Ok((row.try_get("", "state")?, row.try_get("", "batch_id")?)))
        .transpose()
}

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

/// A finished batch keeps no callbacks: its jobs were enqueued.
pub(crate) async fn clear_callbacks(conn: &impl ConnectionTrait, id: &str) -> Result<(), DbErr> {
    let id = id.to_string();
    sql!(
        "UPDATE public.rwfw_job_batches SET callbacks = NULL
          WHERE id = {id} AND finished_at IS NOT NULL AND callbacks IS NOT NULL"
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Whether the batch was asked to cancel, `None` without a row. No lock: the cancel writes it
/// before it touches a member, and a step that read the old value ends up counted anyway.
pub(crate) async fn batch_cancelled(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<bool>, DbErr> {
    let id = id.to_string();
    let row = sql!(
        "SELECT cancelled_at IS NOT NULL AS cancelled FROM public.rwfw_job_batches
          WHERE id = {id}"
    )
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
    let row = sql!("SELECT 1 AS one FROM public.rwfw_job_batches WHERE id = {id} AND {who}")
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
    let ts = ts(now);
    let id = id.to_string();
    let changed = sql!(
        "UPDATE public.rwfw_jobs
            SET state = 'cancelled', finished_at = {ts}, last_error = 'batch cancelled',
                batch_counted = TRUE,
                args = CASE WHEN sensitive THEN NULL ELSE args END,
                steps = CASE WHEN sensitive THEN NULL ELSE steps END,
                chain = CASE WHEN {CHAIN_SENSITIVE:raw} THEN NULL ELSE chain END
          WHERE batch_id = {id} AND NOT batch_counted AND state IN ('scheduled', 'available')"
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
    let ts = ts(now);
    let id = id.to_string();
    sql!(
        "UPDATE public.rwfw_jobs SET cancel_requested_at = COALESCE(cancel_requested_at, {ts})
          WHERE batch_id = {id} AND NOT batch_counted AND state = 'running'"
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
             SELECT batch_id FROM public.rwfw_jobs
              WHERE batch_id IS NOT NULL AND NOT batch_counted
                AND state IN ('completed', 'dead', 'cancelled')
              LIMIT {limit}) u"
    )
    .all(conn)
    .await?;
    rows.iter().map(|row| row.try_get("", "batch_id")).collect()
}

/// Mark the uncounted members of a batch that ended as counted, and say what they were. Rows
/// another transaction holds are left to its owner (`SKIP LOCKED`).
pub(crate) async fn take_unsettled(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Vec<Unsettled>, DbErr> {
    let id = id.to_string();
    let rows = sql!(
        "UPDATE public.rwfw_jobs j SET batch_counted = TRUE
          WHERE j.id IN (SELECT id FROM public.rwfw_jobs
                          WHERE batch_id = {id} AND NOT batch_counted
                            AND state IN ('completed', 'dead', 'cancelled')
                          ORDER BY id FOR UPDATE SKIP LOCKED)
         RETURNING j.id, j.state,
                   CASE WHEN jsonb_array_length(COALESCE(j.chain -> 'steps', '[]'::jsonb)) > 0
                        THEN j.chain ->> 'id' END AS chain_id"
    )
    .all(conn)
    .await?;
    rows.iter().map(unsettled_from).collect()
}

fn unsettled_from(row: &sea_orm::QueryResult) -> Result<Unsettled, DbErr> {
    Ok(Unsettled {
        id: get_int(row, "id")?,
        state: row.try_get("", "state")?,
        unfinished_chain: row.try_get("", "chain_id")?,
    })
}

/// How many members ended before `before` and are still not counted.
pub(crate) async fn stale_unsettled(
    conn: &impl ConnectionTrait,
    before: DateTime<Utc>,
) -> Result<i64, DbErr> {
    let row = sql!(
        "SELECT COUNT(*) AS n FROM public.rwfw_jobs
          WHERE batch_id IS NOT NULL AND NOT batch_counted
            AND state IN ('completed', 'dead', 'cancelled') AND finished_at < {before}::timestamptz"
    )
    .one(conn)
    .await?;
    get_int(&row, "n")
}

/// Open batches created before `before` that count members still to end: the ones a member
/// deleted by hand can leave stuck.
pub(crate) async fn open_batches(
    conn: &impl ConnectionTrait,
    before: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<String>, DbErr> {
    let rows = sql!(
        "SELECT id FROM public.rwfw_job_batches
          WHERE finished_at IS NULL AND pending > 0 AND created_at < {before}::timestamptz
            AND NOT EXISTS (SELECT 1 FROM public.rwfw_jobs j
                             WHERE j.batch_id = rwfw_job_batches.id AND NOT j.batch_counted)
          ORDER BY created_at LIMIT {limit}"
    )
    .all(conn)
    .await?;
    rows.iter().map(|row| row.try_get("", "id")).collect()
}

/// The members a batch still owes: the pending count of an open batch with no member left that
/// is not counted, under the batch's lock. `None` when the batch is fine, busy or gone.
pub(crate) async fn orphaned_pending(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<i64>, DbErr> {
    let id = id.to_string();
    let row = sql!(
        "SELECT pending FROM public.rwfw_job_batches b
          WHERE b.id = {id} AND b.finished_at IS NULL AND b.pending > 0
            AND NOT EXISTS (SELECT 1 FROM public.rwfw_jobs j
                             WHERE j.batch_id = b.id AND NOT j.batch_counted)
            FOR UPDATE OF b SKIP LOCKED"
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
    sql!(
        "DELETE FROM public.rwfw_job_batches
          WHERE id IN (SELECT id FROM public.rwfw_job_batches
                        WHERE finished_at IS NOT NULL AND finished_at <= {before}::timestamptz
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
           FROM public.rwfw_job_batches WHERE id = {id}"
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
        "SELECT COUNT(*) AS n FROM public.rwfw_jobs
          WHERE name = {first} AND chain -> 'steps' -> 0 ->> 'name' = {next}"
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
    let mut query = sql!("SELECT {columns:raw} FROM public.rwfw_job_batches WHERE true");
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
    let row = sql!("SELECT {columns:raw}, callbacks FROM public.rwfw_job_batches WHERE id = {id}")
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
        "SELECT id, name, state, dead_reason FROM public.rwfw_jobs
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
           FROM public.rwfw_jobs WHERE batch_id = {id}"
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
           FROM public.rwfw_jobs j LEFT JOIN public.rwfw_job_batches b ON b.id = j.batch_id
          WHERE j.id = {id}"
    )
    .optional(db)
    .await?;
    row.as_ref()
        .map(crate::jobs::admin_groups::Grouped::read)
        .transpose()
}
