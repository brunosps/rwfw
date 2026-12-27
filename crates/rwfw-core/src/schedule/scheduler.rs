//! The scheduler in the worker: it registers the schedules this binary declares, and fires each
//! time once, by the mark of its row (`through`). A round locks the row, enqueues and moves the
//! mark in one transaction; the instances that lose the race skip the locked row. Nothing is
//! elected. The guide is `docs/SCHEDULE.md`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{DatabaseConnection, DbErr, TransactionTrait};
use tokio::sync::watch;
use tokio::time::Instant;

use super::driver::{Finish, Locked, Register, ViewRow, dispatch};
use super::{Declarations, Declared, GRACE, MAX_COUNT, Missed, Overlap, TARGET};
use crate::jobs::{Enqueue, Enqueued, JobId, Jobs, QueueError};

/// The longest the loop sleeps: it looks at pauses, new rows and the other instances' progress.
const MAX_WAIT: Duration = Duration::from_secs(60);
/// After the next time, so the database's clock has passed it.
const AFTER_DUE: Duration = Duration::from_millis(50);
/// How often the loop registers its schedules again (`seen_at`, and a definition another binary
/// wrote over).
const SEEN_EVERY: Duration = Duration::from_secs(3600);
/// The longest wait between the tries of a failing schedule.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// How often a failing schedule warns again.
const WARN_EVERY: Duration = Duration::from_secs(300);

/// What one round did.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) enum Round {
    /// The row moved: jobs went in, or the time was skipped or missed.
    Done(Report),
    /// Another instance has the row or already handled it, or it is paused.
    Taken,
    /// Nothing is due yet by the database's clock.
    Early,
}

/// What the log of a round takes from its transaction.
struct Fired {
    locked: Locked,
    latest: DateTime<Utc>,
}

/// What a round did, for the logs and the tests.
#[derive(Debug, Clone, Default)]
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) struct Report {
    pub(crate) name: String,
    /// Each time a job was enqueued for, with what the enqueue gave.
    pub(crate) fired: Vec<(DateTime<Utc>, Enqueued)>,
    pub(crate) outcome: Option<&'static str>,
    /// Times not fired, up to [`MAX_COUNT`]; `more` past it.
    pub(crate) missed: u64,
    pub(crate) more: bool,
    /// The previous job still waited or ran (`Overlap::Skip`).
    pub(crate) skipped: Option<JobId>,
    /// The previous job waited for a retry and runs now.
    pub(crate) advanced: Option<JobId>,
    /// The mark was ahead of the clock by more than a period, and went back to now.
    pub(crate) clock_back: bool,
    /// The round failed and was rolled back (the harness's `run_due`; the loop backs off).
    pub(crate) error: Option<String>,
}

/// When a schedule's next round is.
enum Next {
    /// Now, for this time.
    Now(DateTime<Utc>),
    /// Not before this time.
    At(DateTime<Utc>),
    /// Never: the definition has no time left.
    Never,
}

/// How far the mark may be ahead of the clock before the clock counts as gone back: a period,
/// and at least 5 minutes. Less than that, the instance waits for the clock to reach it.
fn clock_back_margin(declared: &Declared, now: DateTime<Utc>) -> chrono::Duration {
    let period = declared
        .when
        .interval_after(now)
        .unwrap_or_default()
        .max(Duration::from_secs(300));
    chrono::Duration::from_std(period).unwrap_or(chrono::Duration::MAX)
}

/// The next round of `declared` by its row: the time after the start, or at once when the
/// clock went back past the mark (the round then moves the mark back to now).
fn next_round(declared: &Declared, row: &ViewRow, now: DateTime<Utc>) -> Next {
    if row.through - now > clock_back_margin(declared, now) {
        return Next::Now(row.through + chrono::Duration::milliseconds(1));
    }
    let start = start_of(declared, &row.definition, row.defined_at, row.through, now);
    match declared.when.next_after(start) {
        Some(due) if due <= now => Next::Now(due),
        Some(due) => Next::At(due),
        None => Next::Never,
    }
}

/// A schedule whose rounds fail, and when it tries again.
struct Failing {
    count: u32,
    retry_at: Instant,
    warned_at: Instant,
}

/// The scheduler of one process.
pub(crate) struct Scheduler {
    jobs: Jobs,
    db: DatabaseConnection,
    declarations: Arc<Declarations>,
    failing: Mutex<HashMap<String, Failing>>,
    /// The schedules whose registration found the row held: the next turn tries again.
    unregistered: Mutex<Vec<String>>,
}

/// Where a round starts: the mark, or later. With the row's definition, a definition written at
/// the boot (`defined_at`) does not run the times before it, but the last minute's do. With
/// another definition (the old binary of a rolling deploy), only what fell due in the last minute:
/// it never undoes the change.
pub(crate) fn start_of(
    declared: &Declared,
    definition: &str,
    defined_at: DateTime<Utc>,
    through: DateTime<Utc>,
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    let grace = chrono::Duration::from_std(GRACE).expect("60s");
    if definition == declared.definition {
        through.max(defined_at - grace)
    } else {
        through.max(now - grace)
    }
}

impl Scheduler {
    pub(crate) fn new(jobs: Jobs, db: DatabaseConnection, declarations: Arc<Declarations>) -> Self {
        Self {
            jobs,
            db,
            declarations,
            failing: Mutex::new(HashMap::new()),
            unregistered: Mutex::new(Vec::new()),
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn declarations(&self) -> &Declarations {
        &self.declarations
    }

    /// Register `list` at the database's time: a new row starts from now, a row there gets the
    /// binary's args, policies and definition. The names whose row another transaction held,
    /// which were not waited for.
    pub(crate) async fn register(&self, list: &[&Declared]) -> Result<Vec<String>, DbErr> {
        let db = &self.db;
        let now = dispatch!(db, now(db, self.jobs.now()))?;
        let mut held = Vec::new();
        for declared in list.iter().copied() {
            let before = dispatch!(db, definition_of(db, &declared.name))?;
            let register = Register {
                name: declared.name.clone(),
                job: declared.job.to_string(),
                args: declared.args.clone(),
                definition: declared.definition.clone(),
                on_missed: declared.missed.as_text(),
                on_overlap: declared.overlap.as_text().to_string(),
                next_at: declared.when.next_after(now).unwrap_or(now),
            };
            if !dispatch!(db, upsert(db, &register, now))? {
                held.push(declared.name.clone());
                continue;
            }
            if let Some(before) = before
                && before != declared.definition
            {
                tracing::event!(
                    target: TARGET,
                    tracing::Level::INFO,
                    schedule.name = %declared.name,
                    "schedule `{}` changed: {before} → {}",
                    declared.name,
                    declared.definition
                );
            }
        }
        Ok(held)
    }

    /// Register `list`, and keep the held ones for the next turn.
    async fn register_or_later(&self, list: &[&Declared]) -> Result<(), DbErr> {
        let held = self.register(list).await?;
        let mut unregistered = self.unregistered.lock().unwrap_or_else(|p| p.into_inner());
        unregistered.retain(|name| !list.iter().any(|declared| &declared.name == name));
        unregistered.extend(held);
        Ok(())
    }

    /// One round of `declared` for its time `due`, in a transaction.
    pub(crate) async fn round(
        &self,
        declared: &Declared,
        due: DateTime<Utc>,
    ) -> Result<Round, QueueError> {
        let tx = self.db.begin().await?;
        match self.round_in(&tx, declared, due).await {
            Ok((round @ Round::Done(_), fired)) => {
                tx.commit().await?;
                if let (Round::Done(report), Some(fired)) = (&round, fired) {
                    log_round(declared, &fired.locked, report, due, fired.latest);
                }
                Ok(round)
            }
            Ok((round, _)) => {
                tx.rollback().await?;
                Ok(round)
            }
            Err(error) => {
                // Waited for, not left to the drop: `failed` writes the row this one still locks.
                if let Err(rollback) = tx.rollback().await {
                    tracing::debug!(
                        target: TARGET,
                        "schedule `{}`: the rollback of a failed round failed: {rollback}",
                        declared.name
                    );
                }
                Err(error)
            }
        }
    }

    /// [`round`](Self::round) in its transaction: `Done` is to commit, the others to roll back.
    async fn round_in(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        declared: &Declared,
        due: DateTime<Utc>,
    ) -> Result<(Round, Option<Fired>), QueueError> {
        let locked = dispatch!(tx, lock(tx, &declared.name, due, self.jobs.now()))?;
        let Some(locked) = locked else {
            return Ok((Round::Taken, None));
        };
        let now = locked.now;
        let mut report = Report {
            name: declared.name.clone(),
            ..Report::default()
        };
        let next_at = declared.when.next_after(now).unwrap_or(now);

        // The clock went back: the times between now and the mark have not happened.
        if locked.through - now > clock_back_margin(declared, now) {
            let ahead = (locked.through - now).to_std().unwrap_or_default();
            tracing::event!(
                target: TARGET,
                tracing::Level::WARN,
                schedule.name = %declared.name,
                "schedule `{}`: the clock went back {} (rwfw_schedules is ahead of now); \
                 starting again from now",
                declared.name,
                crate::jobs::human(ahead)
            );
            let finish = Finish {
                name: declared.name.clone(),
                read_through: locked.through,
                now,
                reset: true,
                next_at,
                last_at: None,
                last_job_id: None,
                outcome: None,
                new_at: None,
                missed: 0,
                skipped: 0,
                streak: locked.streak,
            };
            write_round(tx, &finish).await?;
            report.clock_back = true;
            return Ok((Round::Done(report), None));
        }

        let start = start_of(
            declared,
            &locked.definition,
            locked.defined_at,
            locked.through,
            now,
        );
        let keep = match declared.missed {
            Missed::All { max } => max as usize,
            _ => 1,
        };
        let occurrences = declared.when.between(start, now, MAX_COUNT, keep);
        let Some(latest) = occurrences.latest() else {
            // The estimate of the database's clock ran ahead of it.
            return Ok((Round::Early, None));
        };
        let grace = chrono::Duration::from_std(GRACE).expect("60s");
        let to_fire: Vec<DateTime<Utc>> = match declared.missed {
            Missed::Skip if now - latest > grace => Vec::new(),
            Missed::All { .. } => occurrences.times.clone(),
            _ => vec![latest],
        };
        report.missed = occurrences.count.saturating_sub(to_fire.len() as u64);
        report.more = occurrences.more;

        let mut outcome: &'static str = "missed";
        let mut last_at = None;
        let mut last_job_id = None;
        let mut new_at = None;
        let mut skipped = 0;
        let mut fire = !to_fire.is_empty();
        if fire
            && declared.overlap == Overlap::Skip
            && let Some(previous) = locked.last_job_id
            && let Some((state, retry_wait)) = dispatch!(tx, job_state(tx, previous, declared.job))?
        {
            match state.as_str() {
                // It failed and waits for its next attempt: the schedule's time runs it now. A
                // snooze or a job whose code may still run is waited for, as one that runs.
                "scheduled" if retry_wait => {
                    if let Some(queue) = dispatch!(tx, advance(tx, previous, latest, now))? {
                        self.jobs.wake(tx, [queue.as_str()]).await?;
                        outcome = "advanced";
                        last_at = Some(latest);
                        report.advanced = Some(JobId(previous));
                        fire = false;
                    }
                }
                "scheduled" | "available" | "running" => {
                    outcome = "overlap";
                    skipped = 1;
                    report.skipped = Some(JobId(previous));
                    fire = false;
                }
                _ => {}
            }
        }
        if fire {
            for at in &to_fire {
                let mut enqueue = Enqueue::with(());
                enqueue.schedule = Some(declared.name.clone());
                enqueue.scheduled_for = Some(*at);
                // One job per schedule at most is waiting: not the runaway the brake stops.
                enqueue.brake = declared.overlap == Overlap::Allow;
                let prepared =
                    self.jobs
                        .prepare_named(None, declared.job, declared.args.clone(), &enqueue)?;
                let enqueued = self.jobs.enqueue_prepared(tx, &prepared).await?;
                last_at = Some(*at);
                match enqueued {
                    Enqueued::New(id) => {
                        outcome = "enqueued";
                        last_job_id = Some(id.0);
                        new_at = Some(now);
                    }
                    Enqueued::Duplicate(id) => {
                        outcome = "duplicate";
                        // A job a handler enqueued does not hold the schedule.
                        let schedule = dispatch!(tx, job_schedule(tx, id.0))?.flatten();
                        if schedule.as_deref() == Some(declared.name.as_str()) {
                            last_job_id = Some(id.0);
                        }
                    }
                    Enqueued::Merged(id) => {
                        outcome = "merged";
                        last_job_id = Some(id.0);
                    }
                    Enqueued::Throttled { .. } => outcome = "throttled",
                    Enqueued::HeldByDead { .. } => outcome = "held_by_dead",
                }
                report.fired.push((*at, enqueued));
            }
        }
        let streak = if new_at.is_some() {
            0
        } else {
            locked.streak + 1
        };
        let finish = Finish {
            name: declared.name.clone(),
            read_through: locked.through,
            now,
            reset: false,
            next_at,
            last_at,
            last_job_id,
            outcome: Some(outcome),
            new_at,
            missed: report.missed as i64,
            skipped,
            streak,
        };
        write_round(tx, &finish).await?;
        report.outcome = Some(outcome);
        Ok((Round::Done(report), Some(Fired { locked, latest })))
    }

    /// Register the schedules, then a round of each one that is due, once: the harness's
    /// `run_due()`. Nothing is skipped for a backoff; a round that fails is recorded as the
    /// loop records it, and its report carries the error.
    #[cfg(feature = "testing")]
    pub(crate) async fn run_due(&self) -> Result<Vec<Report>, QueueError> {
        let declarations = self.declarations.clone();
        self.register(&declarations.all()).await?;
        let db = &self.db;
        let active = declarations.active();
        let names: Vec<String> = active.iter().map(|d| d.name.clone()).collect();
        let now = dispatch!(db, now(db, self.jobs.now()))?;
        let view = dispatch!(db, view(db, &names))?;
        let mut reports = Vec::new();
        for declared in active {
            let Some(row) = view.iter().find(|row| row.name == declared.name) else {
                continue;
            };
            if row.paused {
                continue;
            }
            let Next::Now(due) = next_round(declared, row, now) else {
                continue;
            };
            match self.round(declared, due).await {
                Ok(Round::Done(report)) => {
                    self.succeeded(&declared.name);
                    reports.push(report);
                }
                Ok(Round::Taken | Round::Early) => {}
                Err(error) => {
                    self.failed(declared, due, &error).await;
                    reports.push(Report {
                        name: declared.name.clone(),
                        error: Some(error.to_string()),
                        ..Report::default()
                    });
                }
            }
        }
        Ok(reports)
    }

    /// The loop of the worker: until `stop`, each schedule's round at its time. An error of the
    /// database that ends the worker comes back; the others back off per schedule.
    pub(crate) async fn run(self: Arc<Self>, mut stop: watch::Receiver<bool>) -> Result<(), DbErr> {
        let declarations = self.declarations.clone();
        let active = declarations.active().len();
        if declarations.list.is_empty() {
            return Ok(());
        }
        self.jobs
            .health()
            .set_scheduler(crate::jobs::SchedulerHealth::Running);
        let disabled = declarations
            .list
            .iter()
            .filter(|declared| declared.disabled)
            .count();
        let off = declarations
            .list
            .iter()
            .filter(|declared| declared.off && !declared.disabled)
            .count();
        let mut idle = Vec::new();
        if disabled > 0 {
            idle.push(format!("{disabled} disabled by schedule.disabled"));
        }
        if off > 0 {
            idle.push(format!("{off} off by their job's `when`"));
        }
        tracing::info!(
            target: TARGET,
            "scheduler started: {} schedule{}{}, tzdata {}",
            active,
            if active == 1 { "" } else { "s" },
            if idle.is_empty() {
                String::new()
            } else {
                format!(" ({})", idle.join(", "))
            },
            super::when::tzdata_version()
        );
        let mut failures = 0u32;
        loop {
            match self.register_or_later(&declarations.all()).await {
                Ok(()) => break,
                Err(error) if is_fatal(&error) => return Err(error),
                Err(error) => {
                    failures += 1;
                    let wait = backoff(failures);
                    if failures == 1 {
                        tracing::warn!(
                            target: TARGET,
                            "the scheduler could not register its schedules: {error}; trying \
                             again in {}",
                            crate::jobs::human(wait)
                        );
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = stop.changed() => return Ok(()),
                    }
                }
            }
        }
        let mut seen = Instant::now();
        let mut turn_failures = 0u32;
        loop {
            if *stop.borrow() {
                break;
            }
            let wait = match self.turn(&stop).await {
                Ok(wait) => {
                    if turn_failures > 0 {
                        tracing::info!(target: TARGET, "the scheduler reads its rows again");
                    }
                    turn_failures = 0;
                    wait
                }
                Err(error) if is_fatal(&error) => return Err(error),
                Err(error) => {
                    turn_failures += 1;
                    let wait = backoff(turn_failures);
                    if turn_failures == 1 {
                        tracing::warn!(
                            target: TARGET,
                            "the scheduler could not read its rows: {error}; trying again in {}",
                            crate::jobs::human(wait)
                        );
                    }
                    wait
                }
            };
            if seen.elapsed() >= SEEN_EVERY {
                match self.register_or_later(&declarations.all()).await {
                    Ok(()) => seen = Instant::now(),
                    Err(error) if is_fatal(&error) => return Err(error),
                    Err(error) => {
                        tracing::debug!(target: TARGET, "the scheduler's seen_at failed: {error}")
                    }
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = stop.changed() => break,
            }
        }
        self.jobs
            .health()
            .set_scheduler(crate::jobs::SchedulerHealth::Off);
        Ok(())
    }

    /// One turn of the loop: the rounds that are due, and how long to sleep.
    async fn turn(&self, stop: &watch::Receiver<bool>) -> Result<Duration, DbErr> {
        let declarations = self.declarations.clone();
        let db = &self.db;
        let active = declarations.active();
        let names: Vec<String> = active.iter().map(|d| d.name.clone()).collect();
        if names.is_empty() {
            return Ok(MAX_WAIT);
        }
        let retry = self
            .unregistered
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if !retry.is_empty() {
            let list: Vec<&Declared> = declarations
                .all()
                .into_iter()
                .filter(|declared| retry.contains(&declared.name))
                .collect();
            self.register_or_later(&list).await?;
        }
        let view = dispatch!(db, view(db, &names))?;
        let mut now = dispatch!(db, now(db, self.jobs.now()))?;
        let mut wait = MAX_WAIT;
        let present: HashSet<&str> = view.iter().map(|row| row.name.as_str()).collect();
        let missing: Vec<&Declared> = active
            .iter()
            .filter(|declared| !present.contains(declared.name.as_str()))
            .copied()
            .collect();
        if !missing.is_empty() {
            self.register_or_later(&missing).await?;
            for declared in &missing {
                tracing::event!(
                    target: TARGET,
                    tracing::Level::INFO,
                    schedule.name = %declared.name,
                    "schedule `{}` was missing from rwfw_schedules; registered again from now",
                    declared.name
                );
            }
            wait = Duration::ZERO;
        }
        for declared in active {
            if *stop.borrow() {
                break;
            }
            let Some(row) = view.iter().find(|row| row.name == declared.name) else {
                continue;
            };
            if row.paused {
                continue;
            }
            if let Some(retry_in) = self.backing_off(&declared.name) {
                wait = wait.min(retry_in);
                continue;
            }
            let due = match next_round(declared, row, now) {
                Next::Now(due) => due,
                Next::At(due) => {
                    wait = wait.min((due - now).to_std().unwrap_or_default());
                    continue;
                }
                Next::Never => continue,
            };
            match self.round(declared, due).await {
                Ok(Round::Done(_)) => {
                    self.succeeded(&declared.name);
                    wait = Duration::ZERO;
                }
                Ok(Round::Taken) => {
                    // Another instance is in the middle of it: look again soon.
                    let period = declared.when.interval_after(due).unwrap_or(MAX_WAIT);
                    wait = wait.min(period.min(Duration::from_secs(1)));
                }
                Ok(Round::Early) => wait = wait.min(Duration::from_millis(100)),
                Err(QueueError::Database(error)) if is_fatal(&error) => return Err(error),
                Err(error) => {
                    let retry_in = self.failed(declared, due, &error).await;
                    wait = wait.min(retry_in);
                }
            }
            now = dispatch!(db, now(db, self.jobs.now()))?;
        }
        Ok((wait + AFTER_DUE).min(MAX_WAIT))
    }

    /// How long a failing schedule still waits, if it does.
    fn backing_off(&self, name: &str) -> Option<Duration> {
        let failing = self.failing.lock().unwrap_or_else(|p| p.into_inner());
        let entry = failing.get(name)?;
        let now = Instant::now();
        (entry.retry_at > now).then(|| entry.retry_at - now)
    }

    fn succeeded(&self, name: &str) {
        let mut failing = self.failing.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = failing.remove(name) {
            tracing::event!(
                target: TARGET,
                tracing::Level::INFO,
                schedule.name = %name,
                "schedule `{name}` runs again after {} failed round{}",
                entry.count,
                if entry.count == 1 { "" } else { "s" }
            );
        }
        if failing.is_empty() {
            self.jobs
                .health()
                .set_scheduler(crate::jobs::SchedulerHealth::Running);
        }
    }

    /// A round that failed: the row records it, and the schedule backs off.
    async fn failed(
        &self,
        declared: &Declared,
        due: DateTime<Utc>,
        error: &QueueError,
    ) -> Duration {
        let now = Instant::now();
        let (count, warn) = {
            let mut failing = self.failing.lock().unwrap_or_else(|p| p.into_inner());
            let entry = failing.entry(declared.name.clone()).or_insert(Failing {
                count: 0,
                retry_at: now,
                warned_at: now - WARN_EVERY,
            });
            entry.count += 1;
            entry.retry_at = now + backoff(entry.count);
            let warn = now - entry.warned_at >= WARN_EVERY;
            if warn {
                entry.warned_at = now;
            }
            (entry.count, warn)
        };
        self.jobs
            .health()
            .set_scheduler(crate::jobs::SchedulerHealth::Failing);
        let wait = backoff(count);
        if warn {
            match error {
                QueueError::Backlog { .. } => tracing::event!(
                    target: TARGET,
                    tracing::Level::WARN,
                    schedule.name = %declared.name,
                    "schedule `{}` could not enqueue for {}: {error}; trying again in {}",
                    declared.name,
                    declared.when.local(due),
                    crate::jobs::human(wait)
                ),
                _ => tracing::event!(
                    target: TARGET,
                    tracing::Level::WARN,
                    schedule.name = %declared.name,
                    "schedule `{}` round failed: {error}; trying again in {}",
                    declared.name,
                    crate::jobs::human(wait)
                ),
            }
        }
        let db = &self.db;
        let at = self.jobs.clock().now();
        let text = error.to_string();
        let why = match dispatch!(db, fail(db, &declared.name, &text, at)) {
            Ok(0) => "another transaction holds its row, or it is gone".to_string(),
            Ok(_) => return wait,
            Err(error) => error.to_string(),
        };
        if warn {
            tracing::event!(
                target: TARGET,
                tracing::Level::WARN,
                schedule.name = %declared.name,
                "schedule `{}`: the failed round is not on its row (`failed_at`, `last_error`): {why}",
                declared.name
            );
        }
        wait
    }

    /// Whether some schedule's last round failed in this process.
    #[allow(dead_code)]
    pub(crate) fn is_failing(&self) -> bool {
        !self
            .failing
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
    }
}

/// Write the round, fenced by the mark it read.
async fn write_round(tx: &sea_orm::DatabaseTransaction, finish: &Finish) -> Result<(), QueueError> {
    if dispatch!(tx, finish(tx, finish))? == 0 {
        return Err(QueueError::Database(DbErr::Custom(format!(
            "the mark of schedule `{}` moved during its round",
            finish.name
        ))));
    }
    Ok(())
}

/// Enqueue a schedule's job now, by the row's job and args: `schedule:run` and the harness's
/// `fire`. It locks the row first, in the order a round takes, ignores the overlap but not the
/// type's unique, and leaves the mark alone.
pub(crate) async fn run_now(
    jobs: &Jobs,
    db: &DatabaseConnection,
    name: &str,
) -> anyhow::Result<Enqueued> {
    let tx = db.begin().await?;
    let Some((job, args)) = dispatch!(&tx, lock_for_run(&tx, name))? else {
        tx.rollback().await?;
        anyhow::bail!("no schedule `{name}`; `rwfw schedule list` shows them");
    };
    let now = dispatch!(&tx, now(&tx, jobs.now()))?;
    let mut enqueue = Enqueue::with(());
    enqueue.schedule = Some(name.to_string());
    enqueue.scheduled_for = Some(now);
    let prepared = jobs.prepare_named(None, &job, args, &enqueue)?;
    let enqueued = jobs.enqueue_prepared(&tx, &prepared).await?;
    let id = match enqueued {
        Enqueued::New(id) | Enqueued::Merged(id) => Some(id.0),
        Enqueued::Duplicate(id) => {
            let schedule = dispatch!(&tx, job_schedule(&tx, id.0))?.flatten();
            (schedule.as_deref() == Some(name)).then_some(id.0)
        }
        _ => None,
    };
    dispatch!(&tx, mark_run(&tx, name, id, now))?;
    tx.commit().await?;
    tracing::event!(target: TARGET, tracing::Level::INFO, schedule.name = %name, "schedule `{name}` ran by hand: {enqueued:?}");
    Ok(enqueued)
}

/// 1, 2, 4… up to 60s.
pub(crate) fn backoff(failures: u32) -> Duration {
    let seconds = 1u64 << failures.saturating_sub(1).min(6);
    Duration::from_secs(seconds).min(MAX_BACKOFF)
}

fn is_fatal(error: &DbErr) -> bool {
    crate::jobs::driver::is_database_gone(error) || crate::jobs::driver::is_pool_closed(error)
}

/// The round's log: the first of a run of skips, advances or holds at `info`, the rest at
/// `debug`.
fn log_round(
    declared: &Declared,
    locked: &Locked,
    report: &Report,
    due: DateTime<Utc>,
    latest: DateTime<Utc>,
) {
    let name = &declared.name;
    let now = locked.now;
    let outcome = report.outcome.unwrap_or("missed");
    let late_ms = (now - latest).num_milliseconds();
    let previous = locked.last_outcome.as_deref();
    let grace = chrono::Duration::from_std(GRACE).expect("60s");
    if report.missed > 0 {
        let count = format!("{}{}", report.missed, if report.more { "+" } else { "" });
        let plural = if report.missed == 1 { "" } else { "s" };
        if now - due > grace {
            let then = if report.fired.is_empty() && report.advanced.is_none() {
                "running none (missed Skip)".to_string()
            } else {
                format!("running the one for {}", declared.when.local(latest))
            };
            tracing::event!(
                target: TARGET,
                tracing::Level::INFO,
                schedule.name = %name,
                schedule.at = %latest,
                schedule.outcome = outcome,
                schedule.missed = report.missed,
                "schedule `{name}` missed {count} run{plural} (since {}{}); {then}",
                declared.when.local(due),
                declared
                    .when
                    .zone()
                    .map(|zone| format!(" {zone}"))
                    .unwrap_or_default(),
            );
        } else {
            tracing::event!(
                target: TARGET,
                tracing::Level::DEBUG,
                schedule.name = %name,
                schedule.missed = report.missed,
                "schedule `{name}` was {late_ms}ms late and joined {count} run{plural}"
            );
        }
    }
    match outcome {
        "overlap" => {
            let job = report.skipped.map(|id| id.0).unwrap_or_default();
            if previous != Some("overlap") {
                tracing::event!(
                    target: TARGET,
                    tracing::Level::INFO,
                    schedule.name = %name,
                    schedule.at = %latest,
                    schedule.outcome = outcome,
                    "schedule `{name}` skipped {}: job #{job} still waits or runs; the next run \
                     waits for it",
                    declared.when.local(latest)
                );
            } else {
                tracing::event!(target: TARGET, tracing::Level::DEBUG, schedule.name = %name, "schedule `{name}` skipped again: job #{job}");
            }
        }
        "advanced" => {
            let job = report.advanced.map(|id| id.0).unwrap_or_default();
            if previous != Some("advanced") {
                tracing::event!(
                    target: TARGET,
                    tracing::Level::INFO,
                    schedule.name = %name,
                    schedule.at = %latest,
                    schedule.outcome = outcome,
                    "schedule `{name}`: job #{job} failed and waited for its next attempt; \
                     running it now for {}",
                    declared.when.local(latest)
                );
            } else {
                tracing::event!(target: TARGET, tracing::Level::DEBUG, schedule.name = %name, "schedule `{name}` ran job #{job} again");
            }
        }
        "held_by_dead" => {
            if previous != Some("held_by_dead")
                && let Some((_, Enqueued::HeldByDead { dead, until })) = report.fired.last()
            {
                tracing::event!(
                    target: TARGET,
                    tracing::Level::INFO,
                    schedule.name = %name,
                    schedule.outcome = outcome,
                    "schedule `{name}`: its job is held by dead job #{dead} until {} (after_dead)",
                    declared.when.local(*until)
                );
            }
        }
        _ => {
            if matches!(previous, Some("overlap") | Some("advanced")) && outcome == "enqueued" {
                tracing::event!(
                    target: TARGET,
                    tracing::Level::INFO,
                    schedule.name = %name,
                    schedule.outcome = outcome,
                    "schedule `{name}` runs again: its previous job finished; {} run{} were \
                     skipped",
                    locked.streak,
                    if locked.streak == 1 { "" } else { "s" }
                );
            }
            tracing::event!(
                target: TARGET,
                tracing::Level::DEBUG,
                schedule.name = %name,
                schedule.at = %latest,
                schedule.outcome = outcome,
                schedule.late_ms = late_ms,
                schedule.missed = report.missed,
                "schedule fired"
            );
        }
    }
}
