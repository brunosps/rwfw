//! The reaper, every `heartbeat_secs`, and the maintenance, every `maintenance_secs`: the
//! expiry of waiting jobs, the purge of finished ones, and the names no binary knows. Each row
//! changes in a savepoint of its own, so one that fails leaves the batch going.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, TransactionTrait};

use super::driver::{self, Back, Fence, Lapsed, dispatch};
use super::group::{self, End, Ended};
use super::{DEAD_HOOK, DeadReason, Jobs, TARGET, backoff, human};

/// The rows the reaper takes in one round.
const REAP_BATCH: u32 = 100;
/// The rows of one batch of the expiry and the purge.
const BATCH: u32 = 1000;
/// How long the purge goes on in one round.
const PURGE_BUDGET: Duration = Duration::from_secs(10);
/// How often an orphan name is reported.
const ORPHAN_REPORT: Duration = Duration::from_secs(600);

/// Rescue the running jobs whose lease lapsed: back to `scheduled` after the backoff, with
/// `losses + 1`, or dead. `skip` holds the ids this process runs on SQLite. The queues of the
/// jobs that went back.
pub(crate) async fn reap(
    jobs: &Jobs,
    db: &DatabaseConnection,
    skip: Option<&[i64]>,
) -> Result<Vec<String>, DbErr> {
    let now = jobs.now();
    let tx = db.begin().await?;
    let rows = dispatch!(&tx, lapsed(&tx, now, REAP_BATCH))?;
    // What the round owes its batches is counted at its end, in batch id order, after every
    // member row is written: it holds no batch row while it still takes member rows.
    let mut tallies = group::Tallies::default();
    let mut queues = BTreeSet::new();
    let mut timed = false;
    for row in rows {
        if skip.is_some_and(|skip| skip.contains(&row.id)) {
            continue;
        }
        if row.grouped() && !timed {
            group::lock_timeout(&tx).await?;
            timed = true;
        }
        let savepoint = tx.begin().await?;
        let fence = Fence {
            id: row.id,
            runs: row.runs,
            worker: None,
        };
        let mut owed = None;
        match reap_one(jobs, &savepoint, &row, &fence, &mut owed).await {
            Ok(queue) => {
                savepoint.commit().await?;
                tallies.add(owed);
                if let Some(queue) = queue {
                    queues.insert(queue);
                }
            }
            Err(error) if driver::is_unique_violation(&error) => {
                savepoint.rollback().await?;
                let savepoint = tx.begin().await?;
                let count = row.batch.is_some();
                let done = async {
                    let newer = dispatch!(&savepoint, supersede(&savepoint, &fence, count, now))?;
                    let mut owed = None;
                    if newer.is_some() && row.grouped() {
                        owed = settle(jobs, &savepoint, &row, End::Cancelled).await?;
                    }
                    Ok::<_, DbErr>((newer, owed))
                }
                .await;
                match done {
                    Ok((newer, owed)) => {
                        savepoint.commit().await?;
                        tallies.add(owed);
                        if let Some(newer) = newer {
                            tracing::info!(
                                target: TARGET,
                                "job #{} cancelled: superseded by job {newer}, which has newer \
                                 args",
                                row.id
                            );
                        }
                    }
                    Err(error) => {
                        savepoint.rollback().await?;
                        tracing::warn!(target: TARGET, "the reaper left job #{}: {error}", row.id);
                    }
                }
            }
            Err(error) => {
                savepoint.rollback().await?;
                tracing::warn!(target: TARGET, "the reaper left job #{}: {error}", row.id);
            }
        }
    }
    group::apply(jobs, &tx, tallies).await?;
    tx.commit().await?;
    Ok(queues.into_iter().collect())
}

/// What the end of a lapsed job means for its chain and its batch.
async fn settle(
    jobs: &Jobs,
    conn: &impl ConnectionTrait,
    row: &Lapsed,
    end: End,
) -> Result<Option<(String, driver::Tally)>, DbErr> {
    group::settle(
        jobs,
        conn,
        Ended {
            id: row.id,
            end,
            chain: row.chain.as_ref(),
            batch: row.batch.as_deref(),
        },
        true,
    )
    .await
}

/// One lapsed job. The queue to wake, when it went back.
async fn reap_one(
    jobs: &Jobs,
    conn: &(impl ConnectionTrait + TransactionTrait),
    row: &Lapsed,
    fence: &Fence<'_>,
    owed: &mut Option<(String, driver::Tally)>,
) -> Result<Option<String>, DbErr> {
    let config = jobs.config();
    let registry = jobs.registry();
    let now = jobs.now();
    let worker = row.worker_id.as_deref().unwrap_or("?");
    let error = format!("lease lapsed: worker {worker} stopped renewing it");
    let known = registry.get(&row.name);
    let (attempts, base, max, hook) = match known {
        Some(job) => (
            row.max_attempts
                .map(|attempts| attempts.max(1) as u32)
                .unwrap_or(job.options.attempts),
            job.options.backoff,
            job.options.backoff_max,
            job.registration.has_on_dead,
        ),
        None => (
            u32::MAX,
            Duration::from_secs(config.defaults.backoff_secs),
            Duration::from_secs(config.defaults.backoff_max_secs),
            registry.wants_hook(&row.name),
        ),
    };
    let lost_too_often = (row.losses + 1) as u32 >= config.max_losses;
    // A job of a name this binary does not know is never exhausted here.
    let exhausted = known.is_some() && row.attempt.max(1) as u32 >= attempts;
    if !row.cancel_requested && (lost_too_often || exhausted) {
        let reason = if lost_too_often {
            DeadReason::LostTooOften
        } else {
            DeadReason::Exhausted
        };
        let reason = reason.as_str();
        let count = row.batch.is_some();
        if let Some((state, dead)) =
            dispatch!(conn, dead(conn, fence, reason, &error, hook, count, now))?
        {
            let is_dead = state == "dead";
            if is_dead && hook {
                dispatch!(conn, insert_hook(conn, row.id, &dead, now))?;
                jobs.wake(conn, [dead.queue.as_str()])
                    .await
                    .map_err(|error| DbErr::Custom(error.to_string()))?;
            }
            if row.grouped() {
                let end = if is_dead { End::Dead } else { End::Cancelled };
                *owed = settle(jobs, conn, row, end).await?;
            }
            if is_dead {
                tracing::error!(
                    target: TARGET,
                    "job #{} ({}) is dead ({reason}): {error}",
                    row.id,
                    row.name
                );
            }
        }
        return Ok(None);
    }
    let delay = backoff(base, max, row.attempt.max(1) as u32);
    let back = Back {
        available: false,
        delay_secs: delay.as_secs_f64(),
        after_lease_secs: None,
        floor_after_lease_secs: Some(config.heartbeat_secs as f64),
        lost: true,
        error: Some(error.clone()),
        give_back: false,
        snooze: false,
        wait: false,
        release: false,
        decode_failure: false,
        sleep: false,
    };
    let count = row.batch.is_some();
    match dispatch!(conn, back(conn, fence, &back, count, now))? {
        driver::BackDone::State(state) => {
            if state == "cancelled" && row.grouped() {
                *owed = settle(jobs, conn, row, End::Cancelled).await?;
            }
            tracing::warn!(
                target: TARGET,
                "job #{} ({}) rescued ({state}, retry in {}): {error}",
                row.id,
                row.name,
                human(delay)
            );
            Ok(None)
        }
        driver::BackDone::Fenced => Ok(None),
    }
}

/// One round of the maintenance: the expiry, the purge, the throttle windows and the orphan
/// names.
pub(crate) async fn maintain(jobs: &Jobs, db: &DatabaseConnection) -> Result<(), DbErr> {
    expire(jobs, db).await?;
    purge(jobs, db).await?;
    group::sweep(jobs, db).await?;
    group::reconcile(jobs, db).await?;
    group::retain(jobs, db).await?;
    let now = jobs.now();
    dispatch!(db, prune_throttles(db, now))?;
    turned_off(jobs, db).await?;
    orphans(jobs, db).await?;
    crate::schedule::prune_rows(jobs, db).await?;
    Ok(())
}

/// The waiting jobs past their `expires_at` become `dead(expired)`, with `on_dead`.
async fn expire(jobs: &Jobs, db: &DatabaseConnection) -> Result<(), DbErr> {
    let started = Instant::now();
    loop {
        let now = jobs.now();
        let tx = db.begin().await?;
        group::lock_timeout(&tx).await?;
        let rows = dispatch!(&tx, expiring(&tx, now, BATCH))?;
        let full = rows.len() as u32 >= BATCH;
        let mut tallies = group::Tallies::default();
        for (id, name) in rows {
            let hook = jobs.registry().wants_hook(&name) && name != DEAD_HOOK;
            let savepoint = tx.begin().await?;
            let result = async {
                let mut owed = None;
                let error = "expired before it ran";
                if let Some(dead) = dispatch!(
                    &savepoint,
                    dead_waiting(&savepoint, id, "expired", error, hook, now)
                )? {
                    if hook {
                        dispatch!(&savepoint, insert_hook(&savepoint, id, &dead.row, now))?;
                        jobs.wake(&savepoint, [dead.row.queue.as_str()])
                            .await
                            .map_err(|error| DbErr::Custom(error.to_string()))?;
                    }
                    owed = settle_cold(jobs, &savepoint, id, &dead, true).await?;
                }
                Ok::<_, DbErr>(owed)
            }
            .await;
            match result {
                Ok(owed) => {
                    savepoint.commit().await?;
                    tallies.add(owed);
                    tracing::error!(target: TARGET, "job #{id} ({name}) is dead (expired)");
                }
                Err(error) => {
                    savepoint.rollback().await?;
                    tracing::warn!(target: TARGET, "the expiry left job #{id}: {error}");
                }
            }
        }
        group::apply(jobs, &tx, tallies).await?;
        tx.commit().await?;
        if !full || started.elapsed() > PURGE_BUDGET {
            return Ok(());
        }
    }
}

/// Delete the finished jobs past their retention, in batches, up to 10 s a round.
async fn purge(jobs: &Jobs, db: &DatabaseConnection) -> Result<(), DbErr> {
    let retention = &jobs.config().retention;
    let started = Instant::now();
    let states = [
        ("completed", retention.completed_hours as f64 * 3600.0),
        ("cancelled", retention.cancelled_hours as f64 * 3600.0),
        ("dead", retention.dead_days as f64 * 86_400.0),
    ];
    for (state, older_than) in states {
        loop {
            let now = jobs.now();
            let deleted = dispatch!(db, prune(db, state, older_than, now))?;
            if deleted < u64::from(BATCH) || started.elapsed() > PURGE_BUDGET {
                break;
            }
        }
    }
    Ok(())
}

/// A waiting job that died without running, with what follows for its chain and its batch.
async fn settle_cold(
    jobs: &Jobs,
    conn: &impl ConnectionTrait,
    id: i64,
    dead: &driver::ColdDead,
    defer: bool,
) -> Result<Option<(String, driver::Tally)>, DbErr> {
    if dead.chain.is_none() && dead.batch.is_none() {
        return Ok(None);
    }
    group::settle(
        jobs,
        conn,
        Ended {
            id,
            end: End::Dead,
            chain: dead.chain.as_ref(),
            batch: dead.batch.as_deref(),
        },
        defer,
    )
    .await
}

/// `dead_waiting` of one job without a hook, in a transaction of its own, so the `catch` of
/// its chain and its count in its batch go with the death.
async fn kill_waiting(
    jobs: &Jobs,
    db: &DatabaseConnection,
    id: i64,
    reason: &str,
    error: &str,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<(), DbErr> {
    let tx = db.begin().await?;
    group::lock_timeout(&tx).await?;
    if let Some(dead) = dispatch!(&tx, dead_waiting(&tx, id, reason, error, false, now))? {
        settle_cold(jobs, &tx, id, &dead, false).await?;
    }
    tx.commit().await
}

/// The waiting jobs of the types this app turns off (their `when`) become dead now, without a
/// hook and with their sensitive args gone: the name is known, so they do not wait for
/// `unknown_dead_hours`. The ledger's reconcile then marks a mail's row `failed`.
async fn turned_off(jobs: &Jobs, db: &DatabaseConnection) -> Result<(), DbErr> {
    for name in jobs.registry().off_names() {
        let now = jobs.now();
        let ids = dispatch!(db, waiting_of(db, name))?;
        if ids.is_empty() {
            continue;
        }
        let error =
            format!("job `{name}` is off in this app: its `when` is false for the app's config");
        for id in &ids {
            if let Err(failure) = kill_waiting(jobs, db, *id, "off", &error, now).await {
                tracing::warn!(target: TARGET, "job #{id} was left waiting: {failure}");
            }
        }
        tracing::warn!(
            target: TARGET,
            "{} waiting jobs `{name}` are dead (off): the app's config turns the type off",
            ids.len()
        );
    }
    Ok(())
}

/// The names at the front of each queue that no binary here knows: a `warn` past
/// `unknown_warn_mins`, and `dead(unknown_kind)` past `unknown_dead_hours`, without a hook.
async fn orphans(jobs: &Jobs, db: &DatabaseConnection) -> Result<(), DbErr> {
    let config = jobs.config();
    let registry = jobs.registry();
    let mut queues: BTreeSet<String> = registry.queues.clone();
    for row in dispatch!(db, queue_rows(db))? {
        queues.insert(row.name);
    }
    let warn_after = config.unknown_warn_mins as f64 * 60.0;
    let dead_after = config.unknown_dead_hours as f64 * 3600.0;
    for queue in queues {
        let now = jobs.now();
        for (name, count, waited) in dispatch!(db, front(db, &queue, now))? {
            if name == DEAD_HOOK
                || registry.get(&name).is_some()
                || registry.is_off(&name)
                || waited < warn_after
            {
                continue;
            }
            if waited >= dead_after {
                let ids = dispatch!(db, orphans(db, &queue, &name, dead_after, now))?;
                let error = format!(
                    "no worker knew job `{name}` for {}h; retry it with jobs:retry once a \
                     binary knows it",
                    config.unknown_dead_hours
                );
                for id in &ids {
                    if let Err(failure) =
                        kill_waiting(jobs, db, *id, "unknown_kind", &error, now).await
                    {
                        tracing::warn!(target: TARGET, "job #{id} was left waiting: {failure}");
                    }
                }
                if !ids.is_empty() {
                    tracing::error!(
                        target: TARGET,
                        "{} jobs `{name}` in queue `{queue}` are dead (unknown_kind)",
                        ids.len()
                    );
                }
            } else if should_report(&queue, &name) {
                tracing::warn!(
                    target: TARGET,
                    "{count} jobs `{name}` wait in queue `{queue}` (the oldest for {}), and no \
                     binary here knows the name: an old binary of a rolling deploy, a renamed \
                     job, a module the binary does not link, or a type turned off by its `when`",
                    human(Duration::from_secs_f64(waited))
                );
            }
        }
    }
    Ok(())
}

/// Once every 10 minutes per queue and name.
fn should_report(queue: &str, name: &str) -> bool {
    static REPORTED: OnceLock<Mutex<HashMap<(String, String), Instant>>> = OnceLock::new();
    let mut reported = REPORTED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (queue.to_string(), name.to_string());
    match reported.get(&key) {
        Some(at) if at.elapsed() < ORPHAN_REPORT => false,
        _ => {
            reported.insert(key, Instant::now());
            true
        }
    }
}
