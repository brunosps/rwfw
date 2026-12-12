//! The watcher: in every process with registered jobs, whatever its role, outside the test
//! config. Once a minute per queue, the first process to take the turn counts the waiting jobs
//! and writes the number; every process reads the numbers back (the brake of the enqueue), and
//! gives the alarms: backlog, growth, a queue no worker serves, another app in the database,
//! dead tuples. It also reads the notification queue for the breaker, and gives the alarms of
//! the schedules this binary declares: late, and stopped.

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
    /// Since when this process is awake, on the app's clock: the schedules' alarms wait 5
    /// minutes. A jump of the wall clock past the monotonic one between two rounds (a laptop
    /// back from sleep) counts as waking again.
    awake: Option<(
        chrono::DateTime<chrono::Utc>,
        chrono::DateTime<chrono::Utc>,
        Instant,
    )>,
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
    schedules(jobs, db, watch).await?;
    Ok(())
}

/// How long a process is awake before the schedules' alarms, and how late a time may be.
const SCHEDULE_LATE: Duration = Duration::from_secs(300);
/// A wall-clock jump past this between two rounds counts as waking again.
const WAKE_JUMP: Duration = Duration::from_secs(120);

/// The schedules' alarms, for the ones this binary declares that are not paused nor disabled
/// here. Late (`error`): the time this binary expects, by its own definition over the mark, is
/// more than 5 minutes past. Stopped (`warn`): no new job for 3 intervals, and at least an hour,
/// which the mark cannot show (the overlap held by a job that does not move, a dead job that
/// holds the key, a retry that keeps failing).
async fn schedules(jobs: &Jobs, db: &DatabaseConnection, watch: &mut Watch) -> Result<(), DbErr> {
    use crate::schedule::driver::dispatch as schedule_dispatch;
    let declarations = jobs.schedules();
    let active = declarations.active();
    if active.is_empty() {
        return Ok(());
    }
    let clock_now = jobs.clock().now();
    let instant = Instant::now();
    let awake_since = match watch.awake {
        Some((since, last, last_instant)) => {
            let wall = (clock_now - last).to_std().unwrap_or_default();
            let mono = instant.duration_since(last_instant);
            if !jobs.clock().is_controlled() && wall > mono + WAKE_JUMP {
                clock_now
            } else {
                since
            }
        }
        None => clock_now,
    };
    watch.awake = Some((awake_since, clock_now, instant));
    let late = chrono::Duration::from_std(SCHEDULE_LATE).expect("5 min");
    if clock_now - awake_since < late {
        return Ok(());
    }
    let names: Vec<String> = active.iter().map(|d| d.name.clone()).collect();
    let now = schedule_dispatch!(db, now(db, jobs.now()))?;
    let rows = match schedule_dispatch!(db, rows(db, Some(&names[..]))) {
        Ok(rows) => rows,
        Err(error) if crate::schedule::driver::is_missing_table(&error.to_string()) => {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    for declared in active {
        let name = declared.name.as_str();
        let row = rows.iter().find(|row| row.name == name);
        if row.is_some_and(|row| row.paused_at.is_some()) {
            continue;
        }
        let due = match row {
            Some(row) => {
                let start = crate::schedule::scheduler::start_of(
                    declared,
                    &row.definition,
                    row.defined_at,
                    row.through,
                    now,
                );
                declared.when.next_after(start)
            }
            None => declared.when.next_after(awake_since),
        };
        if let Some(due) = due
            && now - due > late
            && watch.due(name, "schedule late")
        {
            let why = match row {
                None => "it has no row in rwfw_schedules: no process runs the scheduler (a worker \
                         or all role with schedule.enabled)"
                    .to_string(),
                Some(row) => match (&row.failed_at, &row.last_error, row.handled_at) {
                    (Some(failed), Some(error), handled)
                        if handled.is_none_or(|handled| *failed >= handled) =>
                    {
                        format!("its rounds fail: {error}")
                    }
                    (_, _, Some(handled)) => format!(
                        "no round has handled it since {}: is a process with the worker or all \
                         role and schedule.enabled running?",
                        declared.when.local(handled)
                    ),
                    _ => "no process runs the scheduler (a worker or all role with \
                          schedule.enabled)"
                        .to_string(),
                },
            };
            tracing::event!(
                target: crate::schedule::TARGET,
                tracing::Level::ERROR,
                schedule.name = %name,
                "schedule `{name}` is late: its run for {} has not happened for {}; {why}",
                declared.when.local(due),
                human((now - due).to_std().unwrap_or_default())
            );
        }
        let Some(row) = row else {
            continue;
        };
        let interval = declared
            .when
            .interval_after(now)
            .unwrap_or_default()
            .saturating_mul(3)
            .max(Duration::from_secs(3600));
        let since = row.last_new_at.unwrap_or(row.created_at);
        let quiet = (now - since).to_std().unwrap_or_default();
        if row.streak > 0 && quiet > interval && watch.due(name, "schedule stopped") {
            let holder = match (row.last_job_id, &row.last_state) {
                (Some(id), Some(state)) => format!(", job #{id} is {state}"),
                _ => String::new(),
            };
            tracing::event!(
                target: crate::schedule::TARGET,
                tracing::Level::WARN,
                schedule.name = %name,
                "schedule `{name}` has not enqueued a job for {}: the last {} run{} gave `{}`{holder}",
                human(Duration::from_secs(quiet.as_secs())),
                row.streak,
                if row.streak == 1 { "" } else { "s" },
                row.last_outcome.as_deref().unwrap_or("nothing")
            );
        }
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
