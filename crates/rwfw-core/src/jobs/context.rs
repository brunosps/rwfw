//! What a running job gets: [`JobContext`], with its database, its scope, the app's services and
//! the signal that asks it to stop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use chrono::{DateTime, Utc};
use tokio::sync::{Notify, watch};

use super::group::ChainInfo;
use super::steps::Steps;
use super::{JobId, MissingService};
use crate::app::AppState;
use crate::scope::{Scope, ScopedDb};

/// Why a job is asked to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CancelReason {
    /// The process is shutting down: the job goes back to the queue if it does not finish.
    Shutdown,
    /// `cancel_in` or `jobs:cancel` asked for it.
    CancelRequested,
    /// Another attempt owns the job now: what this one writes is thrown away.
    LeaseLost,
    /// The heartbeat has not been confirmed for a while: another instance may take the job
    /// soon.
    LeaseMayBeLost,
}

/// The flag a blocking closure of [`JobContext::spawn_blocking`] reads: on when the job timed
/// out or was asked to stop.
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn set(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The worker's side of a job's stop signal: the heartbeat thread, the runner and the shutdown
/// fire it, from any thread.
#[derive(Clone)]
pub(crate) struct Stop {
    reason: Arc<watch::Sender<Option<CancelReason>>>,
    flag: CancelFlag,
}

impl Stop {
    pub(crate) fn new() -> Self {
        let (sender, _) = watch::channel(None);
        Self {
            reason: Arc::new(sender),
            flag: CancelFlag::default(),
        }
    }

    /// Ask the job to stop. The first reason stays.
    pub(crate) fn fire(&self, reason: CancelReason) {
        self.flag.set();
        self.reason.send_if_modified(|current| {
            if current.is_none() {
                *current = Some(reason);
                true
            } else {
                false
            }
        });
    }

    /// The timeout: the flag only, since the task is aborted.
    pub(crate) fn timed_out(&self) {
        self.flag.set();
    }

    pub(crate) fn reason(&self) -> Option<CancelReason> {
        *self.reason.borrow()
    }

    pub(crate) fn flag(&self) -> &CancelFlag {
        &self.flag
    }

    fn receiver(&self) -> watch::Receiver<Option<CancelReason>> {
        self.reason.subscribe()
    }
}

/// The blocking closures of a job that still run: the slot and the lease stay held until they
/// return.
#[derive(Default)]
pub(crate) struct Blocking {
    running: AtomicUsize,
    done: Notify,
}

impl Blocking {
    pub(crate) fn running(&self) -> usize {
        self.running.load(Ordering::Acquire)
    }

    /// Wait until every closure returned.
    pub(crate) async fn idle(&self) {
        loop {
            let notified = self.done.notified();
            if self.running() == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// Decrements the count when the closure returns, or panics.
struct BlockingGuard(Arc<Blocking>);

impl Drop for BlockingGuard {
    fn drop(&mut self) {
        if self.0.running.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.done.notify_waiters();
        }
    }
}

/// What a job's `run` and `on_dead` get. Clones share it.
#[derive(Clone)]
pub struct JobContext {
    inner: Arc<Inner>,
}

struct Inner {
    state: AppState,
    db: ScopedDb,
    id: JobId,
    name: &'static str,
    queue: String,
    attempt: u32,
    max_attempts: u32,
    enqueued_at: DateTime<Utc>,
    schedule: Option<String>,
    scheduled_for: Option<DateTime<Utc>>,
    stop: Stop,
    blocking: Arc<Blocking>,
    runs: i32,
    control: sea_orm::DatabaseConnection,
    deadline: std::time::Instant,
    chain: Option<ChainInfo>,
    batch: Option<String>,
    worker: String,
    steps: Steps,
    /// Set by `ctx.authz()`.
    asked_authz: AtomicBool,
}

/// What the runner gives a context.
pub(crate) struct ContextParts {
    pub(crate) state: AppState,
    pub(crate) db: ScopedDb,
    pub(crate) id: JobId,
    pub(crate) name: &'static str,
    pub(crate) queue: String,
    pub(crate) attempt: u32,
    pub(crate) max_attempts: u32,
    pub(crate) enqueued_at: DateTime<Utc>,
    pub(crate) schedule: Option<String>,
    pub(crate) scheduled_for: Option<DateTime<Utc>>,
    pub(crate) stop: Stop,
    pub(crate) blocking: Arc<Blocking>,
    /// The run of the row this attempt owns: the fence of the mail ledger's writes.
    pub(crate) runs: i32,
    /// The connection of the job's transitions, outside its transaction: the mail ledger.
    pub(crate) control: sea_orm::DatabaseConnection,
    /// When the attempt's timeout aborts it.
    pub(crate) deadline: std::time::Instant,
    pub(crate) chain: Option<ChainInfo>,
    pub(crate) batch: Option<String>,
    /// The worker of this attempt, for the fence of what its steps record.
    pub(crate) worker: String,
    pub(crate) steps: Steps,
}

impl JobContext {
    pub(crate) fn new(parts: ContextParts) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: parts.state,
                db: parts.db,
                id: parts.id,
                name: parts.name,
                queue: parts.queue,
                attempt: parts.attempt,
                max_attempts: parts.max_attempts,
                enqueued_at: parts.enqueued_at,
                schedule: parts.schedule,
                scheduled_for: parts.scheduled_for,
                stop: parts.stop,
                blocking: parts.blocking,
                runs: parts.runs,
                control: parts.control,
                deadline: parts.deadline,
                chain: parts.chain,
                batch: parts.batch,
                worker: parts.worker,
                steps: parts.steps,
                asked_authz: AtomicBool::new(false),
            }),
        }
    }

    /// The app's state: config, bus, views, clock, `state.jobs`.
    pub fn state(&self) -> &AppState {
        &self.inner.state
    }

    /// The job's database, with the job's scope. On Postgres its transaction opens at the first
    /// statement and commits with the job's completion when `run` returns `Ok`; anything else
    /// rolls it back. Open it after the HTTP calls, not before. On SQLite each statement commits
    /// on its own.
    pub fn db(&self) -> &ScopedDb {
        &self.inner.db
    }

    /// The scope the job runs with: the one of the connection that enqueued it.
    pub fn scope(&self) -> &Scope {
        self.inner.db.scope()
    }

    /// The checks by resource ([`Authz`](crate::authz::Authz)) of the user the job's scope keeps
    /// ([`Scope::user_id`]), with the roles of the time the job runs, not of the one that
    /// enqueued it: the user is read again. A job without a user, a user that is gone and a
    /// user id that is not a `Uuid` are the anonymous (the last two with a `warn!`). An `Err` is
    /// a read of the user that failed: the job tries again, as with any other error.
    ///
    /// A refusal of these checks, returned with `?`, is a permanent failure of the job: the
    /// job dies at once, without retries, since a role does not appear by trying again.
    ///
    /// ```ignore
    /// let invoice = ctx.authz().await?.find::<Invoice>(ctx.db(), self.invoice, InvoiceAction::Send).await?;
    /// ```
    pub async fn authz(&self) -> Result<crate::authz::Authz, crate::error::AppError> {
        self.inner.asked_authz.store(true, Ordering::Relaxed);
        let scope = self.scope();
        crate::authz::Authz::of_stored_user(&self.inner.state, scope.user_id(), scope.tenant_id())
            .await
    }

    /// Whether the job asked for [`authz`](Self::authz): the runner then reads an authorization
    /// refusal in the error as a permanent failure.
    pub(crate) fn asked_authz(&self) -> bool {
        self.inner.asked_authz.load(Ordering::Relaxed)
    }

    pub fn id(&self) -> JobId {
        self.inner.id
    }

    pub fn name(&self) -> &'static str {
        self.inner.name
    }

    pub fn queue(&self) -> &str {
        &self.inner.queue
    }

    /// This attempt, from 1. A recorded step makes it the first again: attempts count by step.
    pub fn attempt(&self) -> u32 {
        if self.inner.steps.progressed() {
            1
        } else {
            self.inner.attempt
        }
    }

    pub fn max_attempts(&self) -> u32 {
        self.inner.max_attempts
    }

    pub fn is_last_attempt(&self) -> bool {
        self.attempt() >= self.inner.max_attempts
    }

    pub fn enqueued_at(&self) -> DateTime<Utc> {
        self.inner.enqueued_at
    }

    /// The schedule that enqueued this job (docs/SCHEDULE.md), `None` for a job enqueued by
    /// hand.
    pub fn schedule(&self) -> Option<&str> {
        self.inner.schedule.as_deref()
    }

    /// The time of the schedule this job is for: the nominal time, not the enqueue's or the
    /// claim's. After an outage it can be well in the past; the job decides whether it still
    /// matters. `None` for a job enqueued by hand.
    pub fn scheduled_for(&self) -> Option<DateTime<Utc>> {
        self.inner.scheduled_for
    }

    /// The chain this job is a step of, for the log: `None` for a job outside a chain.
    pub fn chain(&self) -> Option<ChainInfo> {
        self.inner.chain.clone()
    }

    /// The batch this job is a member of and still owes a count to, for the log. `None` outside
    /// a batch, and for a member that was already counted: a retry of it runs on its own.
    pub fn batch_id(&self) -> Option<&str> {
        self.inner.batch.as_deref()
    }

    /// `{name}:{id}`, the same in every attempt: the key for an outside API that dedupes. Inside
    /// a [`step`](Self::step) it is `{name}:{id}:{step}`, so that two calls of the same job are not
    /// taken for one: ask for it in the step's `async`, not before it.
    pub fn idempotency_key(&self) -> String {
        match self.inner.steps.running() {
            Some(step) => format!("{}:{}:{step}", self.inner.name, self.inner.id),
            None => format!("{}:{}", self.inner.name, self.inner.id),
        }
    }

    /// Resolves when the job is asked to stop: the shutdown, a cancel request, a lost lease.
    pub fn cancelled(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut receiver = self.inner.stop.receiver();
        async move {
            let _ = receiver.wait_for(Option::is_some).await;
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.stop.reason().is_some()
    }

    pub fn cancel_reason(&self) -> Option<CancelReason> {
        self.inner.stop.reason()
    }

    /// The run of the row this attempt owns (`runs`): what fences the writes of the mail
    /// ledger, as it fences the job's own transitions.
    pub(crate) fn runs(&self) -> i32 {
        self.inner.runs
    }

    /// The connection of the job's transitions, outside the job's transaction: the worker's
    /// control pool on Postgres, the app's pool on SQLite.
    pub(crate) fn control(&self) -> &sea_orm::DatabaseConnection {
        &self.inner.control
    }

    /// The steps of this attempt (R29).
    pub(crate) fn steps(&self) -> &Steps {
        &self.inner.steps
    }

    pub(crate) fn stop(&self) -> &Stop {
        &self.inner.stop
    }

    /// The worker that claimed the job.
    pub(crate) fn worker(&self) -> &str {
        &self.inner.worker
    }

    /// When the attempt's timeout aborts it.
    pub(crate) fn deadline(&self) -> std::time::Instant {
        self.inner.deadline
    }

    /// A service the app gave with `RwfwApp::provide`.
    pub fn get<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, MissingService> {
        self.inner.state.get::<T>()
    }

    /// Run blocking code on a thread of its own. The job's slot and lease stay held until `f`
    /// returns, even past the timeout; `f` gets the [`CancelFlag`], which the timeout, a cancel
    /// request, the shutdown and a lost lease turn on. `tokio::task::spawn_blocking` has no such
    /// hold: the slot frees while its closure still runs.
    pub fn spawn_blocking<R: Send + 'static>(
        &self,
        f: impl FnOnce(CancelFlag) -> R + Send + 'static,
    ) -> impl Future<Output = R> + Send + 'static {
        let blocking = self.inner.blocking.clone();
        blocking.running.fetch_add(1, Ordering::AcqRel);
        let guard = BlockingGuard(blocking);
        let flag = self.inner.stop.flag().clone();
        let clock = self.inner.state.clock.clone();
        let record = crate::trace::record::here();
        let handle = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            crate::trace::record::sync_scope(record, || clock.sync_scope(|| f(flag)))
        });
        async move {
            match handle.await {
                Ok(value) => value,
                Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
                Err(error) => panic!("ctx.spawn_blocking: {error}"),
            }
        }
    }
}

impl std::fmt::Debug for JobContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobContext")
            .field("id", &self.inner.id)
            .field("name", &self.inner.name)
            .field("attempt", &self.inner.attempt)
            .finish_non_exhaustive()
    }
}
