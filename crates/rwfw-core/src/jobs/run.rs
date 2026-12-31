//! One attempt of a claimed job: decode it, run it with its timeout and its stop signal, and
//! write the outcome, fenced by the run that claimed it. The worker spawns one per job; the
//! test harness awaits it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sea_orm::{ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbErr, TransactionTrait};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tracing::Instrument;

use super::context::{Blocking, CancelReason, ContextParts, JobContext, Stop};
use super::driver::{self, Back, BackDone, Claimed, Fence, dispatch};
use super::group::{self, End, Ended};
use super::registry::JobFuture;
use super::steps::{Mark, Steps};
use super::{
    DEAD_HOOK, DeadReason, ErrorKind, Failure, JobError, JobId, JobOptions, Jobs, QueueError,
    TARGET, backoff, clean_error, human,
};
use crate::app::AppState;
use crate::scope::{Scope, ScopedDb};

/// How long a job may ignore the abort of its timeout before it counts as blocking a thread.
const BLOCKED_GRACE: Duration = Duration::from_secs(10);
/// How often a closure of `ctx.spawn_blocking` past its timeout is reported.
const HELD_REPORT: Duration = Duration::from_secs(300);
/// The wait of args that do not decode, and how many times.
const UNDECODABLE_WAIT: Duration = Duration::from_secs(60);
const MAX_DECODE_FAILURES: i32 = 10;
/// The wait of a hook whose job type this binary does not know.
const HOOK_UNKNOWN_WAIT: Duration = Duration::from_secs(60);
/// The hook waits up to a day for a worker that knows its type.
const HOOK_MAX_SNOOZES: u32 = 1440;

/// How an attempt ended: what the harness reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Settled {
    Completed,
    Retrying,
    Snoozed,
    /// Back later for a budget or a rate limit, without spending an attempt.
    Waiting,
    Released,
    Cancelled,
    /// The reason, as stored.
    Dead(String),
    /// Another attempt owns the row: nothing was written.
    Fenced,
    /// The auto-fence aborted it, it ignored its timeout, or the outcome could not be written:
    /// the reaper takes the row when its lease lapses.
    Abandoned,
}

impl Settled {
    /// The end for a trace, and whether it is a failure: never the reason's text, which an app
    /// writes.
    fn in_a_word(&self) -> (&'static str, bool) {
        match self {
            Settled::Completed => ("completed", false),
            Settled::Retrying => ("retrying", true),
            Settled::Snoozed => ("snoozed", false),
            Settled::Waiting => ("waiting", false),
            Settled::Released => ("released", false),
            Settled::Cancelled => ("cancelled", false),
            Settled::Dead(_) => ("dead", true),
            Settled::Fenced => ("fenced", true),
            Settled::Abandoned => ("abandoned", true),
        }
    }
}

/// The jobs this process runs now: what the heartbeat renews and the auto-fence watches.
#[derive(Default)]
pub(crate) struct Live {
    jobs: Mutex<HashMap<i64, LiveJob>>,
}

struct LiveJob {
    runs: i32,
    stop: Stop,
    abort: Option<AbortHandle>,
    /// When the last confirmed heartbeat was sent; the claim at first.
    confirmed: Instant,
    /// The auto-fence aborted it: no outcome is written.
    fenced: Arc<AtomicBool>,
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, HashMap<i64, LiveJob>> {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn add(&self, id: i64, runs: i32, stop: Stop) -> Arc<AtomicBool> {
        let fenced = Arc::new(AtomicBool::new(false));
        self.lock().insert(
            id,
            LiveJob {
                runs,
                stop,
                abort: None,
                confirmed: Instant::now(),
                fenced: fenced.clone(),
            },
        );
        fenced
    }

    fn set_abort(&self, id: i64, runs: i32, abort: AbortHandle) {
        if let Some(job) = self.lock().get_mut(&id).filter(|job| job.runs == runs) {
            job.abort = Some(abort);
        }
    }

    /// Take the job out, if it is still this run.
    pub(crate) fn remove(&self, id: i64, runs: i32) {
        let mut jobs = self.lock();
        if jobs.get(&id).is_some_and(|job| job.runs == runs) {
            jobs.remove(&id);
        }
    }

    pub(crate) fn contains(&self, id: i64) -> bool {
        self.lock().contains_key(&id)
    }

    /// `(id, runs)` of each job.
    pub(crate) fn entries(&self) -> Vec<(i64, i32)> {
        self.lock()
            .iter()
            .map(|(id, job)| (*id, job.runs))
            .collect()
    }

    /// The heartbeat sent at `sent` renewed these.
    pub(crate) fn confirm(&self, ids: &[i64], sent: Instant) {
        let mut jobs = self.lock();
        for id in ids {
            if let Some(job) = jobs.get_mut(id) {
                job.confirmed = job.confirmed.max(sent);
            }
        }
    }

    pub(crate) fn fire(&self, id: i64, reason: CancelReason) {
        if let Some(job) = self.lock().get(&id) {
            job.stop.fire(reason);
        }
    }

    /// Abort every job's task, without an outcome: the worker halts.
    pub(crate) fn abort_all(&self) {
        for job in self.lock().values() {
            if let Some(abort) = &job.abort {
                abort.abort();
            }
        }
    }

    pub(crate) fn fire_all(&self, reason: CancelReason) {
        for job in self.lock().values() {
            job.stop.fire(reason);
        }
    }

    /// The auto-fence, on Postgres: a job whose last confirmed heartbeat was sent more than
    /// `lease − heartbeat` ago gets `LeaseMayBeLost`; past `lease`, it is aborted and leaves the
    /// set, and nothing is written for it. The ids aborted.
    pub(crate) fn fence(&self, now: Instant, lease: Duration, heartbeat: Duration) -> Vec<i64> {
        let mut jobs = self.lock();
        let mut aborted = Vec::new();
        jobs.retain(|id, job| {
            let since = now.saturating_duration_since(job.confirmed);
            if since >= lease {
                job.fenced.store(true, Ordering::Release);
                job.stop.fire(CancelReason::LeaseMayBeLost);
                if let Some(abort) = &job.abort {
                    abort.abort();
                }
                aborted.push(*id);
                false
            } else {
                if since >= lease.saturating_sub(heartbeat) {
                    job.stop.fire(CancelReason::LeaseMayBeLost);
                }
                true
            }
        });
        aborted
    }
}

/// What runs the attempts of one worker (or of the harness).
/// Told of a job that went back to `scheduled`: its queue and how long until it is due.
pub(crate) type OnScheduled = Arc<dyn Fn(&str, Duration) + Send + Sync>;

pub(crate) struct Runner {
    pub(crate) state: AppState,
    /// Transitions: the worker's control pool on Postgres, the app's pool on SQLite.
    pub(crate) control: DatabaseConnection,
    /// The pool of `ctx.db()` on Postgres; `None` on SQLite.
    pub(crate) jobs_pool: Option<DatabaseConnection>,
    pub(crate) worker_id: String,
    pub(crate) live: Live,
    /// Step 5 of the shutdown: abort what still runs and give it back.
    pub(crate) deadline: watch::Sender<bool>,
    /// The ids given back by the shutdown.
    pub(crate) released: Mutex<Vec<i64>>,
    /// A job went back to `scheduled` in this queue, due after this long: the worker wakes then.
    pub(crate) on_scheduled: Option<OnScheduled>,
}

/// How the job's future ended.
enum Ran {
    Returned(Result<(), JobError>),
    Panicked(String),
    TimedOut(Duration),
    /// The shutdown's deadline aborted it.
    Aborted,
    /// The auto-fence aborted it, or it ignored its timeout: nothing is written.
    Abandoned,
}

/// An outcome to write.
#[derive(Debug, Clone)]
enum Transition {
    Complete,
    Back {
        back: Back,
        settled: Settled,
        /// From now, for the worker's timer; `None` when it does not wake this process.
        due: Option<Duration>,
    },
    Dead {
        reason: &'static str,
        error: String,
        hook: bool,
    },
    Cancel {
        reason: String,
    },
}

impl Transition {
    fn with_error(self, error: String) -> Self {
        match self {
            Transition::Back {
                mut back,
                settled,
                due,
            } => {
                back.error = Some(error);
                Transition::Back { back, settled, due }
            }
            Transition::Dead { reason, hook, .. } => Transition::Dead {
                reason,
                error,
                hook,
            },
            Transition::Cancel { .. } => Transition::Cancel { reason: error },
            Transition::Complete => Transition::Complete,
        }
    }
}

/// What an attempt runs: the job's `run`, or the `on_dead` of a hook.
struct Plan<'a> {
    claimed: &'a Claimed,
    name: &'static str,
    options: &'a JobOptions,
    /// Whether this job's death enqueues the hook.
    hook: bool,
    scope: Scope,
    /// A hook of a sensitive job: the dead row's args leave once the hook completes.
    clear_args: Option<(i64, i32)>,
}

impl Runner {
    pub(crate) fn new(
        state: AppState,
        control: DatabaseConnection,
        jobs_pool: Option<DatabaseConnection>,
        worker_id: String,
    ) -> Self {
        let (deadline, _) = watch::channel(false);
        Self {
            state,
            control,
            jobs_pool,
            worker_id,
            live: Live::default(),
            deadline,
            released: Mutex::new(Vec::new()),
            on_scheduled: None,
        }
    }

    fn jobs(&self) -> &Jobs {
        &self.state.jobs
    }

    fn now(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.state.jobs.now()
    }

    /// Run one claimed job and write its outcome.
    pub(crate) async fn attempt(self: Arc<Self>, claimed: Claimed) -> Settled {
        let stop = Stop::new();
        let fenced = self.live.add(claimed.id, claimed.runs, stop.clone());
        let wait_ms = (claimed.attempted_at - claimed.run_at)
            .num_milliseconds()
            .max(0);
        let trace = self
            .state
            .tracer
            .attempt(claimed.trace.as_deref(), &claimed.tenant);
        if !trace.follows() {
            self.keep_trace(&claimed, &trace.traceparent()).await;
        }
        // At `ERROR`, as the request's: a level of `warn` keeps the number on what it lets through.
        let span = tracing::error_span!(
            target: TARGET,
            "job",
            trace = %trace.id(),
            job.name = %claimed.name,
            job.id = claimed.id,
            job.queue = %claimed.queue,
            job.attempt = claimed.attempt,
            job.tenant = %claimed.tenant,
            job.wait_ms = wait_ms,
            job.outcome = tracing::field::Empty,
            job.run_ms = tracing::field::Empty,
        );
        let started = Instant::now();
        let settled = trace
            .scope(self.attempt_inner(&claimed, stop, fenced))
            .instrument(span.clone())
            .await;
        self.live.remove(claimed.id, claimed.runs);
        span.record("job.outcome", tracing::field::debug(&settled));
        span.record("job.run_ms", started.elapsed().as_millis() as u64);
        let (outcome, failed) = settled.in_a_word();
        span.in_scope(|| {
            trace.end(
                &claimed.name,
                &claimed.queue,
                claimed.id,
                claimed.attempt,
                outcome,
                failed,
            );
        });
        settled
    }

    /// Give the row of a job of the scheduler, of a command or of an older version the trace of
    /// its first attempt: the others, its `on_dead` and `jobs show` have the same number.
    async fn keep_trace(&self, claimed: &Claimed, trace: &str) {
        let conn = &self.control;
        let kept = dispatch!(conn, keep_trace(conn, claimed.id, claimed.runs, trace));
        if let Err(error) = kept {
            tracing::debug!(
                target: TARGET,
                "job #{}: its row did not keep the trace: {error}",
                claimed.id
            );
        }
    }

    async fn attempt_inner(
        &self,
        claimed: &Claimed,
        stop: Stop,
        fenced: Arc<AtomicBool>,
    ) -> Settled {
        tracing::debug!(target: TARGET, "job claimed");
        if claimed.name == DEAD_HOOK {
            return self.hook(claimed, stop, fenced).await;
        }
        let registry = self.jobs().registry().clone();
        let Some(job_type) = registry.get(&claimed.name) else {
            // Only the harness's `perform` claims by id; the worker claims known names.
            tracing::warn!(
                target: TARGET,
                "job #{} has the name `{}`, which this binary does not know; it waits 60s",
                claimed.id,
                claimed.name
            );
            return self
                .write(
                    claimed,
                    back_later(UNDECODABLE_WAIT, Settled::Snoozed, true, None),
                )
                .await;
        };
        let options = &job_type.options;
        let registration = job_type.registration;
        if let Some(expires_at) = claimed.expires_at
            && expires_at < self.state.clock.now()
        {
            let transition = Transition::Dead {
                reason: DeadReason::Expired.as_str(),
                error: format!("expired at {expires_at} before it ran"),
                hook: registration.has_on_dead,
            };
            return self.write(claimed, transition).await;
        }
        let scope = match restore_scope(claimed, options.unscoped) {
            Ok(scope) => scope,
            Err(error) => {
                let transition = Transition::Dead {
                    reason: DeadReason::Fatal.as_str(),
                    error,
                    hook: false,
                };
                return self.write(claimed, transition).await;
            }
        };
        let Some(args) = claimed.args.clone() else {
            return self
                .undecodable(claimed, "the row has no args".to_string())
                .await;
        };
        let plan = Plan {
            claimed,
            name: registration.name,
            options,
            hook: registration.has_on_dead,
            scope,
            clear_args: None,
        };
        let run = registration.run;
        self.run_plan(plan, stop, fenced, move |ctx| run(args, ctx))
            .await
    }

    /// The hook of a dead job: run the type's `on_dead` with the dead row's args.
    async fn hook(&self, claimed: &Claimed, stop: Stop, fenced: Arc<AtomicBool>) -> Settled {
        let target = claimed.args.as_ref().and_then(|args| {
            Some((
                args.get("dead_id")?.as_i64()?,
                i32::try_from(args.get("runs")?.as_i64()?).ok()?,
            ))
        });
        let Some((dead_id, runs)) = target else {
            let transition = Transition::Dead {
                reason: "undecodable",
                error: "the hook's args are not {dead_id, runs}".into(),
                hook: false,
            };
            return self.write(claimed, transition).await;
        };
        let control = &self.control;
        let row = match dispatch!(control, dead_for_hook(control, dead_id, runs)) {
            Ok(row) => row,
            Err(error) => {
                let options = hook_options(None);
                let transition = self.retry_or_dead(
                    claimed,
                    &options,
                    None,
                    format!("the dead job could not be read: {error}"),
                    false,
                );
                return self.write(claimed, transition).await;
            }
        };
        let Some(row) = row else {
            tracing::warn!(
                target: TARGET,
                "the on_dead hook of job #{dead_id} found no dead row (retried or purged); \
                 on_dead does not run"
            );
            return self.write(claimed, Transition::Complete).await;
        };
        let registry = self.jobs().registry().clone();
        let Some(job_type) = registry.get(&row.name) else {
            let options = hook_options(None);
            if claimed.snoozes as u32 >= options.max_snoozes {
                let transition = Transition::Dead {
                    reason: DeadReason::Exhausted.as_str(),
                    error: format!(
                        "no worker knew job `{}` for a day; its on_dead did not run",
                        row.name
                    ),
                    hook: false,
                };
                return self.write(claimed, transition).await;
            }
            return self
                .write(
                    claimed,
                    back_later(
                        HOOK_UNKNOWN_WAIT,
                        Settled::Snoozed,
                        true,
                        Some(format!("this binary does not know job `{}`", row.name)),
                    )
                    .snooze(),
                )
                .await;
        };
        let options = hook_options(Some(&job_type.options));
        let Some(args) = row.args.clone() else {
            tracing::warn!(
                target: TARGET,
                "the dead job #{dead_id} has no args; its on_dead does not run"
            );
            return self.write(claimed, Transition::Complete).await;
        };
        let scope = match restore_scope(claimed, job_type.options.unscoped) {
            Ok(scope) => scope,
            Err(error) => {
                let transition = Transition::Dead {
                    reason: DeadReason::Fatal.as_str(),
                    error,
                    hook: false,
                };
                return self.write(claimed, transition).await;
            }
        };
        let failure = Failure {
            reason: row
                .dead_reason
                .as_deref()
                .and_then(DeadReason::parse)
                .unwrap_or(DeadReason::Exhausted),
            error: row.last_error.clone(),
            attempt: row.attempt.max(0) as u32,
        };
        let plan = Plan {
            claimed,
            name: DEAD_HOOK,
            options: &options,
            hook: false,
            scope,
            clear_args: (row.sensitive || row.chain_sensitive).then_some((dead_id, runs)),
        };
        let on_dead = job_type.registration.on_dead;
        self.run_plan(plan, stop, fenced, move |ctx| on_dead(args, ctx, failure))
            .await
    }

    /// Run the future `start` makes, and write what it gave.
    async fn run_plan(
        &self,
        plan: Plan<'_>,
        stop: Stop,
        fenced: Arc<AtomicBool>,
        start: impl FnOnce(JobContext) -> Result<JobFuture, serde_json::Error>,
    ) -> Settled {
        let claimed = plan.claimed;
        let blocking = Arc::new(Blocking::default());
        let db = ScopedDb::for_job(
            plan.scope.clone(),
            self.jobs_pool.clone(),
            self.state.db.clone(),
        );
        let max_attempts = claimed
            .max_attempts
            .map(|attempts| attempts.max(1) as u32)
            .unwrap_or(plan.options.attempts);
        let timeout = claimed
            .timeout_ms
            .map(|ms| Duration::from_millis(ms.max(1) as u64))
            .unwrap_or(plan.options.timeout);
        let ctx = JobContext::new(ContextParts {
            runs: claimed.runs,
            control: self.control.clone(),
            chain: claimed.chain.as_ref().and_then(group::ChainInfo::of),
            batch: claimed.batch.clone(),
            worker: self.worker_id.clone(),
            steps: Steps::new(
                claimed.steps.as_ref(),
                plan.options,
                plan.name == DEAD_HOOK,
                self.jobs().config().max_args_bytes,
            ),
            deadline: std::time::Instant::now() + timeout,
            state: self.state.clone(),
            db: db.clone(),
            id: JobId(claimed.id),
            name: plan.name,
            queue: claimed.queue.clone(),
            attempt: claimed.attempt.max(1) as u32,
            max_attempts,
            enqueued_at: claimed.created_at,
            schedule: claimed.schedule.clone(),
            scheduled_for: claimed.scheduled_for,
            stop: stop.clone(),
            blocking: blocking.clone(),
        });
        // The runner keeps a handle of its own: `start` takes the context.
        let probe = ctx.clone();
        let future = match start(ctx) {
            Ok(future) => future,
            Err(error) => {
                // serde quotes the value it could not read.
                let sensitive = plan.options.sensitive || plan.clear_args.is_some();
                let error = match sensitive {
                    true => "the job is sensitive, so the reason is left out".to_string(),
                    false => error.to_string(),
                };
                return self.undecodable(claimed, error).await;
            }
        };
        let timeout_at = Instant::now() + timeout;
        let ran = self.execute(&plan, future, timeout, &stop, &fenced).await;
        if matches!(ran, Ran::Abandoned) {
            rollback(&db).await;
            return Settled::Abandoned;
        }
        let held_past_deadline = self.hold(&plan, timeout_at, &blocking).await;
        // What the steps decided inside the run stands over what the run returned (R29).
        let mark = probe.steps().finish();
        // A step was recorded: the row's counts started again, and this attempt is the first. With
        // the answer to its commit lost it may have been: that is worth one attempt past the last,
        // and no more, before the job dies for it.
        let maybe = probe.steps().unsure() && claimed.attempt.max(1) as u32 <= max_attempts;
        let fresh = (probe.steps().progressed() || maybe).then(|| claimed.after_a_step());
        let plan = Plan {
            claimed: fresh.as_ref().unwrap_or(claimed),
            ..plan
        };
        let claimed = plan.claimed;
        if mark.is_none()
            && let Ran::Returned(Ok(())) = ran
        {
            return self.complete(&plan, &db).await;
        }
        rollback(&db).await;
        let shutdown = stop.reason() == Some(CancelReason::Shutdown) || held_past_deadline;
        if let Some(mark) = mark
            && let Some(transition) =
                self.marked(&plan, mark, &ran, &stop, shutdown, held_past_deadline)
        {
            return self.write(claimed, transition).await;
        }
        // A refusal of a budget or a rate limit in the error's chain is a wait.
        let ran = match ran {
            Ran::Returned(Err(JobError {
                kind: ErrorKind::Error(error),
            })) => Ran::Returned(Err(JobError {
                // A job that asked for `ctx.authz()` and was refused (R33) will not be allowed by
                // trying again: it is dead now, as with `JobError::fatal`.
                kind: if probe.asked_authz() && crate::authz::points::is_refusal(&error) {
                    ErrorKind::Fatal(error)
                } else {
                    ErrorKind::of_refusal(error)
                },
            })),
            other => other,
        };
        let waits = match &ran {
            Ran::Returned(Err(JobError {
                kind: ErrorKind::Wait { .. },
            })) if !shutdown => Some(dispatch!(&self.control, waits(&self.control, claimed.id))),
            _ => None,
        };
        let transition = match ran {
            Ran::Returned(Err(JobError {
                kind: ErrorKind::Fatal(error),
            })) => {
                if shutdown && held_past_deadline {
                    self.release(claimed, true)
                } else {
                    Transition::Dead {
                        reason: DeadReason::Fatal.as_str(),
                        error: clean_error(&format!("{error:#}")),
                        hook: plan.hook,
                    }
                }
            }
            Ran::Returned(Err(JobError {
                kind: ErrorKind::Cancel(reason),
            })) => Transition::Cancel {
                reason: clean_error(&reason),
            },
            Ran::Aborted => self.release(claimed, held_past_deadline || blocking.running() > 0),
            _ if shutdown => self.release(claimed, held_past_deadline || blocking.running() > 0),
            Ran::Returned(Err(JobError {
                kind: ErrorKind::Error(error),
            })) => self.retry_or_dead(claimed, plan.options, None, format!("{error:#}"), plan.hook),
            Ran::Returned(Err(JobError {
                kind: ErrorKind::RetryIn(delay, error),
            })) => self.retry_or_dead(
                claimed,
                plan.options,
                Some(delay),
                format!("{error:#}"),
                plan.hook,
            ),
            Ran::Returned(Err(JobError {
                kind: kind @ ErrorKind::Wait { .. },
            })) => self.wait_or_dead(claimed, &kind, waits, plan.options, plan.hook),
            Ran::Returned(Err(JobError {
                kind: ErrorKind::Snooze(delay),
            })) => {
                if claimed.snoozes as u32 >= plan.options.max_snoozes {
                    self.retry_or_dead(
                        claimed,
                        plan.options,
                        None,
                        format!(
                            "snoozed {} times (max_snoozes); a snooze now counts as a failure",
                            claimed.snoozes
                        ),
                        plan.hook,
                    )
                } else {
                    back_later(delay, Settled::Snoozed, true, None).snooze()
                }
            }
            Ran::Panicked(message) => self.retry_or_dead(
                claimed,
                plan.options,
                None,
                format!("panicked: {message}"),
                plan.hook,
            ),
            Ran::TimedOut(after) => self.retry_or_dead(
                claimed,
                plan.options,
                None,
                format!("timed out after {}", human(after)),
                plan.hook,
            ),
            Ran::Returned(Ok(())) | Ran::Abandoned => unreachable!("handled above"),
        };
        self.write(claimed, transition).await
    }

    /// The transition of what the steps decided inside the run, or `None` when what the run gave
    /// says it better: the shutdown aborted it, or it failed with a reason of its own after it left
    /// a step halfway.
    fn marked(
        &self,
        plan: &Plan<'_>,
        mark: Mark,
        ran: &Ran,
        stop: &Stop,
        shutdown: bool,
        held_past_deadline: bool,
    ) -> Option<Transition> {
        let claimed = plan.claimed;
        if matches!(ran, Ran::Aborted | Ran::Abandoned) {
            return None;
        }
        // A blocking closure of the job still runs: nobody else takes the row before the lease ends.
        if held_past_deadline {
            return Some(self.release(claimed, true));
        }
        match mark {
            Mark::Sleep(until) => {
                let now = self.now().unwrap_or_else(chrono::Utc::now);
                let wait = (until - now)
                    .to_std()
                    .unwrap_or(Duration::ZERO)
                    .min(super::MAX_DELAY);
                tracing::debug!(target: TARGET, "job #{} sleeps until {until}", claimed.id);
                let mut transition = back_later(wait, Settled::Waiting, false, None);
                if let Transition::Back { back, .. } = &mut transition {
                    back.sleep = true;
                }
                Some(transition)
            }
            Mark::Refused(why) => Some(Transition::Dead {
                reason: DeadReason::Fatal.as_str(),
                error: clean_error(&why),
                hook: plan.hook,
            }),
            Mark::Stopped if stop.reason() == Some(CancelReason::CancelRequested) => {
                Some(Transition::Cancel {
                    reason: "cancel requested".to_string(),
                })
            }
            Mark::Stopped if stop.reason() == Some(CancelReason::Shutdown) => {
                Some(self.release(claimed, false))
            }
            // Another attempt has the row: the fence refuses this write, and says so in the log.
            Mark::Stopped | Mark::Lost => Some(self.given_back(claimed, false)),
            Mark::Failed(why) => match ran {
                Ran::Returned(Ok(())) if shutdown => Some(self.release(claimed, false)),
                Ran::Returned(Ok(())) => {
                    Some(self.retry_or_dead(claimed, plan.options, None, why, plan.hook))
                }
                _ => None,
            },
        }
    }

    /// Run the job's future in a task of its own, within the app's clock, with its timeout and
    /// the shutdown's deadline.
    async fn execute(
        &self,
        plan: &Plan<'_>,
        future: JobFuture,
        timeout: Duration,
        stop: &Stop,
        fenced: &AtomicBool,
    ) -> Ran {
        let claimed = plan.claimed;
        let clock = self.state.clock.clone();
        let mut task = tokio::spawn(crate::trace::carry(clock.scope(future)).in_current_span());
        let abort = task.abort_handle();
        self.live.set_abort(claimed.id, claimed.runs, abort.clone());
        let mut deadline = self.deadline.subscribe();
        let joined = tokio::select! {
            joined = &mut task => joined,
            _ = tokio::time::sleep(timeout) => {
                stop.timed_out();
                abort.abort();
                return match tokio::time::timeout(BLOCKED_GRACE, &mut task).await {
                    Ok(_) => Ran::TimedOut(timeout),
                    Err(_) => {
                        tracing::error!(
                            target: TARGET,
                            "job #{} ({}) ignored its timeout for {}s; it is blocking a thread: \
                             move it to ctx.spawn_blocking",
                            claimed.id,
                            plan.name,
                            BLOCKED_GRACE.as_secs()
                        );
                        self.live.remove(claimed.id, claimed.runs);
                        let _ = task.await;
                        Ran::Abandoned
                    }
                };
            }
            _ = passed(&mut deadline) => {
                abort.abort();
                let _ = tokio::time::timeout(Duration::from_millis(500), &mut task).await;
                return Ran::Aborted;
            }
        };
        match joined {
            Ok(result) => Ran::Returned(result),
            Err(error) if error.is_panic() => Ran::Panicked(panic_message(error.into_panic())),
            Err(_) if fenced.load(Ordering::Acquire) => Ran::Abandoned,
            Err(_) => Ran::Aborted,
        }
    }

    /// Hold the slot and the lease while a closure of `ctx.spawn_blocking` runs. True when the
    /// shutdown's deadline came first.
    async fn hold(&self, plan: &Plan<'_>, timeout_at: Instant, blocking: &Blocking) -> bool {
        if blocking.running() == 0 {
            return false;
        }
        let mut deadline = self.deadline.subscribe();
        loop {
            tokio::select! {
                _ = blocking.idle() => return false,
                _ = passed(&mut deadline) => return true,
                _ = tokio::time::sleep(HELD_REPORT) => {
                    if Instant::now() > timeout_at {
                        tracing::error!(
                            target: TARGET,
                            "job #{} ({}) is past its timeout inside ctx.spawn_blocking; its slot \
                             and lease stay held",
                            plan.claimed.id,
                            plan.name
                        );
                    }
                }
            }
        }
    }

    /// `run` returned `Ok`: the completion goes in the job's transaction when it has one.
    async fn complete(&self, plan: &Plan<'_>, db: &ScopedDb) -> Settled {
        let claimed = plan.claimed;
        let Some(tx) = db.take_transaction().await else {
            let settled = self.write(claimed, Transition::Complete).await;
            if settled == Settled::Completed
                && let Some((dead_id, runs)) = plan.clear_args
            {
                let control = &self.control;
                if let Err(error) = dispatch!(control, clear_dead_args(control, dead_id, runs)) {
                    tracing::warn!(
                        target: TARGET,
                        "the args of the dead job #{dead_id} could not be cleared: {error}"
                    );
                }
            }
            return settled;
        };
        match self.complete_in(&tx, plan).await {
            Ok(true) => match tx.commit().await {
                Ok(()) => {
                    tracing::debug!(target: TARGET, "job completed");
                    Settled::Completed
                }
                Err(error) => self.commit_failed(plan, error).await,
            },
            Ok(false) => {
                let _ = tx.rollback().await;
                self.fenced(claimed)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                self.commit_failed(plan, error).await
            }
        }
    }

    async fn complete_in(&self, tx: &DatabaseTransaction, plan: &Plan<'_>) -> Result<bool, DbErr> {
        if plan.claimed.grouped() {
            group::lock_timeout(tx).await?;
        }
        if !self.complete_row(tx, plan.claimed).await? {
            return Ok(false);
        }
        if let Some((dead_id, runs)) = plan.clear_args {
            dispatch!(tx, clear_dead_args(tx, dead_id, runs))?;
        }
        Ok(true)
    }

    /// The completion's statement and, for a chain step or a batch member, what follows from it:
    /// the next step, the count. False when the fence found no row.
    async fn complete_row(
        &self,
        conn: &impl ConnectionTrait,
        claimed: &Claimed,
    ) -> Result<bool, DbErr> {
        let fence = self.fence_of(claimed);
        let delete = self.jobs().config().retention.completed_hours == 0;
        let now = self.now();
        let count = claimed.batch.is_some();
        let Some(cancel_requested) = dispatch!(conn, complete(conn, &fence, delete, count, now))?
        else {
            return Ok(false);
        };
        if claimed.grouped() {
            self.settle(conn, claimed, End::Completed { cancel_requested })
                .await?;
        }
        Ok(true)
    }

    async fn settle(
        &self,
        conn: &impl ConnectionTrait,
        claimed: &Claimed,
        end: End,
    ) -> Result<(), DbErr> {
        group::settle(
            self.jobs(),
            conn,
            Ended {
                id: claimed.id,
                end,
                chain: claimed.chain.as_ref(),
                batch: claimed.batch.as_deref(),
            },
            false,
        )
        .await
        .map(|_| ())
    }

    /// The transaction of a grouped completion without `ctx.db()`: on the jobs pool on Postgres,
    /// where the job holds no connection of it, and on the one connection of SQLite. Never a
    /// scope's transaction nor another pool.
    async fn begin_grouped(&self) -> Result<DatabaseTransaction, DbErr> {
        let pool = self.jobs_pool.as_ref().unwrap_or(&self.control);
        let tx = pool.begin().await?;
        group::lock_timeout(&tx).await?;
        Ok(tx)
    }

    /// The transaction of a transition that may change a row of a group: the jobs pool and a
    /// lock timeout when it does, the control pool (shared with the claims) when it does not.
    async fn begin_transition(&self, claimed: &Claimed) -> Result<DatabaseTransaction, DbErr> {
        if claimed.grouped() {
            self.begin_grouped().await
        } else {
            self.control.begin().await
        }
    }

    /// The completion or the commit of `ctx.db()` failed: the outcome is an `Err`.
    async fn commit_failed(&self, plan: &Plan<'_>, error: DbErr) -> Settled {
        // A lock the completion of a chain step or a batch member could not get (the batch row,
        // a deadlock): not the job's fault, so it goes back with its attempt given back, up to
        // `max_releases` as any release.
        if plan.claimed.grouped() && driver::is_lock_error(&error) {
            tracing::warn!(
                target: TARGET,
                "job #{} ({}) returned Ok, but its completion could not get a lock; it goes back: \
                 {error}",
                plan.claimed.id,
                plan.name
            );
            let transition = self.release(plan.claimed, false);
            return self.write(plan.claimed, transition).await;
        }
        tracing::warn!(
            target: TARGET,
            "job #{} ({}) returned Ok, but its transaction did not commit: {error}",
            plan.claimed.id,
            plan.name
        );
        let transition = self.retry_or_dead(
            plan.claimed,
            plan.options,
            None,
            format!("the job returned Ok, but its transaction did not commit: {error}"),
            plan.hook,
        );
        self.write(plan.claimed, transition).await
    }

    /// Retry after the backoff (or `delay`), or dead when no attempt is left.
    /// A wait for a budget or a rate limit: back at its time with the attempt given back, unless
    /// the job already waited `jobs.max_waits` times. When `waits` cannot be read, a plain
    /// failure: on a schema without the column (the `migrate` that did not run), with the way out.
    fn wait_or_dead(
        &self,
        claimed: &Claimed,
        kind: &ErrorKind,
        waits: Option<Result<i64, DbErr>>,
        options: &JobOptions,
        hook: bool,
    ) -> Transition {
        let ErrorKind::Wait { until, what, .. } = kind else {
            unreachable!("a wait");
        };
        let waited = match waits {
            Some(Ok(waited)) => waited,
            Some(Err(error)) => {
                let text = error.to_string();
                let old = text.contains("waits")
                    && (text.contains("does not exist")
                        || text.contains("no such column")
                        || text.contains("has no column"));
                let message = if old {
                    "the rwfw_jobs table is older than this rwfw: run `migrate`".to_string()
                } else {
                    format!("could not read how many times the job waited: {text}")
                };
                tracing::error!(target: TARGET, "job #{} cannot wait: {message}", claimed.id);
                return self.retry_or_dead(claimed, options, None, message, hook);
            }
            None => 0,
        };
        let max = self.jobs().config().max_waits;
        if waited >= i64::from(max) {
            let what = what
                .as_deref()
                .map_or(String::new(), |what| format!(" for {what}"));
            return Transition::Dead {
                reason: DeadReason::Exhausted.as_str(),
                error: clean_error(&format!("waited {waited} times{what} (jobs.max_waits)")),
                hook,
            };
        }
        let now = self.now().unwrap_or_else(chrono::Utc::now);
        let wait = (*until - now).to_std().unwrap_or(Duration::ZERO);
        let message = kind.wait_message().unwrap_or_default();
        tracing::debug!(target: TARGET, "job #{}: {message}", claimed.id);
        let mut transition = back_later(wait, Settled::Waiting, true, Some(clean_error(&message)));
        if let Transition::Back { back, .. } = &mut transition {
            back.wait = true;
        }
        transition
    }

    fn retry_or_dead(
        &self,
        claimed: &Claimed,
        options: &JobOptions,
        delay: Option<Duration>,
        error: String,
        hook: bool,
    ) -> Transition {
        let error = clean_error(&error);
        let max = claimed
            .max_attempts
            .map(|attempts| attempts.max(1) as u32)
            .unwrap_or(options.attempts);
        let attempt = claimed.attempt.max(1) as u32;
        if attempt >= max {
            return Transition::Dead {
                reason: DeadReason::Exhausted.as_str(),
                error,
                hook,
            };
        }
        let delay = delay.unwrap_or_else(|| backoff(options.backoff, options.backoff_max, attempt));
        tracing::warn!(
            target: TARGET,
            "job #{} failed (attempt {attempt} of {max}); retry in {}: {error}",
            claimed.id,
            human(delay)
        );
        Transition::Back {
            back: Back {
                available: false,
                delay_secs: delay.as_secs_f64(),
                after_lease_secs: None,
                floor_after_lease_secs: None,
                lost: false,
                error: Some(error),
                give_back: false,
                snooze: false,
                wait: false,
                release: false,
                decode_failure: false,
                sleep: false,
            },
            settled: Settled::Retrying,
            due: Some(delay),
        }
    }

    /// Give the job back: `available` now, or, while a blocking closure still runs, `scheduled`
    /// after the lease. No attempt is spent until `max_releases`.
    fn release(&self, claimed: &Claimed, after_lease: bool) -> Transition {
        self.released
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(claimed.id);
        self.given_back(claimed, after_lease)
    }

    /// [`release`](Self::release), without counting the job among those the shutdown gave back.
    fn given_back(&self, claimed: &Claimed, after_lease: bool) -> Transition {
        let config = self.jobs().config();
        let give_back = (claimed.releases as u32) < config.max_releases;
        Transition::Back {
            back: Back {
                available: !after_lease,
                delay_secs: 0.0,
                after_lease_secs: after_lease.then_some(config.heartbeat_secs as f64),
                floor_after_lease_secs: None,
                lost: false,
                error: None,
                give_back,
                snooze: false,
                wait: false,
                release: true,
                decode_failure: false,
                sleep: false,
            },
            settled: Settled::Released,
            due: None,
        }
    }

    /// Args that do not decode wait 60 s, up to 10 times: a worker of the new version may know
    /// them. Then dead, without the hook.
    async fn undecodable(&self, claimed: &Claimed, error: String) -> Settled {
        let error = clean_error(&format!("the args do not decode: {error}"));
        tracing::warn!(target: TARGET, "job #{} ({}): {error}", claimed.id, claimed.name);
        let transition = if claimed.decode_failures + 1 >= MAX_DECODE_FAILURES {
            Transition::Dead {
                reason: "undecodable",
                error,
                hook: false,
            }
        } else {
            let mut transition = back_later(UNDECODABLE_WAIT, Settled::Retrying, true, Some(error));
            if let Transition::Back { back, .. } = &mut transition {
                back.decode_failure = true;
            }
            transition
        };
        self.write(claimed, transition).await
    }

    fn fence_of<'a>(&'a self, claimed: &Claimed) -> Fence<'a> {
        Fence {
            id: claimed.id,
            runs: claimed.runs,
            worker: Some(self.worker_id.as_str()),
        }
    }

    fn fenced(&self, claimed: &Claimed) -> Settled {
        tracing::warn!(
            target: TARGET,
            "job #{} ({}): another attempt owns it now; this attempt's outcome is discarded",
            claimed.id,
            claimed.name
        );
        Settled::Fenced
    }

    /// Write `transition`, again and again on a connection error, until it is stored. A data
    /// error stores the same outcome with the error in `last_error`.
    async fn write(&self, claimed: &Claimed, transition: Transition) -> Settled {
        let mut transition = transition;
        let mut wait = Duration::from_secs(1);
        let mut replaced = false;
        loop {
            let error = match self.try_write(claimed, &transition).await {
                Ok(settled) => return settled,
                Err(error) => error,
            };
            if driver::is_pool_closed(&error) || driver::is_database_gone(&error) {
                tracing::error!(
                    target: TARGET,
                    "the outcome of job #{} ({}) could not be stored: {error}",
                    claimed.id,
                    claimed.name
                );
                return Settled::Abandoned;
            }
            if driver::is_data_error(&error) {
                let code = driver::sqlstate(&error).unwrap_or_default();
                tracing::error!(
                    target: TARGET,
                    "the outcome of job #{} ({}) could not be stored: {error}",
                    claimed.id,
                    claimed.name
                );
                if replaced {
                    return Settled::Abandoned;
                }
                transition =
                    transition.with_error(format!("the outcome could not be stored: {code}"));
                replaced = true;
                continue;
            }
            tracing::warn!(
                target: TARGET,
                "the outcome of job #{} ({}) is not stored yet, trying again in {}: {error}",
                claimed.id,
                claimed.name,
                human(wait)
            );
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(30));
        }
    }

    async fn try_write(
        &self,
        claimed: &Claimed,
        transition: &Transition,
    ) -> Result<Settled, DbErr> {
        let fence = self.fence_of(claimed);
        let control = &self.control;
        let now = self.now();
        match transition {
            Transition::Complete => {
                if claimed.grouped() {
                    let tx = self.begin_grouped().await?;
                    return match self.complete_row(&tx, claimed).await {
                        Ok(true) => {
                            tx.commit().await?;
                            tracing::debug!(target: TARGET, "job completed");
                            Ok(Settled::Completed)
                        }
                        Ok(false) => {
                            tx.rollback().await?;
                            Ok(self.fenced(claimed))
                        }
                        Err(error) => {
                            let _ = tx.rollback().await;
                            Err(error)
                        }
                    };
                }
                let delete = self.jobs().config().retention.completed_hours == 0;
                Ok(
                    if dispatch!(control, complete(control, &fence, delete, false, now))?.is_some()
                    {
                        tracing::debug!(target: TARGET, "job completed");
                        Settled::Completed
                    } else {
                        self.fenced(claimed)
                    },
                )
            }
            Transition::Back { back, settled, due } => {
                let tx = self.begin_transition(claimed).await?;
                let count = claimed.batch.is_some();
                match dispatch!(&tx, back(&tx, &fence, back, count, now)) {
                    Ok(BackDone::State(state)) => {
                        if state == "cancelled" && claimed.grouped() {
                            self.settle(&tx, claimed, End::Cancelled).await?;
                        }
                        if state == "available" {
                            self.jobs()
                                .wake(&tx, [claimed.queue.as_str()])
                                .await
                                .map_err(queue_error)?;
                        }
                        tx.commit().await?;
                        if state == "scheduled"
                            && let (Some(due), Some(on_scheduled)) = (due, &self.on_scheduled)
                        {
                            on_scheduled(&claimed.queue, *due);
                        }
                        Ok(if state == "cancelled" {
                            Settled::Cancelled
                        } else {
                            settled.clone()
                        })
                    }
                    Ok(BackDone::Fenced) => {
                        tx.rollback().await?;
                        Ok(self.fenced(claimed))
                    }
                    Err(error) if driver::is_unique_violation(&error) => {
                        tx.rollback().await?;
                        let newer = if claimed.grouped() {
                            let tx = self.begin_grouped().await?;
                            let newer = dispatch!(&tx, supersede(&tx, &fence, count, now))?;
                            if newer.is_some() {
                                self.settle(&tx, claimed, End::Cancelled).await?;
                            }
                            tx.commit().await?;
                            newer
                        } else {
                            dispatch!(control, supersede(control, &fence, count, now))?
                        };
                        match newer {
                            Some(newer) => {
                                tracing::info!(
                                    target: TARGET,
                                    "job #{} cancelled: superseded by job {newer}, which has \
                                     newer args",
                                    claimed.id
                                );
                                Ok(Settled::Cancelled)
                            }
                            None => Ok(self.fenced(claimed)),
                        }
                    }
                    Err(error) => Err(error),
                }
            }
            Transition::Dead {
                reason,
                error,
                hook,
            } => {
                let tx = self.begin_transition(claimed).await?;
                let count = claimed.batch.is_some();
                match dispatch!(&tx, dead(&tx, &fence, reason, error, *hook, count, now))? {
                    Some((state, row)) => {
                        if state == "dead" && *hook {
                            dispatch!(&tx, insert_hook(&tx, claimed.id, &row, now))?;
                            self.jobs()
                                .wake(&tx, [row.queue.as_str()])
                                .await
                                .map_err(queue_error)?;
                        }
                        if claimed.grouped() {
                            let end = if state == "dead" {
                                End::Dead
                            } else {
                                End::Cancelled
                            };
                            self.settle(&tx, claimed, end).await?;
                        }
                        tx.commit().await?;
                        if state == "dead" {
                            tracing::error!(
                                target: TARGET,
                                "job #{} ({}) is dead ({reason}): {error}",
                                claimed.id,
                                claimed.name
                            );
                            Ok(Settled::Dead(reason.to_string()))
                        } else {
                            Ok(Settled::Cancelled)
                        }
                    }
                    None => {
                        tx.rollback().await?;
                        Ok(self.fenced(claimed))
                    }
                }
            }
            Transition::Cancel { reason } => {
                let count = claimed.batch.is_some();
                if claimed.grouped() {
                    let tx = self.begin_grouped().await?;
                    return if dispatch!(&tx, cancel_running(&tx, &fence, reason, count, now))? {
                        self.settle(&tx, claimed, End::Cancelled).await?;
                        tx.commit().await?;
                        tracing::info!(target: TARGET, "job #{} cancelled: {reason}", claimed.id);
                        Ok(Settled::Cancelled)
                    } else {
                        tx.rollback().await?;
                        Ok(self.fenced(claimed))
                    };
                }
                if dispatch!(control, cancel_running(control, &fence, reason, count, now))? {
                    tracing::info!(target: TARGET, "job #{} cancelled: {reason}", claimed.id);
                    Ok(Settled::Cancelled)
                } else {
                    Ok(self.fenced(claimed))
                }
            }
        }
    }
}

/// A transition back to waiting after `wait`, giving the attempt back.
fn back_later(
    wait: Duration,
    settled: Settled,
    give_back: bool,
    error: Option<String>,
) -> Transition {
    Transition::Back {
        back: Back {
            available: false,
            delay_secs: wait.as_secs_f64(),
            after_lease_secs: None,
            floor_after_lease_secs: None,
            lost: false,
            error,
            give_back,
            snooze: false,
            wait: false,
            release: false,
            decode_failure: false,
            sleep: false,
        },
        settled,
        due: Some(wait),
    }
}

impl Transition {
    /// Count it as a snooze.
    fn snooze(mut self) -> Self {
        if let Transition::Back { back, .. } = &mut self {
            back.snooze = true;
        }
        self
    }
}

/// The options of the hook: the dead type's timeout, a day of snoozes while no worker knows the
/// type.
fn hook_options(target: Option<&JobOptions>) -> JobOptions {
    let mut options = JobOptions::default().max_snoozes(HOOK_MAX_SNOOZES);
    if let Some(target) = target {
        options = options.timeout(target.timeout);
    }
    options
}

/// The scope the job runs with, from its row.
fn restore_scope(claimed: &Claimed, unscoped: Option<&'static str>) -> Result<Scope, String> {
    if let Some(reason) = unscoped {
        return Ok(Scope::unscoped(reason));
    }
    let values: Vec<(String, String)> = match &claimed.values {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(serde_json::Value::Object(map)) => map
            .iter()
            .map(|(key, value)| match value {
                serde_json::Value::String(text) => Ok((key.clone(), text.clone())),
                other => Ok((key.clone(), other.to_string())),
            })
            .collect::<Result<_, String>>()?,
        Some(other) => {
            return Err(format!("the job's scope_values is not an object: {other}"));
        }
    };
    Scope::restore(&claimed.tenant, claimed.user.as_deref(), values)
}

/// Roll back what the job's transaction holds, and end it.
async fn rollback(db: &ScopedDb) {
    if let Some(tx) = db.take_transaction().await {
        let _ = tx.rollback().await;
    }
}

/// Resolves once the shutdown's deadline passed. The `Ref` of the watch is not `Send`, so it
/// stays inside.
async fn passed(deadline: &mut watch::Receiver<bool>) {
    let _ = deadline.wait_for(|passed| *passed).await;
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        text.to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic without a message".to_string()
    }
}

fn queue_error(error: QueueError) -> DbErr {
    match error {
        QueueError::Database(error) => error,
        other => DbErr::Custom(other.to_string()),
    }
}
