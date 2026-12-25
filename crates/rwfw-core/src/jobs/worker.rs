//! The worker: one supervisor per process, a loop per queue, the heartbeat with the auto-fence,
//! the reaper and the maintenance. [`Worker::start`] makes it; the [`WorkerHandle`] stops it.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use super::context::CancelReason;
use super::driver::{self, dispatch};
use super::enqueue::WorkerHealth;
use super::run::{Runner, Settled};
use super::{CHANNEL, JobId, Jobs, TARGET, human, random_unit};
use crate::app::AppState;
use crate::bus::{Delivery, Message};

/// Starts the worker of this process.
pub struct Worker;

/// What `Worker::start_with` starts besides the queues.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Start {
    pub(crate) scheduler: bool,
}

/// A running worker. Dropping it stops the worker without giving its jobs back: their leases
/// lapse and the reaper takes them. [`shutdown`](Self::shutdown) gives them back.
#[must_use = "dropping the WorkerHandle stops the worker"]
pub struct WorkerHandle {
    supervisor: Option<Arc<Supervisor>>,
}

/// The jobs a shutdown gave back to the queue.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Released {
    pub ids: Vec<JobId>,
}

impl Released {
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

impl Worker {
    /// Start the worker: it checks the table and that no other app or environment works its
    /// queues in this database, makes its pools, runs the app's `on_worker` hooks in tasks of
    /// their own, and serves every queue a registered job names (and those of `jobs.queues`),
    /// less the ones at 0. It does not read the role: the caller decides.
    pub async fn start(state: AppState) -> anyhow::Result<WorkerHandle> {
        Self::start_with(state, Start { scheduler: true }).await
    }

    /// `start`, with the choice of the scheduler: the harness's `start_worker()` runs without
    /// it, since the test's clock does not move tokio's timers.
    pub(crate) async fn start_with(state: AppState, start: Start) -> anyhow::Result<WorkerHandle> {
        let jobs = state.jobs.clone();
        let registry = jobs.registry().clone();
        // The storage's maintenance runs in the worker, with no job of the app.
        if registry.is_empty() && !state.storage.is_configured() {
            return Ok(WorkerHandle { supervisor: None });
        }
        let config = jobs.config().clone();
        let db = state.db.clone();
        let present = dispatch!(&db, table_exists(&db)).map_err(anyhow::Error::from)?;
        if !present {
            anyhow::bail!("the rwfw_jobs table is missing: run the app's `migrate` command");
        }
        if !dispatch!(&db, schedules_exist(&db)).map_err(anyhow::Error::from)? {
            anyhow::bail!(
                "the rwfw_schedules table is missing (rwfw_jobs is older than this rwfw): run \
                 the app's `migrate` command"
            );
        }
        if !dispatch!(&db, batches_exist(&db)).map_err(anyhow::Error::from)? {
            anyhow::bail!(
                "the rwfw_job_batches table or the chain columns of rwfw_jobs are missing \
                 (rwfw_jobs is older than this rwfw): run the app's `migrate` command"
            );
        }
        let queues = registry.worked_queues(&config);
        for queue in registry.unused_listed_queues(&config) {
            tracing::warn!(
                target: TARGET,
                "jobs.queues lists `{queue}`, but no registered job uses it"
            );
        }
        let by = format!(
            "{}/{}",
            app_name(config.app_name.as_deref()),
            state.config.env()
        );
        let worker_id = worker_id();
        let backend = db.get_database_backend();
        // The scheduler: never in the web role, off with `schedule.enabled: false`, and only
        // with schedules declared.
        let declarations = jobs.schedules();
        let scheduler = start.scheduler
            && state.role() != crate::config::Role::Web
            && declarations.config.enabled
            && !declarations.list.is_empty();
        let (control, jobs_pool, heartbeat_options) = match backend {
            #[cfg(feature = "postgres")]
            DatabaseBackend::Postgres => {
                let slots: u32 = queues.values().sum();
                // A third connection for the scheduler, so a round does not hold up a claim.
                let size = if scheduler { 3 } else { 2 };
                let control = pools::make(&db, "rwfw_jobs", size, Duration::from_secs(8));
                // The pool behind `ctx.db()` is the app's work: it keeps the app's limit.
                let jobs_pool = pools::make_limited(
                    &db,
                    "rwfw_jobs_run",
                    slots.max(1),
                    Duration::from_secs(30),
                    state.config.database()?.statement_timeout_ms,
                );
                (
                    control,
                    Some(jobs_pool),
                    Some(pools::options(&db, "rwfw_jobs_heartbeat")),
                )
            }
            _ => (db.clone(), None, None),
        };
        let names: Vec<String> = queues.keys().cloned().collect();
        dispatch!(&control, ensure_queues(&control, &names)).map_err(anyhow::Error::from)?;
        let now = jobs.now();
        let others = dispatch!(&control, served_by_others(&control, &names, &by, now))
            .map_err(anyhow::Error::from)?;
        if let Some((queue, other)) = others.first() {
            anyhow::bail!(
                "another app or environment works queue `{queue}` in this database ({other}); \
                 give each its own database"
            );
        }
        let wakes: HashMap<String, Arc<QueueWake>> = queues
            .keys()
            .map(|queue| (queue.clone(), Arc::new(QueueWake::default())))
            .collect();
        let mut runner = Runner::new(state.clone(), control.clone(), jobs_pool, worker_id.clone());
        let scheduled = wakes.clone();
        runner.on_scheduled = Some(Arc::new(move |queue: &str, after: Duration| {
            if let Some(wake) = scheduled.get(queue) {
                wake.at(Instant::now() + after);
            }
        }));
        let (stop, _) = watch::channel(false);
        let (halt, _) = watch::channel(false);
        let supervisor = Arc::new(Supervisor {
            state: state.clone(),
            jobs: jobs.clone(),
            runner: Arc::new(runner),
            control,
            queues,
            names: registry.runnable_names(),
            wakes,
            by,
            stop,
            halt,
            tasks: Mutex::new(Vec::new()),
            attempts: Mutex::new(JoinSet::new()),
            inflight: Arc::new(Inflight::default()),
            heartbeat: Mutex::new(None),
        });
        supervisor.start(heartbeat_options);
        if scheduler {
            let scheduler = Arc::new(crate::schedule::scheduler::Scheduler::new(
                jobs.clone(),
                supervisor.control.clone(),
                declarations,
            ));
            let stop = supervisor.stop.subscribe();
            let watcher = supervisor.clone();
            let task = supervisor.spawn(async move {
                if let Err(error) = scheduler.run(stop).await {
                    watcher.stop_on(&error);
                }
            });
            supervisor
                .tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(task);
        }
        jobs.health().set(WorkerHealth::RUNNING);
        let listed: Vec<String> = supervisor
            .queues
            .iter()
            .map(|(queue, slots)| format!("{queue} ({slots})"))
            .collect();
        tracing::info!(
            target: TARGET,
            worker = %worker_id,
            role = %state.role(),
            "worker started: {}",
            listed.join(", ")
        );
        for hook in state.worker_hooks() {
            let hook = hook.clone();
            let state = state.clone();
            let clock = state.clock.clone();
            tokio::spawn(clock.scope(async move {
                if let Err(error) = hook(state).await {
                    tracing::error!(target: TARGET, "on_worker failed: {error:#}");
                }
            }));
        }
        Ok(WorkerHandle {
            supervisor: Some(supervisor),
        })
    }
}

impl WorkerHandle {
    /// Stop: no more claims, the stop signal (`Shutdown`) to every job, a wait of up to
    /// `deadline`, then the abort of what is left, given back to the queue without spending an
    /// attempt.
    pub async fn shutdown(mut self, deadline: Duration) -> Released {
        let Some(supervisor) = self.supervisor.take() else {
            return Released::default();
        };
        supervisor.jobs.health().set(WorkerHealth::DRAINING);
        supervisor.stop.send_replace(true);
        supervisor.runner.live.fire_all(CancelReason::Shutdown);
        let _ = tokio::time::timeout(deadline, supervisor.inflight.idle()).await;
        supervisor.runner.deadline.send_replace(true);
        let _ = tokio::time::timeout(Duration::from_secs(5), supervisor.inflight.idle()).await;
        supervisor.halt();
        let ids = std::mem::take(
            &mut *supervisor
                .runner
                .released
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        if !ids.is_empty() {
            tracing::info!(
                target: TARGET,
                "{} jobs given back to the queue at the shutdown",
                ids.len()
            );
        }
        Released {
            ids: ids.into_iter().map(JobId).collect(),
        }
    }

    /// What cuts a [`shutdown`](Self::shutdown)'s wait short, for a second signal.
    pub(crate) fn hurry(&self) -> Hurry {
        Hurry(self.supervisor.clone())
    }

    /// True when no job runs.
    pub fn is_idle(&self) -> bool {
        self.supervisor
            .as_ref()
            .is_none_or(|supervisor| supervisor.inflight.count() == 0)
    }

    /// The worker has no queue to serve: the binary registers no job.
    pub fn is_off(&self) -> bool {
        self.supervisor.is_none()
    }
}

/// Cuts a shutdown's wait short: the jobs that still run are aborted and given back now.
pub(crate) struct Hurry(Option<Arc<Supervisor>>);

impl Hurry {
    pub(crate) fn now(&self) {
        if let Some(supervisor) = &self.0 {
            supervisor.stop.send_replace(true);
            supervisor.runner.live.fire_all(CancelReason::Shutdown);
            supervisor.runner.deadline.send_replace(true);
        }
    }

    /// Resolves once no job runs.
    pub(crate) async fn idle(&self) {
        if let Some(supervisor) = &self.0 {
            supervisor.inflight.idle().await;
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        if let Some(supervisor) = self.supervisor.take() {
            supervisor.halt();
        }
    }
}

/// The waking of one queue's loop: a notice, a slot freed, or a job due at a time it knows.
#[derive(Default)]
struct QueueWake {
    notify: Notify,
    next: Mutex<Option<Instant>>,
}

impl QueueWake {
    fn now(&self) {
        self.notify.notify_one();
    }

    fn at(&self, at: Instant) {
        let mut next = self
            .next
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *next = Some(next.map_or(at, |current| current.min(at)));
        drop(next);
        self.notify.notify_one();
    }

    fn take_next(&self) -> Option<Instant> {
        self.next
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

/// The attempts that run, to wait for them.
#[derive(Default)]
struct Inflight {
    count: AtomicUsize,
    done: Notify,
}

impl Inflight {
    fn count(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    fn add(&self) {
        self.count.fetch_add(1, Ordering::AcqRel);
    }

    fn finish(&self) {
        if self.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.done.notify_waiters();
        }
    }

    async fn idle(&self) {
        loop {
            let notified = self.done.notified();
            if self.count() == 0 {
                return;
            }
            notified.await;
        }
    }
}

struct Supervisor {
    state: AppState,
    jobs: Jobs,
    runner: Arc<Runner>,
    control: DatabaseConnection,
    /// The queues served, with their slots.
    queues: BTreeMap<String, u32>,
    /// The names this binary runs, for the claim.
    names: Vec<String>,
    wakes: HashMap<String, Arc<QueueWake>>,
    /// `{app}/{env}`, in `worked_by`.
    by: String,
    /// Step 1 of the shutdown: no more claims.
    stop: watch::Sender<bool>,
    /// Everything stops: the heartbeat, the reaper, the maintenance.
    halt: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    attempts: Mutex<JoinSet<()>>,
    inflight: Arc<Inflight>,
    heartbeat: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Supervisor {
    fn start(self: &Arc<Self>, heartbeat_options: Option<HeartbeatOptions>) {
        let mut tasks = Vec::new();
        for (queue, slots) in &self.queues {
            let supervisor = self.clone();
            let queue = queue.clone();
            let slots = *slots;
            tasks.push(self.spawn(async move { supervisor.queue_loop(queue, slots).await }));
        }
        let supervisor = self.clone();
        tasks.push(self.spawn(async move { supervisor.listen().await }));
        let supervisor = self.clone();
        tasks.push(self.spawn(async move { supervisor.reaper_loop().await }));
        let supervisor = self.clone();
        tasks.push(self.spawn(async move { supervisor.maintenance_loop().await }));
        match heartbeat_options {
            #[cfg(feature = "postgres")]
            Some(options) => {
                let supervisor = self.clone();
                let thread = std::thread::Builder::new()
                    .name("rwfw-jobs-heartbeat".into())
                    .spawn(move || pools::heartbeat_thread(supervisor, options));
                match thread {
                    Ok(thread) => {
                        *self
                            .heartbeat
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(thread);
                    }
                    Err(error) => {
                        tracing::error!(
                            target: TARGET,
                            "the heartbeat thread did not start: {error}; the heartbeat runs on \
                             the app's runtime"
                        );
                        let supervisor = self.clone();
                        let db = self.control.clone();
                        tasks.push(
                            self.spawn(async move { supervisor.heartbeat_loop(db, true).await }),
                        );
                    }
                }
            }
            _ => {
                let supervisor = self.clone();
                let db = self.control.clone();
                tasks.push(self.spawn(async move { supervisor.heartbeat_loop(db, false).await }));
            }
        }
        *self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = tasks;
    }

    /// A task within the app's clock.
    fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) -> JoinHandle<()> {
        tokio::spawn(self.state.clock.clone().scope(future))
    }

    /// Stop everything now: the attempts are aborted without an outcome.
    fn halt(&self) {
        self.stop.send_replace(true);
        self.halt.send_replace(true);
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
        {
            task.abort();
        }
        self.attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .abort_all();
        self.runner.live.abort_all();
        self.jobs.health().set(WorkerHealth::OFF);
        // The heartbeat thread sees the halt and ends on its own; nothing waits for it.
        drop(
            self.heartbeat
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
        );
    }

    /// The database is gone or the pool closed: the worker stops.
    fn is_fatal(error: &DbErr) -> bool {
        driver::is_database_gone(error) || driver::is_pool_closed(error)
    }

    fn stop_on(&self, error: &DbErr) {
        tracing::error!(target: TARGET, "the worker stops: {error}");
        self.halt();
    }

    fn wake(&self, queue: &str) {
        if let Some(wake) = self.wakes.get(queue) {
            wake.now();
        }
    }

    fn wake_all(&self) {
        for wake in self.wakes.values() {
            wake.now();
        }
    }

    async fn queue_loop(self: Arc<Self>, queue: String, slots: u32) {
        let semaphore = Arc::new(Semaphore::new(slots as usize));
        let wake = self.wakes[&queue].clone();
        let mut stop = self.stop.subscribe();
        let mut failures: u32 = 0;
        while !*stop.borrow() {
            match self.claim_round(&queue, &semaphore, &wake).await {
                Ok(full) => {
                    if failures > 0 {
                        failures = 0;
                        self.jobs.health().set(WorkerHealth::RUNNING);
                    }
                    if full {
                        // Every slot is busy: try again when one frees.
                        tokio::select! {
                            _ = wake.notify.notified() => {}
                            _ = stop.changed() => {}
                        }
                        continue;
                    }
                }
                Err(error) if Self::is_fatal(&error) => {
                    self.stop_on(&error);
                    return;
                }
                Err(error) => {
                    failures += 1;
                    let wait = restart_wait(failures);
                    self.jobs.health().set(WorkerHealth::RESTARTING);
                    tracing::warn!(
                        target: TARGET,
                        "queue `{queue}`: {error}; trying again in {}",
                        human(wait)
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = stop.changed() => {}
                    }
                    continue;
                }
            }
            let wait = self.next_wait(&wake).await;
            tokio::select! {
                _ = wake.notify.notified() => {}
                _ = tokio::time::sleep(wait) => {}
                _ = stop.changed() => {}
            }
        }
    }

    /// The stager, then a claim of the free slots. True when the claim filled them.
    async fn claim_round(
        &self,
        queue: &str,
        semaphore: &Arc<Semaphore>,
        wake: &Arc<QueueWake>,
    ) -> Result<bool, DbErr> {
        let control = &self.control;
        let now = self.jobs.now();
        let mut promoted = dispatch!(control, stage(control, now))?;
        promoted.sort();
        promoted.dedup();
        for other in &promoted {
            if other != queue {
                self.wake(other);
            }
            if let Err(error) = self.state.bus.publish(Message::new(CHANNEL, other)).await {
                tracing::debug!(target: TARGET, "the notice of queue `{other}` failed: {error}");
            }
        }
        let free = semaphore.available_permits();
        if free == 0 {
            return Ok(true);
        }
        let config = self.jobs.config();
        let claimed = dispatch!(
            control,
            claim(
                control,
                queue,
                &self.names,
                free as u32,
                &self.runner.worker_id,
                config.lease_secs as f64,
                now
            )
        )?;
        let full = claimed.len() >= free;
        for job in claimed {
            let permit = semaphore
                .clone()
                .try_acquire_owned()
                .expect("the claim took no more jobs than free slots");
            let runner = self.runner.clone();
            let inflight = self.inflight.clone();
            let health = self.jobs.clone();
            let wake = wake.clone();
            inflight.add();
            health.health().started();
            let attempt = self.state.clock.clone().scope(async move {
                let _settled: Settled = runner.attempt(job).await;
                drop(permit);
                health.health().finished();
                inflight.finish();
                wake.now();
            });
            let mut attempts = self
                .attempts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while attempts.try_join_next().is_some() {}
            attempts.spawn(attempt);
        }
        Ok(full)
    }

    /// How long the loop sleeps: the poll with a 10% jitter, the next due job, or a time it
    /// learned, whichever comes first.
    async fn next_wait(&self, wake: &QueueWake) -> Duration {
        let config = self.jobs.config();
        let mut wait =
            Duration::from_secs_f64(config.poll_secs as f64 * (0.9 + 0.2 * random_unit()));
        let control = &self.control;
        let now = self.jobs.now();
        if let Ok(Some(secs)) = dispatch!(control, next_due(control, now)) {
            wait = wait.min(Duration::from_secs_f64(secs.max(0.05)));
        }
        if let Some(at) = wake.take_next() {
            wait = wait.min(at.saturating_duration_since(Instant::now()));
        }
        wait.max(Duration::from_millis(10))
    }

    /// The notices of `rwfw.jobs`: a message wakes its queue, a gap wakes them all.
    async fn listen(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        let bus = self.state.bus.clone();
        let subscription = tokio::select! {
            subscription = bus.subscribe([CHANNEL]) => subscription,
            _ = stop.changed() => return,
        };
        let mut subscription = match subscription {
            Ok(subscription) => subscription,
            Err(error) => {
                tracing::warn!(
                    target: TARGET,
                    "the worker could not subscribe to `{CHANNEL}` ({error}); jobs poll every \
                     {}s",
                    self.jobs.config().poll_secs
                );
                return;
            }
        };
        if !bus.is_listening() {
            tracing::warn!(
                target: TARGET,
                "the bus is not listening; jobs poll every {}s",
                self.jobs.config().poll_secs
            );
        }
        loop {
            tokio::select! {
                delivery = subscription.recv() => match delivery {
                    Some(Delivery::Message(message)) => self.wake(message.id()),
                    Some(Delivery::Gap(_)) => self.wake_all(),
                    None => return,
                },
                _ = stop.changed() => return,
            }
        }
    }

    async fn reaper_loop(self: Arc<Self>) {
        let mut halt = self.halt.subscribe();
        let every = Duration::from_secs(self.jobs.config().heartbeat_secs.max(1));
        loop {
            tokio::select! {
                _ = tokio::time::sleep(every) => {}
                _ = halt.changed() => return,
            }
            let skip = self.sqlite_live();
            match super::maintenance::reap(&self.jobs, &self.control, skip.as_deref()).await {
                Ok(reaped) => {
                    for queue in reaped {
                        self.wake(&queue);
                    }
                }
                Err(error) if Self::is_fatal(&error) => return self.stop_on(&error),
                Err(error) => tracing::warn!(target: TARGET, "the reaper failed: {error}"),
            }
        }
    }

    /// On SQLite, the reaper skips the jobs this process runs: the lease decides nothing for
    /// the process itself there.
    fn sqlite_live(&self) -> Option<Vec<i64>> {
        (self.control.get_database_backend() == DatabaseBackend::Sqlite).then(|| {
            self.runner
                .live
                .entries()
                .into_iter()
                .map(|(id, _)| id)
                .collect()
        })
    }

    async fn maintenance_loop(self: Arc<Self>) {
        let mut halt = self.halt.subscribe();
        let every = self.jobs.config().maintenance_secs.max(1) as f64;
        loop {
            let wait = Duration::from_secs_f64(every * (0.9 + 0.2 * random_unit()));
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = halt.changed() => return,
            }
            match super::maintenance::maintain(&self.jobs, &self.control).await {
                Ok(()) => {}
                Err(error) if Self::is_fatal(&error) => return self.stop_on(&error),
                Err(error) => tracing::warn!(target: TARGET, "the maintenance failed: {error}"),
            }
            crate::services::maintain(&self.state).await;
            crate::mail::maintain::maintain(&self.state, &self.control).await;
            crate::notifications::maintain::maintain(&self.state, &self.control).await;
            crate::storage::maintain::maintain(&self.state.storage).await;
        }
    }

    /// The heartbeat on the app's runtime: SQLite, or Postgres when its thread did not start.
    async fn heartbeat_loop(self: Arc<Self>, db: DatabaseConnection, fence: bool) {
        let config = self.jobs.config();
        let heartbeat = Duration::from_secs(config.heartbeat_secs.max(1));
        let lease = Duration::from_secs(config.lease_secs);
        let mut halt = self.halt.subscribe();
        let mut next_beat = Instant::now() + heartbeat;
        let mut beat: Option<JoinHandle<()>> = None;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                _ = halt.changed() => break,
            }
            if *halt.borrow() {
                break;
            }
            if fence {
                self.fence(lease, heartbeat);
            }
            if Instant::now() >= next_beat && beat.as_ref().is_none_or(JoinHandle::is_finished) {
                next_beat = Instant::now() + heartbeat;
                let supervisor = self.clone();
                let db = db.clone();
                beat = Some(tokio::spawn(async move { supervisor.beat(&db).await }));
            }
        }
        if let Some(beat) = beat {
            beat.abort();
        }
    }

    /// The auto-fence: abort the jobs whose lease may have lapsed in the database.
    fn fence(&self, lease: Duration, heartbeat: Duration) {
        let aborted = self
            .runner
            .live
            .fence(std::time::Instant::now(), lease, heartbeat);
        for id in aborted {
            tracing::warn!(
                target: TARGET,
                "job #{id}: no heartbeat confirmed for {}; aborted, since another instance may \
                 take it once its lease lapses",
                human(lease)
            );
        }
    }

    /// One heartbeat: renew the leases of the live jobs, fire the tokens of those cancelled or
    /// lost, and stamp `worked_at` on the queues.
    async fn beat(&self, db: &DatabaseConnection) {
        let config = self.jobs.config();
        let live = &self.runner.live;
        let entries = live.entries();
        let ids: Vec<i64> = entries.iter().map(|(id, _)| *id).collect();
        let sent = std::time::Instant::now();
        let now = self.jobs.now();
        let worker = self.runner.worker_id.as_str();
        match dispatch!(
            db,
            heartbeat(db, worker, &ids, config.lease_secs as f64, now)
        ) {
            Ok(renewed) => {
                let confirmed: Vec<i64> = renewed.iter().map(|(id, _)| *id).collect();
                live.confirm(&confirmed, sent);
                for (id, cancel) in &renewed {
                    if *cancel {
                        live.fire(*id, CancelReason::CancelRequested);
                    }
                }
                let missing: Vec<i64> = ids
                    .iter()
                    .copied()
                    .filter(|id| !confirmed.contains(id))
                    .collect();
                if !missing.is_empty()
                    && let Ok(owners) = dispatch!(db, owners(db, &missing))
                {
                    for (id, runs, state, owner) in owners {
                        let mine = entries
                            .iter()
                            .find(|(live_id, _)| *live_id == id)
                            .map(|(_, live_runs)| *live_runs);
                        let still_mine = state == "running"
                            && owner.as_deref() == Some(worker)
                            && mine == Some(runs);
                        if !still_mine && live.contains(id) {
                            tracing::warn!(
                                target: TARGET,
                                "job #{id}: its lease was lost; another attempt owns it now"
                            );
                            live.fire(id, CancelReason::LeaseLost);
                        }
                    }
                }
            }
            Err(error) => {
                tracing::debug!(target: TARGET, "heartbeat not confirmed: {error}");
            }
        }
        let queues: Vec<String> = self.queues.keys().cloned().collect();
        if let Err(error) = dispatch!(db, worked(db, &queues, &self.by, now)) {
            tracing::debug!(target: TARGET, "worked_at not stamped: {error}");
        }
    }
}

/// The wait before a loop restarts: 1 s, doubling up to 30 s.
fn restart_wait(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.saturating_sub(1).min(5)).min(Duration::from_secs(30))
}

/// `{hostname}:{pid}:{6 letters}`.
pub(crate) fn worker_id() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| {
            std::fs::read_to_string("/proc/sys/kernel/hostname")
                .ok()
                .map(|text| text.trim().to_string())
        })
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "localhost".to_string());
    let letters: String = uuid::Uuid::new_v4()
        .as_bytes()
        .iter()
        .take(6)
        .map(|byte| (b'a' + byte % 26) as char)
        .collect();
    format!("{host}:{}:{letters}", std::process::id())
}

/// The `{app}` of `worked_by`: `jobs.app_name`, or the executable's file name.
fn app_name(configured: Option<&str>) -> String {
    if let Some(name) = configured {
        return name.to_string();
    }
    std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "app".to_string())
}

/// What the heartbeat thread connects with.
#[cfg(feature = "postgres")]
type HeartbeatOptions = sea_orm::sqlx::postgres::PgConnectOptions;
#[cfg(not(feature = "postgres"))]
type HeartbeatOptions = ();

/// The worker's own pools on Postgres, which never serve requests.
#[cfg(feature = "postgres")]
pub(crate) mod pools {
    use std::sync::Arc;
    use std::time::Duration;

    use sea_orm::sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use sea_orm::{DatabaseConnection, SqlxPostgresConnector};

    use super::{Supervisor, TARGET};

    /// The app pool's options (its role included), with another `application_name`, and without
    /// the app's `statement_timeout`: the options are copied from `state.db`, which has it, and
    /// the queue's own pools (claims, reaper, heartbeat) must not be cut by it. A pool that
    /// carries the app's work asks for the limit again with [`make_limited`].
    pub(crate) fn options(db: &DatabaseConnection, name: &str) -> PgConnectOptions {
        crate::db::without_statement_timeout(
            (*db.get_postgres_connection_pool().connect_options())
                .clone()
                .application_name(name),
        )
    }

    /// A pool that opens its connections at their first use, without the app's
    /// `statement_timeout`.
    pub(crate) fn make(
        db: &DatabaseConnection,
        name: &str,
        size: u32,
        acquire: Duration,
    ) -> DatabaseConnection {
        make_limited(db, name, size, acquire, None)
    }

    /// [`make`], with `statement_timeout_ms` as the limit of its statements when given.
    pub(crate) fn make_limited(
        db: &DatabaseConnection,
        name: &str,
        size: u32,
        acquire: Duration,
        statement_timeout_ms: Option<u64>,
    ) -> DatabaseConnection {
        let mut options = options(db, name);
        if let Some(ms) = statement_timeout_ms {
            options = options.options([("statement_timeout", ms)]);
        }
        let pool = PgPoolOptions::new()
            .max_connections(size)
            .min_connections(0)
            .acquire_timeout(acquire)
            .connect_lazy_with(options);
        SqlxPostgresConnector::from_sqlx_postgres_pool(pool)
    }

    /// The heartbeat and the auto-fence, on a thread with a runtime of its own and a pool of one
    /// connection: jobs stuck on the app's threads do not stop them.
    pub(super) fn heartbeat_thread(supervisor: Arc<Supervisor>, options: PgConnectOptions) {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::error!(target: TARGET, "the heartbeat thread has no runtime: {error}");
                return;
            }
        };
        let heartbeat = Duration::from_secs(supervisor.jobs.config().heartbeat_secs.max(1));
        runtime.block_on(async move {
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .min_connections(0)
                .acquire_timeout(heartbeat)
                .connect_lazy_with(options);
            let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool);
            supervisor.clone().heartbeat_loop(db.clone(), true).await;
            let _ = db.close().await;
        });
    }
}
