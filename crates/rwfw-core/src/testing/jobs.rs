//! `app.jobs()`: the real table and the real runner, in the test's task and on the app's
//! clock. No worker, watcher or `on_worker` hook starts by itself in a test.

use std::collections::BTreeMap;
use std::future::{Future, IntoFuture};
use std::panic::Location;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::app::AppState;
use crate::jobs::driver::{self, dispatch};
use crate::jobs::run::{Runner, Settled};
use crate::jobs::watch::Watch;
use crate::jobs::{Enqueue, Enqueued, Job, JobId, JobInfo, JobState, Released, Worker};

use super::TestApp;

/// The most attempts [`TestJobs::drain`] runs before it gives up.
const DRAIN_LIMIT: usize = 1000;
/// How long [`TestJobs::wait_idle`] waits.
const IDLE_WAIT: Duration = Duration::from_secs(5);

/// The jobs of a [`TestApp`]: `app.jobs()`. See `docs/TESTING.md`.
pub struct TestJobs {
    app: TestApp,
    state: AppState,
    runner: Arc<Runner>,
    watch: Mutex<Watch>,
}

/// A job of type `J` that waits, with its row.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Queued<J> {
    pub job: J,
    pub info: JobInfo,
}

/// A batch's counters: `app.jobs().batch(id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchInfo {
    pub name: String,
    pub total: u64,
    /// Members that did not end yet.
    pub pending: u64,
    pub completed: u64,
    /// Members that died.
    pub failed: u64,
    pub cancelled: u64,
    /// A member died: the `catch` was enqueued.
    pub caught: bool,
    pub cancelled_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Every member ended and the callbacks were enqueued.
    pub finished: bool,
}

impl TestApp {
    /// The app's jobs, to enqueue, run and assert. Panics when the router did not come from
    /// `RwfwApp::build`.
    #[track_caller]
    pub fn jobs(&self) -> TestJobs {
        let caller = Location::caller();
        let Some(state) = self.inner.state.clone() else {
            panic!("{caller}: the app has no jobs: its router did not come from RwfwApp::build");
        };
        // On Postgres each job runs in its transaction, as the worker's does on its own pool: its
        // writes commit with its completion and go back when it fails, and the scope's settings
        // are set in it. The requests' pool serves: the passes run one job at a time.
        let runner = Runner::new(
            state.clone(),
            state.db.clone(),
            state.scoping().pool().cloned(),
            crate::jobs::worker::worker_id(),
        );
        TestJobs {
            app: self.clone(),
            state,
            runner: Arc::new(runner),
            watch: Mutex::default(),
        }
    }
}

impl TestJobs {
    /// The app's [`Jobs`](crate::jobs::Jobs), as handlers get it.
    pub fn handle(&self) -> &crate::jobs::Jobs {
        &self.state.jobs
    }

    /// One pass: the jobs due by the app's clock, claimed from every queue the binary knows
    /// and run one after another in the test's task. What they enqueue waits for the next pass.
    #[track_caller]
    pub fn run_due(&self) -> impl Future<Output = Ran> + '_ {
        let caller = Location::caller();
        async move {
            self.pass(caller)
                .await
                .unwrap_or_else(|error| panic!("{caller}: run_due: {error}"))
        }
    }

    /// Passes until nothing is due. Panics past 1000 attempts: a job keeps enqueuing another.
    #[track_caller]
    pub fn drain(&self) -> impl Future<Output = Ran> + '_ {
        let caller = Location::caller();
        async move {
            let mut all = Ran::default();
            loop {
                let ran = self
                    .pass(caller)
                    .await
                    .unwrap_or_else(|error| panic!("{caller}: drain: {error}"));
                if ran.is_empty() {
                    return all;
                }
                all.runs.extend(ran.runs);
                if all.runs.len() > DRAIN_LIMIT {
                    panic!(
                        "{caller}: drain ran {} attempts and jobs are still due: a job keeps \
                         enqueuing another",
                        all.runs.len()
                    );
                }
            }
        }
    }

    async fn pass(&self, caller: &Location<'_>) -> Result<Ran, sea_orm::DbErr> {
        let db = &self.state.db;
        let jobs = &self.state.jobs;
        let registry = jobs.registry();
        let names = registry.runnable_names();
        let lease = jobs.config().lease_secs as f64;
        let now = jobs.now();
        dispatch!(db, stage(db, now))?;
        let mut claimed = Vec::new();
        for queue in &registry.queues {
            let now = jobs.now();
            claimed.extend(dispatch!(
                db,
                claim(db, queue, &names, 1000, &self.runner.worker_id, lease, now)
            )?);
        }
        let mut ran = Ran::default();
        for job in claimed {
            let id = job.id;
            let name = job.name.clone();
            let settled = self.runner.clone().attempt(job).await;
            let info = self.info(caller, id).await;
            ran.runs.push(RanJob {
                id: JobId(id),
                name,
                settled,
                info,
            });
        }
        Ok(ran)
    }

    async fn info(&self, caller: &Location<'_>, id: i64) -> Option<JobInfo> {
        let db = &self.state.db;
        let all = driver::Filter {
            all: true,
            tenant: String::new(),
        };
        dispatch!(db, status(db, id, &all))
            .unwrap_or_else(|error| panic!("{caller}: reading job #{id}: {error}"))
    }

    /// Enqueue `job` as a real row and run it at once, as attempt 1 unless
    /// [`attempt`](Perform::attempt) says another.
    #[track_caller]
    pub fn perform<J: Job>(&self, job: impl Into<Enqueue<J>>) -> Perform<'_, J> {
        Perform {
            jobs: self,
            job: job.into(),
            attempt: 1,
            caller: Location::caller(),
        }
    }

    /// One round of the maintenance: the due jobs staged, the lapsed leases rescued, the
    /// expired jobs, the purge, the throttle windows and the unknown names; then a batch of the
    /// cache, of the rate limits and of the budgets, the mail ledger, the notifications past
    /// `notifications.keep_days` and the storage's pending objects and deletes.
    #[track_caller]
    pub fn maintain(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let db = &self.state.db;
            let jobs = &self.state.jobs;
            let now = jobs.now();
            let result = async {
                dispatch!(db, stage(db, now))?;
                crate::jobs::maintenance::reap(jobs, db, None).await?;
                crate::jobs::maintenance::maintain(jobs, db).await
            }
            .await;
            crate::services::maintain(&self.state).await;
            crate::mail::maintain::maintain(&self.state, db).await;
            crate::notifications::maintain::maintain(&self.state, db).await;
            crate::storage::maintain::maintain(&self.state.storage).await;
            if let Err(error) = result {
                panic!("{caller}: maintain: {error}");
            }
        }
    }

    /// One round of the watcher, which does not start by itself in a test: the sample of every
    /// queue, the brake, the alarms and the breaker. The growth alarm wants five rounds, with
    /// a `travel` of a minute between them.
    #[track_caller]
    pub fn watch_once(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let mut watch =
                std::mem::take(&mut *self.watch.lock().unwrap_or_else(|e| e.into_inner()));
            let result =
                crate::jobs::watch::once(&self.state.jobs, &self.state.db, &mut watch, true).await;
            *self.watch.lock().unwrap_or_else(|e| e.into_inner()) = watch;
            if let Err(error) = result {
                panic!("{caller}: watch_once: {error}");
            }
        }
    }

    /// A real worker in the background, with the app's `on_worker` hooks, for the tests of
    /// two instances at once. It stops when the guard goes. The scheduler does not run in it,
    /// since the test's clock does not move tokio's timers: the test moves the clock and calls
    /// `app.schedule().run_due()`.
    #[track_caller]
    pub fn start_worker(&self) -> impl Future<Output = WorkerGuard> + '_ {
        self.start(false)
    }

    /// `start_worker` with the scheduler's real loop, on the system's clock: rwfw's own tests of
    /// the loop. Not for an app's tests.
    #[doc(hidden)]
    #[track_caller]
    pub fn start_worker_with_scheduler(&self) -> impl Future<Output = WorkerGuard> + '_ {
        self.start(true)
    }

    #[track_caller]
    fn start(&self, scheduler: bool) -> impl Future<Output = WorkerGuard> + '_ {
        let caller = Location::caller();
        async move {
            let handle =
                Worker::start_with(self.state.clone(), crate::jobs::worker::Start { scheduler })
                    .await
                    .unwrap_or_else(|error| {
                        panic!("{caller}: the worker did not start: {error:#}")
                    });
            let mut slot = self
                .app
                .inner
                .worker
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert!(
                slot.is_none(),
                "{caller}: this app's worker already runs: one start_worker per instance"
            );
            *slot = Some(handle);
            WorkerGuard {
                app: self.app.clone(),
            }
        }
    }

    /// Wait up to 5 s until the worker of [`start_worker`](Self::start_worker) runs nothing
    /// and no job is due; past that, fail with the states of the table.
    #[track_caller]
    pub fn wait_idle(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let started = std::time::Instant::now();
            loop {
                let idle = self
                    .app
                    .inner
                    .worker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_none_or(|worker| worker.is_idle());
                let rows = self.rows(caller, None).await;
                let now = self.state.clock.now();
                let pending = rows.iter().any(|(info, _)| match info.state() {
                    JobState::Running | JobState::Available => true,
                    JobState::Scheduled => info.run_at() <= now,
                    _ => false,
                });
                if idle && !pending {
                    return;
                }
                if started.elapsed() > IDLE_WAIT {
                    panic!(
                        "{caller}: the worker is still busy after {}s: {}",
                        IDLE_WAIT.as_secs(),
                        states(&rows)
                    );
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// The names of the steps a job recorded (`ctx.step`, `ctx.sleep_until`), in order. Fails the
    /// test when the job has no row.
    #[track_caller]
    pub fn steps(&self, id: JobId) -> impl Future<Output = Vec<String>> + '_ {
        let caller = Location::caller();
        async move {
            let job = self
                .state
                .jobs
                .details(id)
                .await
                .unwrap_or_else(|error| panic!("{caller}: reading job {}: {error}", id.get()))
                .unwrap_or_else(|| panic!("{caller}: no job {}", id.get()));
            job.steps()
                .iter()
                .map(|step| step.name().to_string())
                .collect()
        }
    }

    /// A batch's counters. Fails the test when the batch has no row.
    #[track_caller]
    pub fn batch<'a>(&'a self, id: &'a str) -> impl Future<Output = BatchInfo> + 'a {
        let caller = Location::caller();
        async move {
            let db = &self.state.db;
            let row = dispatch!(db, batch_row(db, id))
                .unwrap_or_else(|error| panic!("{caller}: reading batch {id}: {error}"))
                .unwrap_or_else(|| panic!("{caller}: no batch `{id}`"));
            BatchInfo {
                name: row.name,
                total: row.total as u64,
                pending: row.pending as u64,
                completed: row.completed as u64,
                failed: row.failed as u64,
                cancelled: row.cancelled as u64,
                caught: row.caught,
                cancelled_at: row.cancelled_at,
                finished: row.finished,
            }
        }
    }

    /// Fails unless every member of the batch ended and its callbacks went in.
    #[track_caller]
    pub fn assert_batch_finished<'a>(&'a self, id: &'a str) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            let info = self.batch(id).await;
            if !info.finished {
                panic!("{caller}: batch `{id}` is not finished: {info:?}");
            }
        }
    }

    /// Fails when the batch is finished.
    #[track_caller]
    pub fn assert_batch_open<'a>(&'a self, id: &'a str) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            let info = self.batch(id).await;
            if info.finished {
                panic!("{caller}: batch `{id}` is finished: {info:?}");
            }
        }
    }

    /// Fails unless a job of type `A` waits (or ran and failed) with `B` as the next step of its
    /// chain.
    #[track_caller]
    pub fn assert_chained<A: Job, B: Job>(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let db = &self.state.db;
            let found = dispatch!(db, chained_count(db, A::NAME, B::NAME))
                .unwrap_or_else(|error| panic!("{caller}: reading rwfw_jobs: {error}"));
            if found == 0 {
                panic!(
                    "{caller}: no job `{}` has `{}` as the next step of its chain; {}",
                    A::NAME,
                    B::NAME,
                    self.summary(caller).await
                );
            }
        }
    }

    /// Every waiting job of type `J`, oldest first.
    #[track_caller]
    pub fn waiting<J: Job>(&self) -> impl Future<Output = Vec<Queued<J>>> + '_ {
        let caller = Location::caller();
        async move {
            self.decoded::<J>(caller)
                .await
                .into_iter()
                .filter(|queued| {
                    matches!(
                        queued.info.state(),
                        JobState::Scheduled | JobState::Available
                    )
                })
                .collect()
        }
    }

    /// Fails unless a job of type `J` went in, in any state. Its args must decode as `J`.
    #[track_caller]
    pub fn assert_enqueued<J: Job>(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            if self.decoded::<J>(caller).await.is_empty() {
                panic!(
                    "{caller}: no job `{}` was enqueued; {}",
                    J::NAME,
                    self.summary(caller).await
                );
            }
        }
    }

    /// Fails unless a job named `name` went in, in any state, whatever its args (for a job
    /// whose type the test cannot name, such as a queued listener's `listener:<name>`).
    #[track_caller]
    pub fn assert_enqueued_named(&self, name: &str) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        let name = name.to_string();
        async move { self.enqueued_named(caller, &name).await }
    }

    /// [`assert_enqueued_named`](Self::assert_enqueued_named), failing at `caller`.
    pub(crate) async fn enqueued_named(&self, caller: &Location<'_>, name: &str) {
        if self.rows(caller, Some(name)).await.is_empty() {
            panic!(
                "{caller}: no job `{name}` was enqueued; {}",
                self.summary(caller).await
            );
        }
    }

    /// Fails unless a job of type `J` for which `check` holds went in, in any state.
    #[track_caller]
    pub fn assert_enqueued_where<'a, J: Job>(
        &'a self,
        check: impl Fn(&J, &JobInfo) -> bool + 'a,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            let found = self.decoded::<J>(caller).await;
            if !found.iter().any(|queued| check(&queued.job, &queued.info)) {
                panic!(
                    "{caller}: no job `{}` that matches was enqueued; the {} of that type: {}",
                    J::NAME,
                    found.len(),
                    serde_json::to_string(&found.iter().map(|q| &q.job).collect::<Vec<_>>())
                        .unwrap_or_default()
                );
            }
        }
    }

    /// Fails unless exactly `times` jobs of type `J` went in, in any state.
    #[track_caller]
    pub fn assert_enqueued_times<J: Job>(&self, times: usize) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let found = self.decoded::<J>(caller).await.len();
            assert_eq!(
                found,
                times,
                "{caller}: {found} jobs `{}` were enqueued, not {times}",
                J::NAME
            );
        }
    }

    /// Fails when a job of type `J` went in.
    #[track_caller]
    pub fn assert_not_enqueued<J: Job>(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let found = self.decoded::<J>(caller).await;
            if let Some(first) = found.first() {
                panic!(
                    "{caller}: {} jobs `{}` were enqueued, the first #{} ({:?})",
                    found.len(),
                    J::NAME,
                    first.info.id().get(),
                    first.info.state()
                );
            }
        }
    }

    /// Fails when any job went in.
    #[track_caller]
    pub fn assert_nothing_enqueued(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let rows = self.rows(caller, None).await;
            if !rows.is_empty() {
                panic!("{caller}: jobs were enqueued: {}", states(&rows));
            }
        }
    }

    async fn rows(
        &self,
        caller: &Location<'_>,
        name: Option<&str>,
    ) -> Vec<(JobInfo, Option<serde_json::Value>)> {
        let db = &self.state.db;
        dispatch!(db, rows_named(db, name))
            .unwrap_or_else(|error| panic!("{caller}: reading rwfw_jobs: {error}"))
    }

    /// The rows of `J`, decoded: a row whose args do not decode as `J` fails the test, and a
    /// sensitive job's cleared args are left out.
    async fn decoded<J: Job>(&self, caller: &Location<'_>) -> Vec<Queued<J>> {
        self.rows(caller, Some(J::NAME))
            .await
            .into_iter()
            .filter_map(|(info, args)| {
                let args = args?;
                match serde_json::from_value::<J>(args.clone()) {
                    Ok(job) => Some(Queued { job, info }),
                    Err(error) => panic!(
                        "{caller}: job #{} (`{}`) has args that do not decode as {}: {error}; \
                         args: {args}",
                        info.id().get(),
                        J::NAME,
                        std::any::type_name::<J>()
                    ),
                }
            })
            .collect()
    }

    async fn summary(&self, caller: &Location<'_>) -> String {
        let rows = self.rows(caller, None).await;
        if rows.is_empty() {
            return "the table has no job".to_string();
        }
        format!("the table has {}", states(&rows))
    }
}

/// `3 x billing.send_receipt (2 completed, 1 scheduled), 1 x ..`.
fn states(rows: &[(JobInfo, Option<serde_json::Value>)]) -> String {
    let mut by_name: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
    for (info, _) in rows {
        *by_name
            .entry(info.name())
            .or_default()
            .entry(format!("{:?}", info.state()).to_lowercase())
            .or_default() += 1;
    }
    by_name
        .iter()
        .map(|(name, states)| {
            let total: usize = states.values().sum();
            let states: Vec<String> = states
                .iter()
                .map(|(state, count)| format!("{count} {state}"))
                .collect();
            format!("{total} x {name} ({})", states.join(", "))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A worker of [`TestJobs::start_worker`]; it stops when this goes.
#[must_use = "dropping the WorkerGuard stops the worker"]
pub struct WorkerGuard {
    app: TestApp,
}

impl WorkerGuard {
    /// Shut the worker down as SIGTERM does: no more claims, the running jobs told to stop and
    /// given `deadline`, and what is left given back to the queue without spending an attempt.
    pub async fn shutdown(self, deadline: Duration) -> Released {
        let handle = self
            .app
            .inner
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match handle {
            Some(handle) => handle.shutdown(deadline).await,
            None => Released::default(),
        }
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        let handle = self
            .app
            .inner
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(handle);
    }
}

/// The attempts of [`TestJobs::run_due`] and [`TestJobs::drain`].
#[derive(Debug, Default)]
pub struct Ran {
    runs: Vec<RanJob>,
}

#[derive(Debug)]
struct RanJob {
    id: JobId,
    name: String,
    settled: Settled,
    info: Option<JobInfo>,
}

impl RanJob {
    fn describe(&self) -> String {
        let error = self
            .info
            .as_ref()
            .and_then(|info| info.last_error())
            .map(|error| format!(": {error}"))
            .unwrap_or_default();
        format!(
            "#{} {} {}{error}",
            self.id.get(),
            self.name,
            settled_name(&self.settled)
        )
    }
}

impl Ran {
    /// The attempts run.
    pub fn len(&self) -> usize {
        self.runs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// The attempts that completed.
    pub fn completed(&self) -> usize {
        self.count(|settled| *settled == Settled::Completed)
    }

    /// The attempts that failed and will run again.
    pub fn retrying(&self) -> usize {
        self.count(|settled| *settled == Settled::Retrying)
    }

    /// The attempts that left the job dead.
    pub fn dead(&self) -> usize {
        self.count(|settled| matches!(settled, Settled::Dead(_)))
    }

    /// The attempts that left the job cancelled.
    pub fn cancelled(&self) -> usize {
        self.count(|settled| *settled == Settled::Cancelled)
    }

    /// The names of the jobs run, in order.
    pub fn names(&self) -> Vec<&str> {
        self.runs.iter().map(|run| run.name.as_str()).collect()
    }

    fn count(&self, matches: impl Fn(&Settled) -> bool) -> usize {
        self.runs.iter().filter(|run| matches(&run.settled)).count()
    }

    /// Fails unless every attempt completed.
    #[track_caller]
    pub fn assert_all_completed(&self) -> &Self {
        let failed: Vec<String> = self
            .runs
            .iter()
            .filter(|run| run.settled != Settled::Completed)
            .map(RanJob::describe)
            .collect();
        if !failed.is_empty() {
            panic!(
                "{}: {} of {} attempts did not complete: {}",
                Location::caller(),
                failed.len(),
                self.runs.len(),
                failed.join("; ")
            );
        }
        self
    }

    /// Fails unless the pass ran `count` attempts.
    #[track_caller]
    pub fn assert_ran(&self, count: usize) -> &Self {
        if self.runs.len() != count {
            panic!(
                "{}: the pass ran {} attempts, not {count}: {}",
                Location::caller(),
                self.runs.len(),
                self.runs
                    .iter()
                    .map(RanJob::describe)
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        }
        self
    }
}

/// [`TestJobs::perform`]: await it, or set the attempt first.
#[must_use = "a Perform does nothing until awaited"]
pub struct Perform<'a, J: Job> {
    jobs: &'a TestJobs,
    job: Enqueue<J>,
    attempt: u32,
    caller: &'static Location<'static>,
}

impl<J: Job> Perform<'_, J> {
    /// Run it as attempt `attempt` (from 1): with `attempts = 10`, `attempt(10)` is the last.
    pub fn attempt(mut self, attempt: u32) -> Self {
        self.attempt = attempt.max(1);
        self
    }
}

impl<'a, J: Job> IntoFuture for Perform<'a, J> {
    type Output = Performed;
    type IntoFuture = Pin<Box<dyn Future<Output = Performed> + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let caller = self.caller;
            let state = &self.jobs.state;
            let db = &state.db;
            let outcome = state
                .jobs
                .enqueue_in(db, self.job)
                .await
                .unwrap_or_else(|error| panic!("{caller}: perform: the enqueue failed: {error}"));
            let id = match outcome {
                Enqueued::New(id) | Enqueued::Duplicate(id) | Enqueued::Merged(id) => id.get(),
                other => panic!("{caller}: perform: the job did not go in: {other:?}"),
            };
            if self.attempt > 1 {
                let attempt = i32::try_from(self.attempt - 1).unwrap_or(i32::MAX);
                let set = dispatch!(db, set_attempt(db, id, attempt))
                    .unwrap_or_else(|error| panic!("{caller}: perform: {error}"));
                assert!(set, "{caller}: perform: job #{id} is not waiting");
            }
            let lease = state.jobs.config().lease_secs as f64;
            let now = state.jobs.now();
            let runner = &self.jobs.runner;
            let claimed = dispatch!(db, claim_one(db, id, &runner.worker_id, lease, now))
                .unwrap_or_else(|error| panic!("{caller}: perform: {error}"))
                .unwrap_or_else(|| panic!("{caller}: perform: job #{id} is not waiting"));
            let settled = runner.clone().attempt(claimed).await;
            let info = self.jobs.info(caller, id).await;
            Performed {
                id: JobId(id),
                settled,
                info,
            }
        })
    }
}

/// How a [`TestJobs::perform`] ended.
#[derive(Debug)]
pub struct Performed {
    id: JobId,
    settled: Settled,
    info: Option<JobInfo>,
}

impl Performed {
    pub fn id(&self) -> JobId {
        self.id
    }

    /// The row after the attempt; `None` when the purge already took it.
    pub fn info(&self) -> Option<&JobInfo> {
        self.info.as_ref()
    }

    #[track_caller]
    fn expect(&self, wanted: &str, ok: bool) -> &Self {
        if !ok {
            let error = self
                .info
                .as_ref()
                .and_then(|info| info.last_error())
                .map(|error| format!(": {error}"))
                .unwrap_or_default();
            panic!(
                "{}: job #{} was expected {wanted}, but it {}{error}",
                Location::caller(),
                self.id.get(),
                settled_name(&self.settled)
            );
        }
        self
    }

    #[track_caller]
    pub fn assert_completed(&self) -> &Self {
        self.expect("to complete", self.settled == Settled::Completed)
    }

    /// It failed, and will run again.
    #[track_caller]
    pub fn assert_retrying(&self) -> &Self {
        self.expect("to retry", self.settled == Settled::Retrying)
    }

    #[track_caller]
    pub fn assert_snoozed(&self) -> &Self {
        self.expect("to snooze", self.settled == Settled::Snoozed)
    }

    /// It waits for a budget, a rate limit (`JobError::wait_until`) or a `ctx.sleep_until`, without spending an
    /// attempt.
    #[track_caller]
    pub fn assert_waiting(&self) -> &Self {
        self.expect("to wait", self.settled == Settled::Waiting)
    }

    #[track_caller]
    pub fn assert_cancelled(&self) -> &Self {
        self.expect("to be cancelled", self.settled == Settled::Cancelled)
    }

    #[track_caller]
    pub fn assert_dead(&self) -> &Self {
        self.expect("to die", matches!(self.settled, Settled::Dead(_)))
    }

    /// Dead with `reason`: `exhausted`, `fatal`, `expired` and the others.
    #[track_caller]
    pub fn assert_dead_with(&self, reason: &str) -> &Self {
        self.expect(
            &format!("to die ({reason})"),
            self.settled == Settled::Dead(reason.to_string()),
        )
    }
}

fn settled_name(settled: &Settled) -> String {
    match settled {
        Settled::Completed => "completed".into(),
        Settled::Retrying => "failed and will retry".into(),
        Settled::Snoozed => "snoozed".into(),
        Settled::Waiting => "waits for a budget, a rate limit or the end of a sleep".into(),
        Settled::Released => "was given back".into(),
        Settled::Cancelled => "was cancelled".into(),
        Settled::Dead(reason) => format!("is dead ({reason})"),
        Settled::Fenced => "lost the row to another attempt".into(),
        Settled::Abandoned => "was abandoned to the reaper".into(),
    }
}
