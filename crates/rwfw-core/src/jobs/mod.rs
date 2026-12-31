//! The job queue (R19): a job declared with [`#[job]`](job), enqueued in the transaction that
//! makes the change, and run by the worker of the same binary. The guide is `docs/JOBS.md`
//! (`rwfw docs jobs`).
//!
//! ```ignore
//! use rwfw_core::jobs::{job, Job, JobContext, JobError};
//!
//! #[derive(Serialize, Deserialize)]
//! pub struct SendReceipt { pub invoice_id: Uuid }
//!
//! #[job(name = "billing.send_receipt", queue = "mail", unique = "active", key = "{invoice_id}")]
//! impl Job for SendReceipt {
//!     async fn run(self, ctx: JobContext) -> Result<(), JobError> {
//!         // ctx.db(): a transaction that commits with the job's completion
//!         Ok(())
//!     }
//! }
//!
//! // in a handler, in the request's transaction:
//! state.jobs.enqueue_in(&db, SendReceipt { invoice_id }).await?;
//! ```
//!
//! The table is `public.rwfw_jobs` on Postgres and `rwfw_jobs` on SQLite, made by the core
//! migration `202612110001_create_rwfw_jobs`.

pub(crate) mod admin;
pub(crate) mod admin_groups;
mod context;
pub(crate) mod driver;
mod enqueue;
mod failures;
pub(crate) mod group;
pub(crate) mod maintenance;
pub(crate) mod panel;
pub(crate) mod registry;
pub(crate) mod run;
pub(crate) mod steps;
pub(crate) mod watch;
pub(crate) mod worker;

use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::scope::Scope;

pub use context::{CancelFlag, CancelReason, JobContext};
pub(crate) use enqueue::Prepared;
pub(crate) use enqueue::SchedulerHealth;
pub use enqueue::{JobConnection, Jobs};
pub use failures::{Failures, JobDetails, RetryError};
pub use group::{Batch, BatchEnqueued, Chain, ChainInfo};
#[doc(hidden)]
pub use registry::JobRegistration;
/// `#[job(name = "..", ..)]` on an `impl Job for T` block: see [`Job`].
pub use rwfw_macros::job;
pub use steps::JobStep;

/// The names of the jobs that are on in the app of `config` (their `when`): what
/// `rwfw_tauri::desktop::attach` refuses.
#[doc(hidden)]
pub fn __registered_jobs(config: &crate::config::AppConfig) -> Vec<&'static str> {
    inventory::iter::<JobRegistration>
        .into_iter()
        .filter(|registration| registration.when.is_none_or(|when| when(config)))
        .map(|registration| registration.name)
        .collect()
}
pub use worker::{Released, Worker, WorkerHandle};

/// The target of the queue's log lines.
pub(crate) const TARGET: &str = "rwfw::jobs";
/// The bus channel that wakes the workers; the message's id is the queue.
pub(crate) const CHANNEL: &str = "rwfw.jobs";
/// The framework's job that runs `on_dead`.
pub(crate) const DEAD_HOOK: &str = "rwfw.dead_hook";
/// The longest key.
pub(crate) const MAX_KEY: usize = 200;
/// The longest wait of a retry: 100 years, as good as never.
pub(crate) const MAX_DELAY: Duration = Duration::from_secs(100 * 365 * 86_400);
/// The longest timeout of an attempt.
pub(crate) const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 3600);
/// What `last_error` keeps.
pub(crate) const MAX_ERROR: usize = 4096;

/// A job: its args, serialized to JSON in its row, and what it does. `#[job(..)]` fills the
/// constants and `options`, and registers the type; written by hand, the type registers with
/// [`register!`](crate::jobs::register).
///
/// ```ignore
/// pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
///     const NAME: &'static str;
///     const HAS_ON_DEAD: bool = true;
///     fn options() -> JobOptions { JobOptions::default() }
///     fn key(&self) -> Option<String> { None }
///     fn run(self, ctx: JobContext) -> impl Future<Output = Result<(), JobError>> + Send;
///     fn on_dead(self, ctx: JobContext, failure: Failure)
///         -> impl Future<Output = Result<(), JobError>> + Send { async { Ok(()) } }
/// }
/// ```
///
/// `#[job]` sets `HAS_ON_DEAD = false` when the block has no `on_dead`; by hand the type keeps
/// `true` and gets the hook, which runs the default `on_dead` and does nothing.
pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The stable name in each row: `[a-z0-9_.:-]`, 1 to 100 bytes, `<module>.<job>` by
    /// convention. `rwfw.` belongs to the framework.
    const NAME: &'static str;
    /// Whether a dead job of this type enqueues the hook that runs [`on_dead`](Job::on_dead).
    const HAS_ON_DEAD: bool = true;
    /// Whether the type is on in an app, from its config (`#[job(when = path::to::fn)]`): an
    /// off type is not in the app's registry, its worker, its checks nor `enqueue_in`
    /// (`QueueError::Off`). `None`: always on.
    const WHEN: Option<fn(&crate::config::AppConfig) -> bool> = None;

    fn options() -> JobOptions {
        JobOptions::default()
    }

    /// The key of the dedupe rule; `None` hashes the args (canonical JSON, sha-256).
    fn key(&self) -> Option<String> {
        None
    }

    fn run(self, ctx: JobContext) -> impl Future<Output = Result<(), JobError>> + Send;

    /// Runs, as a job of its own (`rwfw.dead_hook`), when a job of this type becomes dead.
    fn on_dead(
        self,
        ctx: JobContext,
        failure: Failure,
    ) -> impl Future<Output = Result<(), JobError>> + Send {
        async move {
            let _ = (self, ctx, failure);
            Ok(())
        }
    }
}

/// Register a job type written by hand: `rwfw_core::jobs::register!(SendReceipt);`. `#[job]`
/// does it on its own.
#[macro_export]
#[doc(hidden)]
macro_rules! __rwfw_register_job {
    ($ty:ty) => {
        ::rwfw_core::__private::inventory::submit! {
            ::rwfw_core::jobs::JobRegistration::new::<$ty>(
                ::core::stringify!($ty),
                ::core::module_path!(),
            )
        }
    };
}

#[doc(inline)]
pub use crate::__rwfw_register_job as register;

/// Which rule keeps one job per key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Dedupe {
    /// Every enqueue makes a job.
    None,
    /// `unique = "pending"` or `"active"`.
    Unique(UniqueMode),
    /// `debounce`: runs `wait` after the last call of a burst, at most `max_wait` after the
    /// first.
    Debounce { wait: Duration, max_wait: Duration },
    /// `throttle`: one job per `period`; `drop` refuses the calls inside the window instead of
    /// merging them into the next slot.
    Throttle { period: Duration, drop: bool },
}

/// The two modes of `unique`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniqueMode {
    /// At most one waiting; one may run at the same time.
    Pending,
    /// Never two at once, and none waiting while one runs.
    Active,
}

impl UniqueMode {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            UniqueMode::Pending => "pending",
            UniqueMode::Active => "active",
        }
    }
}

/// A job type's options, from `#[job(..)]` or `fn options()`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct JobOptions {
    pub queue: &'static str,
    /// Higher runs first, within the queue.
    pub priority: i16,
    /// Runs in all, at least 1.
    pub attempts: u32,
    pub backoff: Duration,
    pub backoff_max: Duration,
    /// Each attempt's deadline, up to 24 h.
    pub timeout: Duration,
    pub dedupe: Dedupe,
    /// With `unique` or `debounce`: how long a dead job holds its key.
    pub after_dead: Option<Duration>,
    /// A job still waiting at `run_at + expire_after` becomes dead (`expired`).
    pub expire_after: Option<Duration>,
    /// The args never reach the log or the CLI, and leave the row when the job ends.
    pub sensitive: bool,
    /// The job runs with `Scope::unscoped(reason)`.
    pub unscoped: Option<&'static str>,
    pub max_snoozes: u32,
}

impl Default for JobOptions {
    fn default() -> Self {
        Self {
            queue: "default",
            priority: 0,
            attempts: 10,
            backoff: Duration::from_secs(15),
            backoff_max: Duration::from_secs(3600),
            timeout: Duration::from_secs(300),
            dedupe: Dedupe::None,
            after_dead: None,
            expire_after: None,
            sensitive: false,
            unscoped: None,
            max_snoozes: 100,
        }
    }
}

impl JobOptions {
    pub fn queue(mut self, queue: &'static str) -> Self {
        self.queue = queue;
        self
    }

    pub fn priority(mut self, priority: i16) -> Self {
        self.priority = priority;
        self
    }

    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts;
        self
    }

    pub fn backoff(mut self, backoff: Duration) -> Self {
        self.backoff = backoff;
        self
    }

    pub fn backoff_max(mut self, backoff_max: Duration) -> Self {
        self.backoff_max = backoff_max;
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn unique(mut self, mode: UniqueMode) -> Self {
        self.dedupe = Dedupe::Unique(mode);
        self
    }

    /// `max_wait` is 10 × `wait` when `None`.
    pub fn debounce(mut self, wait: Duration, max_wait: Option<Duration>) -> Self {
        let max_wait = max_wait.unwrap_or_else(|| wait.saturating_mul(10));
        self.dedupe = Dedupe::Debounce { wait, max_wait };
        self
    }

    pub fn throttle(mut self, period: Duration, drop: bool) -> Self {
        self.dedupe = Dedupe::Throttle { period, drop };
        self
    }

    pub fn after_dead(mut self, after_dead: Duration) -> Self {
        self.after_dead = Some(after_dead);
        self
    }

    pub fn expire_after(mut self, expire_after: Duration) -> Self {
        self.expire_after = Some(expire_after);
        self
    }

    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }

    pub fn unscoped(mut self, reason: &'static str) -> Self {
        self.unscoped = Some(reason);
        self
    }

    pub fn max_snoozes(mut self, max_snoozes: u32) -> Self {
        self.max_snoozes = max_snoozes;
        self
    }

    /// The checks `#[job]` makes when the code compiles, for a type written by hand: the boot
    /// runs them.
    pub(crate) fn check(&self, name: &str) -> Result<(), String> {
        if !crate::config::valid_queue_name(self.queue) {
            return Err(format!(
                "job `{name}`: queue name `{}` is not valid: use lower-case letters, digits, \
                 `_`, `.` and `-`, 1 to 64 bytes",
                self.queue
            ));
        }
        if self.attempts < 1 {
            return Err(format!("job `{name}`: attempts must be at least 1"));
        }
        if self.timeout.is_zero() || self.timeout > MAX_TIMEOUT {
            return Err(format!("job `{name}`: timeout must be between 1ms and 24h"));
        }
        if self.backoff.is_zero() || self.backoff_max < self.backoff {
            return Err(format!(
                "job `{name}`: backoff must be above 0 and backoff_max at least backoff"
            ));
        }
        if self.after_dead.is_some()
            && !matches!(self.dedupe, Dedupe::Unique(_) | Dedupe::Debounce { .. })
        {
            return Err(format!("job `{name}`: after_dead needs unique or debounce"));
        }
        match self.dedupe {
            Dedupe::Debounce { wait, max_wait } if wait.is_zero() || max_wait < wait => Err(
                format!("job `{name}`: debounce must be above 0 and max_wait at least debounce"),
            ),
            Dedupe::Throttle { period, .. } if period.is_zero() => {
                Err(format!("job `{name}`: throttle must be above 0"))
            }
            _ => Ok(()),
        }
    }
}

/// A job's id: the row's `id`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct JobId(pub i64);

impl JobId {
    pub fn get(self) -> i64 {
        self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<i64> for JobId {
    fn from(id: i64) -> Self {
        JobId(id)
    }
}

/// A job to enqueue, with options over its type's: `Enqueue::new(job).delay(..)`. A bare job
/// converts into one.
#[derive(Debug, Clone)]
#[must_use]
pub struct Enqueue<J> {
    pub(crate) job: J,
    pub(crate) delay: Option<Duration>,
    pub(crate) run_at: Option<DateTime<Utc>>,
    pub(crate) priority: Option<i16>,
    pub(crate) queue: Option<String>,
    pub(crate) attempts: Option<u32>,
    pub(crate) timeout: Option<Duration>,
    pub(crate) key: Option<String>,
    pub(crate) scope: Option<Scope>,
    pub(crate) expire_after: Option<Duration>,
    /// The scheduler's (R20): the schedule, its time, and whether the backlog brake applies.
    pub(crate) schedule: Option<String>,
    pub(crate) scheduled_for: Option<DateTime<Utc>>,
    pub(crate) brake: bool,
}

impl<J> Enqueue<J> {
    /// The options without the job, for an enqueue by name and args.
    pub(crate) fn with(job: J) -> Self {
        Self {
            job,
            delay: None,
            run_at: None,
            priority: None,
            queue: None,
            attempts: None,
            timeout: None,
            key: None,
            scope: None,
            expire_after: None,
            schedule: None,
            scheduled_for: None,
            brake: true,
        }
    }
}

impl<J> Enqueue<J> {
    /// The job and its options apart, for a group that keeps the options and the args.
    pub(crate) fn split(self) -> (J, Enqueue<()>) {
        let options = Enqueue {
            job: (),
            delay: self.delay,
            run_at: self.run_at,
            priority: self.priority,
            queue: self.queue,
            attempts: self.attempts,
            timeout: self.timeout,
            key: self.key,
            scope: self.scope,
            expire_after: self.expire_after,
            schedule: self.schedule,
            scheduled_for: self.scheduled_for,
            brake: self.brake,
        };
        (self.job, options)
    }
}

impl<J: Job> Enqueue<J> {
    pub fn new(job: J) -> Self {
        Self::with(job)
    }

    /// Run no sooner than `delay` from now (the database's clock).
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self.run_at = None;
        self
    }

    /// Run no sooner than `at`, a time on the app's clock.
    pub fn run_at(mut self, at: DateTime<Utc>) -> Self {
        self.run_at = Some(at);
        self.delay = None;
        self
    }

    pub fn priority(mut self, priority: i16) -> Self {
        self.priority = Some(priority);
        self
    }

    pub fn queue(mut self, queue: &str) -> Self {
        self.queue = Some(queue.to_string());
        self
    }

    /// Kept in the row; without it the type's count applies when the job runs.
    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = Some(attempts);
        self
    }

    /// Kept in the row; without it the type's timeout applies when the job runs.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// The key of the type's dedupe rule, over the type's.
    pub fn key(mut self, key: impl fmt::Display) -> Self {
        self.key = Some(key.to_string());
        self
    }

    /// The scope the job runs with, over the connection's.
    pub fn scope(mut self, scope: Scope) -> Self {
        self.scope = Some(scope);
        self
    }

    pub fn expire_after(mut self, expire_after: Duration) -> Self {
        self.expire_after = Some(expire_after);
        self
    }
}

impl<J: Job> From<J> for Enqueue<J> {
    fn from(job: J) -> Self {
        Enqueue::new(job)
    }
}

/// What an enqueue did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Enqueued {
    New(JobId),
    /// `unique` or `throttle_drop`: the key has a job; nothing changed.
    Duplicate(JobId),
    /// `debounce` or `throttle`: the waiting job took these args.
    Merged(JobId),
    /// `throttle_drop`: nothing went in.
    Throttled {
        until: DateTime<Utc>,
    },
    /// `after_dead`: a dead job holds the key.
    HeldByDead {
        dead: JobId,
        until: DateTime<Utc>,
    },
}

impl Enqueued {
    /// The job that has the args now, if any.
    pub fn id(&self) -> Option<JobId> {
        match self {
            Enqueued::New(id) | Enqueued::Duplicate(id) | Enqueued::Merged(id) => Some(*id),
            Enqueued::Throttled { .. } | Enqueued::HeldByDead { .. } => None,
        }
    }

    pub fn is_new(&self) -> bool {
        matches!(self, Enqueued::New(_))
    }
}

/// A job's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum JobState {
    Scheduled,
    Available,
    Running,
    Completed,
    Dead,
    Cancelled,
}

impl JobState {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "scheduled" => JobState::Scheduled,
            "available" => JobState::Available,
            "running" => JobState::Running,
            "completed" => JobState::Completed,
            "dead" => JobState::Dead,
            "cancelled" => JobState::Cancelled,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            JobState::Scheduled => "scheduled",
            JobState::Available => "available",
            JobState::Running => "running",
            JobState::Completed => "completed",
            JobState::Dead => "dead",
            JobState::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a job's row says, without its args.
#[derive(Debug, Clone)]
pub struct JobInfo {
    pub(crate) id: JobId,
    pub(crate) name: String,
    pub(crate) queue: String,
    pub(crate) state: JobState,
    pub(crate) attempt: u32,
    pub(crate) run_at: DateTime<Utc>,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) finished_at: Option<DateTime<Utc>>,
    pub(crate) tenant: String,
    pub(crate) user: Option<String>,
    pub(crate) last_error: Option<String>,
    pub(crate) dead_reason: Option<String>,
    pub(crate) priority: i16,
    pub(crate) schedule: Option<String>,
    pub(crate) scheduled_for: Option<DateTime<Utc>>,
}

impl JobInfo {
    pub fn id(&self) -> JobId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn queue(&self) -> &str {
        &self.queue
    }
    pub fn state(&self) -> JobState {
        self.state
    }
    /// The attempts counted so far.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }
    pub fn run_at(&self) -> DateTime<Utc> {
        self.run_at
    }
    pub fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }
    pub fn finished_at(&self) -> Option<DateTime<Utc>> {
        self.finished_at
    }
    /// The tenant the job runs with; `None` without one.
    pub fn tenant(&self) -> Option<&str> {
        (!self.tenant.is_empty()).then_some(self.tenant.as_str())
    }
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }
    /// `exhausted`, `fatal`, `expired`, `lost_too_often`, `undecodable`, `unknown_kind` or
    /// `off` (a type its `when` turns off).
    pub fn dead_reason(&self) -> Option<&str> {
        self.dead_reason.as_deref()
    }
    /// The schedule that enqueued the job (R20), `None` for a job enqueued by hand.
    pub fn schedule(&self) -> Option<&str> {
        self.schedule.as_deref()
    }
    /// The time of its schedule the job was for, `None` for a job enqueued by hand.
    pub fn scheduled_for(&self) -> Option<DateTime<Utc>> {
        self.scheduled_for
    }
    pub fn priority(&self) -> i16 {
        self.priority
    }
}

/// A queue's numbers (`state.jobs.stats()`). The counts stop at a cap.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct QueueStats {
    pub queue: String,
    pub scheduled: u64,
    pub available: u64,
    pub running: u64,
    pub dead: u64,
    /// How long the job at the head of the queue has waited.
    pub head_wait: Option<Duration>,
    pub paused: bool,
    /// The last heartbeat of a worker that serves the queue.
    pub worked_at: Option<DateTime<Utc>>,
}

/// Why a job became dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeadReason {
    /// No attempts left.
    Exhausted,
    /// `JobError::fatal`.
    Fatal,
    /// It was still waiting past `expire_after`.
    Expired,
    /// Lost its lease `jobs.max_losses` times.
    LostTooOften,
}

impl DeadReason {
    /// `exhausted`, `fatal`, `expired` or `lost_too_often`, as stored.
    pub fn as_str(&self) -> &'static str {
        match self {
            DeadReason::Exhausted => "exhausted",
            DeadReason::Fatal => "fatal",
            DeadReason::Expired => "expired",
            DeadReason::LostTooOften => "lost_too_often",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "exhausted" => DeadReason::Exhausted,
            "fatal" => DeadReason::Fatal,
            "expired" => DeadReason::Expired,
            "lost_too_often" => DeadReason::LostTooOften,
            _ => return None,
        })
    }
}

/// What `on_dead` learns of the death.
#[derive(Debug, Clone)]
pub struct Failure {
    pub(crate) reason: DeadReason,
    pub(crate) error: Option<String>,
    pub(crate) attempt: u32,
}

impl Failure {
    pub fn reason(&self) -> DeadReason {
        self.reason
    }
    /// The last error, as stored (4 KB at most).
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn attempt(&self) -> u32 {
        self.attempt
    }
}

/// What a job returns when it does not complete. Any error converts with `?`: it retries
/// after the backoff. It does not implement `std::error::Error`, so that `?` takes any error.
pub struct JobError {
    pub(crate) kind: ErrorKind,
}

pub(crate) enum ErrorKind {
    Error(anyhow::Error),
    RetryIn(Duration, anyhow::Error),
    Fatal(anyhow::Error),
    Snooze(Duration),
    Cancel(String),
    /// Back at `until` without spending an attempt nor a snooze: a budget or a rate limit that
    /// refused (`what` names it, `reason` says why), or [`JobError::wait_until`].
    Wait {
        until: DateTime<Utc>,
        what: Option<String>,
        reason: Option<&'static str>,
    },
}

impl JobError {
    /// Retry after `delay`, not the backoff: for a `Retry-After`. It spends an attempt.
    pub fn retry_in(delay: Duration, error: impl Into<anyhow::Error>) -> Self {
        Self {
            kind: ErrorKind::RetryIn(delay, error.into()),
        }
    }

    /// Dead now, with `on_dead`.
    pub fn fatal(error: impl Into<anyhow::Error>) -> Self {
        Self {
            kind: ErrorKind::Fatal(error.into()),
        }
    }

    /// Run again after `delay` without spending an attempt, up to the type's `max_snoozes`.
    pub fn snooze(delay: Duration) -> Self {
        Self {
            kind: ErrorKind::Snooze(delay),
        }
    }

    /// Run again at `at` without spending an attempt nor counting in `max_snoozes`: what a job
    /// refused by a budget or a rate limit does on its own. Each wait counts in the job's
    /// `waits`; past `jobs.max_waits` the job dies.
    pub fn wait_until(at: DateTime<Utc>) -> Self {
        Self {
            kind: ErrorKind::Wait {
                until: at,
                what: None,
                reason: None,
            },
        }
    }

    /// Stop for good, as `cancelled`: no alarm and no `on_dead` ("the invoice was deleted").
    pub fn cancel(reason: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Cancel(reason.into()),
        }
    }

    /// An error with this text.
    pub fn msg(message: impl fmt::Display + fmt::Debug + Send + Sync + 'static) -> Self {
        Self {
            kind: ErrorKind::Error(anyhow::Error::msg(message)),
        }
    }
}

impl<E: Into<anyhow::Error>> From<E> for JobError {
    fn from(error: E) -> Self {
        Self {
            kind: ErrorKind::Error(error.into()),
        }
    }
}

impl fmt::Debug for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Error(error) => write!(f, "JobError({error:?})"),
            ErrorKind::RetryIn(delay, error) => {
                write!(f, "JobError::retry_in({delay:?}, {error:?})")
            }
            ErrorKind::Fatal(error) => write!(f, "JobError::fatal({error:?})"),
            ErrorKind::Snooze(delay) => write!(f, "JobError::snooze({delay:?})"),
            ErrorKind::Cancel(reason) => write!(f, "JobError::cancel({reason:?})"),
            ErrorKind::Wait { until, .. } => write!(f, "JobError::wait_until({until})"),
        }
    }
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Error(error) | ErrorKind::RetryIn(_, error) | ErrorKind::Fatal(error) => {
                write!(f, "{error:#}")
            }
            ErrorKind::Snooze(delay) => write!(f, "snoozed for {}", human(*delay)),
            ErrorKind::Cancel(reason) => f.write_str(reason),
            ErrorKind::Wait { .. } => f.write_str(&self.kind.wait_message().unwrap_or_default()),
        }
    }
}

impl ErrorKind {
    /// `waiting for budget `x` until t (rate)`, as the job's history keeps it.
    pub(crate) fn wait_message(&self) -> Option<String> {
        let ErrorKind::Wait {
            until,
            what,
            reason,
        } = self
        else {
            return None;
        };
        let at = until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut message = match what {
            Some(what) => format!("waiting for {what} until {at}"),
            None => format!("waiting until {at}"),
        };
        if let Some(reason) = reason {
            message.push_str(&format!(" ({reason})"));
        }
        Some(message)
    }

    /// An error whose chain holds a budget's or a rate limit's refusal, as the worker treats it:
    /// a wait until the refusal's time, a plain error when the database failed, and a fatal one
    /// when it never passes. The `?` of an `anyhow::Result`, or `.context()`, keeps the refusal
    /// in the chain.
    pub(crate) fn of_refusal(error: anyhow::Error) -> Self {
        let refused = error
            .downcast_ref::<crate::budget::Refused>()
            .cloned()
            .or_else(|| {
                error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<crate::budget::Refused>().cloned())
            });
        if let Some(refused) = refused {
            return match refused.reason() {
                crate::budget::Reason::Unavailable => ErrorKind::Error(error),
                crate::budget::Reason::Impossible => ErrorKind::Fatal(error),
                reason => match refused.job_retry_at() {
                    Some(until) => ErrorKind::Wait {
                        until,
                        what: Some(format!("budget `{}`", refused.name())),
                        reason: Some(reason.as_str()),
                    },
                    None => ErrorKind::Error(error),
                },
            };
        }
        let limited = error
            .downcast_ref::<crate::limits::Limited>()
            .cloned()
            .or_else(|| {
                error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<crate::limits::Limited>().cloned())
            });
        if let Some(limited) = limited {
            if limited.is_unavailable() {
                return ErrorKind::Error(error);
            }
            return match limited.retry_after() {
                Some(wait) => ErrorKind::Wait {
                    until: crate::clock::now()
                        + chrono::Duration::from_std(wait).unwrap_or(chrono::Duration::MAX),
                    what: Some(format!("rate limit `{}`", limited.name())),
                    reason: None,
                },
                None => ErrorKind::Fatal(error),
            };
        }
        ErrorKind::Error(error)
    }
}

/// A service the app never provided ([`AppState::get`](crate::app::AppState::get)).
#[derive(Debug, Clone, thiserror::Error)]
#[error("service `{type_name}` was not provided; call RwfwApp::provide(..) in build_app")]
pub struct MissingService {
    pub(crate) type_name: &'static str,
}

/// What an enqueue, a status or a cancel can fail with.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum QueueError {
    #[error(
        "job args are {} KB; the limit is {} KB (jobs.max_args_bytes): store the data in a table \
         and pass its id",
        .size.div_ceil(1024),
        .limit / 1024
    )]
    ArgsTooLarge { size: usize, limit: usize },
    #[error("job key is longer than {MAX_KEY} bytes")]
    KeyTooLong,
    #[error(
        "queue `{0}` is not served by any job or by jobs.queues, so nothing would run this job"
    )]
    UnknownQueue(String),
    #[error(
        "this scope is unscoped (`{0}`); a job does not inherit an unscoped scope: give it \
         `.scope(..)` with the tenant, or declare the job `#[job(unscoped = \"..\")]`"
    )]
    Unscoped(&'static str),
    #[error(
        "this transaction has tenant {tenant}, and job `{job}` would run without one: enqueue \
         through the ScopedTransaction or the ScopedDb, or give `.scope(..)`"
    )]
    TenantMismatch { tenant: String, job: &'static str },
    #[error(
        "queue `{queue}` has about {} jobs waiting (jobs.max_backlog); enqueue refused. A loop \
         may be enqueueing (docs/JOBS.md#runaway)",
        thousands(*.waiting)
    )]
    Backlog { queue: String, waiting: u64 },
    #[error("the rwfw_jobs table is missing: run the app's `migrate` command")]
    NotMigrated,
    #[error("the rwfw_jobs table is older than this rwfw: run `migrate`")]
    Outdated,
    #[error(
        "two transactions enqueued unique jobs in opposite key order (deadlock); enqueue in key \
         order or use enqueue_many_in"
    )]
    Deadlock,
    #[error(
        "job `{0}` is not registered: declare it with #[job] or rwfw_core::jobs::register!, in a \
         crate the binary links"
    )]
    NotRegistered(&'static str),
    #[error("job `{name}` is off in this app: its `when` is false for the app's config")]
    Off { name: &'static str },
    #[error("job `{0}` is not registered in this binary")]
    UnknownJob(String),
    #[error("job args do not serialize: {0}")]
    Encode(#[source] serde_json::Error),
    #[error(
        "the chain is {bytes} bytes; jobs.max_args_bytes is {max}: keep the data in a table and \
         pass its id"
    )]
    ChainTooLarge { bytes: usize, max: usize },
    #[error("a chain has 1 to 100 steps; this one has {steps}")]
    ChainSteps { steps: usize },
    #[error(
        "the callbacks of the batch are {bytes} bytes; jobs.max_args_bytes is {max}: keep the \
         data in a table and pass its id"
    )]
    BatchTooLarge { bytes: usize, max: usize },
    #[error("{job}: {option} is more than 100 years, too far for a job of a chain or a batch")]
    TooFar {
        job: &'static str,
        option: &'static str,
    },
    #[error("batch name `{0}` is not valid: 1 to 100 of a-z, 0-9, `_`, `.`, `:` and `-`")]
    BatchName(String),
    #[error("{job}: {option} does not apply inside a chain or a batch")]
    NotInGroup {
        job: &'static str,
        option: &'static str,
    },
    #[error(transparent)]
    Database(sea_orm::DbErr),
}

impl QueueError {
    /// The error of a statement: a missing table and a deadlock get their own message.
    pub(crate) fn from_db(error: sea_orm::DbErr) -> Self {
        let text = error.to_string();
        // A column the binary writes and the table lacks: Postgres's 42703 ("column … of
        // relation rwfw_jobs does not exist"), SQLite's "no such column" or "has no column".
        let column = driver::sqlstate(&error).as_deref() == Some("42703")
            || (text.contains("column") && text.contains("does not exist"))
            || text.contains("no such column")
            || text.contains("has no column");
        if column {
            QueueError::Outdated
        } else if driver::is_missing_table(&text) {
            QueueError::NotMigrated
        } else if driver::sqlstate(&error).as_deref() == Some("40P01") {
            QueueError::Deadlock
        } else {
            QueueError::Database(error)
        }
    }
}

impl From<sea_orm::DbErr> for QueueError {
    fn from(error: sea_orm::DbErr) -> Self {
        QueueError::from_db(error)
    }
}

/// `1,000,000`.
pub(crate) fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `30s`, `5m`, `1h`, `2d`: the largest unit that divides, else seconds.
pub(crate) fn human(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs == 0 {
        return format!("{}ms", duration.as_millis());
    }
    if secs.is_multiple_of(86_400) {
        format!("{}d", secs / 86_400)
    } else if secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// The delay before attempt `attempt + 1`: `min(max, base × 2^min(attempt − 1, 20))`, with a
/// jitter of ±25%, in saturating arithmetic, and never past [`MAX_DELAY`], so the `run_at`
/// stays a time both databases can write.
pub(crate) fn backoff(base: Duration, max: Duration, attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(20);
    let raw = base
        .saturating_mul(1u32 << exponent)
        .min(max)
        .min(MAX_DELAY);
    let jitter = 0.75 + 0.5 * random_unit();
    Duration::try_from_secs_f64(raw.as_secs_f64() * jitter)
        .unwrap_or(raw)
        .min(MAX_DELAY)
}

/// A number in [0, 1), from a random uuid: enough for a jitter.
pub(crate) fn random_unit() -> f64 {
    let bytes = uuid::Uuid::new_v4();
    let value = u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("8 bytes"));
    (value >> 11) as f64 / (1u64 << 53) as f64
}

/// The text `last_error` keeps: each 0x00 becomes U+FFFD, since a Postgres TEXT cannot hold
/// it, and it is cut at 4 KB on a character boundary.
pub(crate) fn clean_error(text: &str) -> String {
    let text = text.replace('\0', "\u{FFFD}");
    if text.len() <= MAX_ERROR {
        return text;
    }
    let mut end = MAX_ERROR;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// The canonical JSON of `value`: keys sorted at every level, no spaces. The key of a job
/// without one is the sha-256 of this.
pub(crate) fn canonical_json(value: &serde_json::Value) -> String {
    fn write(value: &serde_json::Value, out: &mut String) {
        match value {
            serde_json::Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (index, key) in keys.into_iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(key).expect("a string serializes"));
                    out.push(':');
                    write(&map[key], out);
                }
                out.push('}');
            }
            serde_json::Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

#[cfg(test)]
mod tests;
