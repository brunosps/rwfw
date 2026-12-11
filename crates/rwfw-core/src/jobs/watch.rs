//! The watcher: in every process with registered jobs, whatever its role, outside the test
//! config. Once a minute per queue, the first process to take the turn counts the waiting jobs
//! and writes the number; every process reads the numbers back (the brake of the enqueue), and
//! gives the alarms: backlog, growth, a queue no worker serves, another app in the database,
//! dead tuples. It also reads the notification queue for the breaker.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr};

use super::driver::dispatch;
use super::{Jobs, TARGET, human, thousands};
use crate::app::AppState;

/// How often the watcher wakes.
const TICK: Duration = Duration::from_secs(30);
/// How often each alarm repeats.
const REPEAT: Duration = Duration::from_secs(300);
/// How many samples the growth alarm compares.
const GROWTH_SAMPLES: usize = 5;
/// How long a queue may go without a worker while its head waits.
const UNSERVED: Duration = Duration::from_secs(120);

/// What the watcher remembers between rounds.
#[derive(Default)]
pub(crate) struct Watch {
    /// The last samples of each queue, oldest first, with when they were taken.
    history: HashMap<String, VecDeque<(chrono::DateTime<chrono::Utc>, u64)>>,
    /// When each alarm last went out.
    reported: HashMap<(String, &'static str), Instant>,
    breaker_open: bool,
}

impl Watch {
    fn due(&mut self, queue: &str, alarm: &'static str) -> bool {
        let key = (queue.to_string(), alarm);
        match self.reported.get(&key) {
            Some(at) if at.elapsed() < REPEAT => false,
            _ => {
                self.reported.insert(key, Instant::now());
                true
            }
        }
    }
}

/// Start the watcher of `state`, unless the binary registers no job or the config is the test
/// harness's. It stops when the bus closes.
pub(crate) fn spawn(state: &AppState) {
    let jobs = state.jobs.clone();
    if jobs.registry().is_empty() || state.config.is_test_harness() {
        return;
    }
    let db = state.db.clone();
    let bus = state.bus.clone();
    let clock = state.clock.clone();
    tokio::spawn(clock.scope(async move {
        let mut watch = Watch::default();
        loop {
            tokio::time::sleep(TICK).await;
            if bus.is_closed() {
                return;
            }
            if let Err(error) = once(&jobs, &db, &mut watch, false).await {
                tracing::debug!(target: TARGET, "the watcher's round failed: {error}");
            }
        }
    }));
}

/// One round: the samples whose turn this process takes (every one with `force`), the reading
/// of the table, the alarms and the breaker.
pub(crate) async fn once(
    jobs: &Jobs,
    db: &DatabaseConnection,
    watch: &mut Watch,
    force: bool,
) -> Result<(), DbErr> {
    let config = jobs.config();
    let cap = config
        .max_backlog
        .max(config.backlog_warn)
        .saturating_add(1);
    let mut queues: BTreeSet<String> = jobs.registry().queues.clone();
    for row in dispatch!(db, queue_rows(db))? {
        queues.insert(row.name);
    }
    for queue in &queues {
        let now = jobs.now();
        let took = dispatch!(db, take_turn(db, queue, now))?;
        if took || force {
            let available = dispatch!(db, count(db, queue, "available", cap, now))?;
            let scheduled = dispatch!(db, count(db, queue, "scheduled", cap, now))?;
            dispatch!(
                db,
                write_waiting(db, queue, available.saturating_add(scheduled))
            )?;
        }
    }
    let rows = dispatch!(db, queue_rows(db))?;
    let now_at = jobs.clock().now();
    for row in &rows {
        let waiting = row.waiting.unwrap_or(0).max(0) as u64;
        jobs.set_waiting(&row.name, waiting);
        let history = watch.history.entry(row.name.clone()).or_default();
        if let Some(sampled_at) = row.sampled_at
            && history.back().is_none_or(|(at, _)| *at != sampled_at)
        {
            history.push_back((sampled_at, waiting));
            while history.len() > GROWTH_SAMPLES {
                history.pop_front();
            }
        }
        let growing = history.len() == GROWTH_SAMPLES
            && history
                .iter()
                .zip(history.iter().skip(1))
                .all(|((_, a), (_, b))| b > a);
        let head = if waiting > 0 {
            let now = jobs.now();
            dispatch!(db, head_wait(db, &row.name, now))?
                .map(|secs| Duration::from_secs_f64(secs.max(0.0)))
        } else {
            None
        };
        if config.backlog_warn > 0
            && waiting > config.backlog_warn
            && watch.due(&row.name, "backlog")
        {
            tracing::warn!(
                target: TARGET,
                "queue `{}` has about {} jobs waiting (jobs.backlog_warn {})",
                row.name,
                thousands(waiting),
                thousands(config.backlog_warn)
            );
        }
        if growing
            && head.is_some_and(|head| head > Duration::from_secs(300))
            && watch.due(&row.name, "growth")
        {
            tracing::warn!(
                target: TARGET,
                "queue `{}` grew in each of the last {GROWTH_SAMPLES} samples, and its first job \
                 has waited {}: the workers do not keep up",
                row.name,
                human(head.unwrap_or_default())
            );
        }
        let served_recently = row
            .worked_at
            .is_some_and(|at| (now_at - at).to_std().unwrap_or_default() < UNSERVED);
        if let Some(head) = head
            && head > UNSERVED
            && !served_recently
            && watch.due(&row.name, "unserved")
        {
            tracing::error!(
                target: TARGET,
                "queue `{}` has jobs waiting, the first for {}, and no worker served it in the \
                 last 2 minutes: an old main.rs without rwfw_core::process::run, a role split \
                 that left the queue out, or jobs.queues.{} at 0 everywhere",
                row.name,
                human(head),
                row.name
            );
        }
    }
    if db.get_database_backend() == DatabaseBackend::Postgres {
        breaker(jobs, db, watch).await;
        tuples(jobs, db, watch).await;
    }
    Ok(())
}

/// The breaker of the enqueue's notice: open above half of the server's notification queue,
/// closed below a quarter.
async fn breaker(jobs: &Jobs, db: &DatabaseConnection, watch: &mut Watch) {
    let usage = match jobs.bus().notification_usage() {
        Some(usage) => Some(usage),
        None => dispatch!(db, notification_usage(db)).ok(),
    };
    let Some(usage) = usage else {
        return;
    };
    let open = jobs.observe_notification_usage(usage);
    if open && (!watch.breaker_open || watch.due("", "breaker")) {
        tracing::warn!(
            target: TARGET,
            "the Postgres notification queue is {:.0}% full: enqueues stop notifying the workers \
             until it is below 25%, and the workers poll",
            usage * 100.0
        );
    }
    watch.breaker_open = open;
}

/// Dead tuples far above the live ones, with no recent autovacuum.
async fn tuples(jobs: &Jobs, db: &DatabaseConnection, watch: &mut Watch) {
    let _ = jobs;
    let Ok(Some((dead, live, minutes))) = dispatch!(db, tuples(db)) else {
        return;
    };
    let stale = minutes.is_none_or(|minutes| minutes > 10.0);
    if dead > 10 * live.max(1) && stale && watch.due("", "tuples") {
        tracing::warn!(
            target: TARGET,
            "rwfw_jobs has {} dead tuples for {} live ones, and no autovacuum in the last 10 \
             minutes: a long transaction may hold the vacuum horizon (docs/JOBS.md)",
            thousands(dead.max(0) as u64),
            thousands(live.max(0) as u64)
        );
    }
}
