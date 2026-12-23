//! Chains and batches of jobs (R28). The guide is `docs/JOBS.md`, "Chains" and "Batches".
//!
//! A chain is a column: the steps still to run, prepared when the chain was made, ride on the
//! job that runs now, and [`settle`] inserts the next one in the transaction of its completion.
//! [`settle`] is the one place every end of a job goes through; it holds the SQL of no table.

use sea_orm::{ConnectionTrait, DbErr};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::driver::{Inserted, NewJob, dispatch};
use super::enqueue::{JobConnection, Prepared};
use super::{Dedupe, Enqueue, Enqueued, Job, Jobs, QueueError, TARGET, UniqueMode};
use crate::scope::Scope;

/// The most steps a chain has.
pub(crate) const MAX_STEPS: usize = 100;

/// A job decided when its chain (or batch) was made: every value of its row, so the advance
/// needs no registry, no scope and no clock but the database's.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Step {
    pub name: String,
    pub queue: String,
    pub priority: i16,
    pub args: Value,
    pub tenant: String,
    pub user: Option<String>,
    pub values: Option<Value>,
    pub delay_secs: f64,
    pub expire_after_ms: Option<i64>,
    pub max_attempts: Option<i32>,
    pub timeout_ms: Option<i32>,
    pub sensitive: bool,
}

impl Step {
    pub(crate) fn of(job: &NewJob) -> Self {
        Self {
            name: job.name.clone(),
            queue: job.queue.clone(),
            priority: job.priority,
            args: job.args.clone(),
            tenant: job.tenant.clone(),
            user: job.user.clone(),
            values: job.values.clone(),
            delay_secs: job.delay_secs,
            expire_after_ms: job.expire_after_ms,
            max_attempts: job.max_attempts,
            timeout_ms: job.timeout_ms,
            sensitive: job.sensitive,
        }
    }

    /// The row to insert: no key, so nothing holds it, and no tenant guard, since the scope was
    /// checked when the step was made.
    pub(crate) fn new_job(&self) -> NewJob {
        NewJob {
            name: self.name.clone(),
            queue: self.queue.clone(),
            priority: self.priority,
            args: self.args.clone(),
            tenant: self.tenant.clone(),
            user: self.user.clone(),
            values: self.values.clone(),
            key: None,
            mode: None,
            delay_secs: self.delay_secs,
            run_at: None,
            expire_after_ms: self.expire_after_ms,
            max_attempts: self.max_attempts,
            timeout_ms: self.timeout_ms,
            sensitive: self.sensitive,
            guard_free: true,
            after_dead_secs: None,
            schedule: None,
            scheduled_for: None,
            chain: None,
            batch_id: None,
        }
    }
}

/// `rwfw_jobs.chain`: what rides on the step that runs now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ChainState {
    pub id: String,
    /// The index of the step this row is.
    pub step: u32,
    /// The steps after this one.
    pub steps: Vec<Step>,
    pub catch: Option<Step>,
    /// The `catch` was enqueued: a retry and a second death do not enqueue it again.
    #[serde(default)]
    pub caught: bool,
    /// A step still to run, or the `catch`, is sensitive: the column goes where `args` goes.
    #[serde(default)]
    pub sensitive: bool,
}

impl ChainState {
    /// The state of the step after this one, or `None` on the last.
    fn next(&self) -> Option<(NewJob, ChainState)> {
        let (first, rest) = self.steps.split_first()?;
        let next = ChainState {
            id: self.id.clone(),
            step: self.step + 1,
            steps: rest.to_vec(),
            catch: self.catch.clone(),
            caught: self.caught,
            sensitive: rest.iter().any(|step| step.sensitive)
                || self.catch.as_ref().is_some_and(|catch| catch.sensitive),
        };
        Some((first.new_job(), next))
    }
}

/// What a running step knows of its chain, for its log: `ctx.chain()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainInfo {
    pub id: String,
    /// This step's index, from 0.
    pub step: u32,
    /// The steps after this one.
    pub remaining: u32,
}

impl ChainInfo {
    pub(crate) fn of(value: &Value) -> Option<Self> {
        let state: ChainState = serde_json::from_value(value.clone()).ok()?;
        Some(Self {
            id: state.id,
            step: state.step,
            remaining: u32::try_from(state.steps.len()).unwrap_or(u32::MAX),
        })
    }
}

/// A job type-erased: what `then`, `catch` and the batch's calls keep until `chain_in` or
/// `batch_in` prepares it.
#[derive(Debug, Clone)]
pub(crate) struct Erased {
    pub name: &'static str,
    pub args: Value,
    pub key: Option<String>,
    pub options: Enqueue<()>,
}

fn erase<J: Job>(job: impl Into<Enqueue<J>>) -> Result<Erased, serde_json::Error> {
    let (job, options) = job.into().split();
    Ok(Erased {
        name: J::NAME,
        args: serde_json::to_value(&job)?,
        key: job.key(),
        options,
    })
}

/// Keep the first serialization error: `then` cannot fail, `chain_in` says.
pub(crate) fn push_erased<J: Job>(
    list: &mut Vec<Erased>,
    error: &mut Option<serde_json::Error>,
    job: impl Into<Enqueue<J>>,
) {
    match erase(job) {
        Ok(erased) => list.push(erased),
        Err(failure) => {
            error.get_or_insert(failure);
        }
    }
}

/// Jobs one after the other: the next is born when the one before ends well.
///
/// ```ignore
/// state.jobs.chain_in(&db, Chain::new()
///     .then(ProvisionDomain { account })
///     .then(Enqueue::new(CreateMailboxes { account }).queue("provision"))
///     .catch(ProvisionFailed { account })).await?;
/// ```
#[derive(Debug, Default)]
#[must_use]
pub struct Chain {
    pub(crate) steps: Vec<Erased>,
    pub(crate) catch: Option<Erased>,
    pub(crate) scope: Option<Scope>,
    pub(crate) error: Option<serde_json::Error>,
}

impl Chain {
    pub fn new() -> Self {
        Self::default()
    }

    /// A step: 1 to 100 of them.
    pub fn then<J: Job>(mut self, job: impl Into<Enqueue<J>>) -> Self {
        push_erased(&mut self.steps, &mut self.error, job);
        self
    }

    /// Enqueued once, when a step dies for good.
    pub fn catch<J: Job>(mut self, job: impl Into<Enqueue<J>>) -> Self {
        let mut list = Vec::new();
        push_erased(&mut list, &mut self.error, job);
        self.catch = list.pop();
        self
    }

    /// The scope every step and the `catch` run with, over the connection's.
    pub fn scope(mut self, scope: Scope) -> Self {
        self.scope = Some(scope);
        self
    }
}

/// Where a job stands in a group, for the options that do not apply to every place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// The first step of a chain, or the chain itself in a batch: inserted now.
    First,
    /// A later step of a chain.
    Later,
    /// The `catch` of a chain.
    Catch,
}

impl Jobs {
    /// Check a job of a group and decide its row, with the group's scope.
    pub(crate) fn prepare_erased(
        &self,
        source: Option<&Scope>,
        scope: Option<&Scope>,
        erased: &Erased,
        role: Role,
        brake: bool,
    ) -> Result<Prepared, QueueError> {
        let name = erased.name;
        let refuse = |option: &'static str| QueueError::NotInGroup { job: name, option };
        let mut options = erased.options.clone();
        if options.scope.is_some() {
            return Err(refuse(".scope(..)"));
        }
        // The first step and a member go in now; the rest is stored, and a stored key or time
        // would mean nothing later.
        if !matches!(role, Role::First) {
            if options.key.is_some() {
                return Err(refuse(".key(..)"));
            }
            if options.run_at.is_some() {
                return Err(refuse(".run_at(..)"));
            }
        }
        options.scope = scope.cloned();
        options.brake = brake;
        let prepared = self.prepare_value(
            source,
            name,
            erased.args.clone(),
            || erased.key.clone(),
            &options,
        )?;
        match prepared.dedupe {
            Dedupe::Debounce { .. } => Err(refuse("debounce")),
            Dedupe::Throttle { .. } => Err(refuse("throttle")),
            Dedupe::Unique(UniqueMode::Pending) if matches!(role, Role::First | Role::Later) => {
                Err(refuse("unique = \"pending\""))
            }
            _ => Ok(prepared),
        }
    }

    /// The first step of `chain`, with the whole chain in its column. `batch` is the batch the
    /// chain is a member of.
    pub(crate) fn prepare_chain(
        &self,
        source: Option<&Scope>,
        chain: Chain,
        batch: Option<&str>,
        brake: bool,
    ) -> Result<Prepared, QueueError> {
        let Chain {
            steps,
            catch,
            scope,
            error,
        } = chain;
        if let Some(error) = error {
            return Err(QueueError::Encode(error));
        }
        if steps.is_empty() || steps.len() > MAX_STEPS {
            return Err(QueueError::ChainSteps { steps: steps.len() });
        }
        let scope = scope.as_ref();
        let mut first = None;
        let mut later = Vec::with_capacity(steps.len() - 1);
        for (index, erased) in steps.iter().enumerate() {
            if index == 0 {
                first = Some(self.prepare_erased(source, scope, erased, Role::First, brake)?);
            } else {
                let prepared = self.prepare_erased(source, scope, erased, Role::Later, false)?;
                later.push(Step::of(&prepared.job));
            }
        }
        let catch = catch
            .map(|erased| {
                self.prepare_erased(source, scope, &erased, Role::Catch, false)
                    .map(|prepared| Step::of(&prepared.job))
            })
            .transpose()?;
        let mut first = first.expect("a chain has a first step");
        let state = ChainState {
            id: uuid::Uuid::now_v7().to_string(),
            step: 0,
            sensitive: later.iter().any(|step| step.sensitive)
                || catch.as_ref().is_some_and(|catch| catch.sensitive),
            steps: later,
            catch,
            caught: false,
        };
        let value = serde_json::to_value(&state).map_err(QueueError::Encode)?;
        let bytes = value.to_string().len();
        let max = self.config().max_args_bytes;
        if bytes > max {
            return Err(QueueError::ChainTooLarge { bytes, max });
        }
        first.job.chain = Some(value);
        first.job.batch_id = batch.map(str::to_string);
        Ok(first)
    }

    /// Enqueue a chain in `conn`'s transaction: the first step goes in now, and each next one
    /// when the one before completes, in the transaction of its completion. The first step's
    /// outcome is the chain's: a `Duplicate` or a `HeldByDead` leaves no chain.
    ///
    /// A step that dies stops the chain and enqueues its `catch`, once. A step that is cancelled
    /// (or answers `Ok` to a cancel request) stops it without the `catch`.
    pub async fn chain_in<C: JobConnection>(
        &self,
        conn: &C,
        chain: Chain,
    ) -> Result<Enqueued, QueueError> {
        let prepared = self.prepare_chain(conn.__scope(), chain, None, true)?;
        self.enqueue_prepared(conn.__connection(), &prepared).await
    }
}

/// How a job ended, for [`settle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    /// `completed`; whether a cancel had been requested of it.
    Completed { cancel_requested: bool },
    /// `dead`.
    Dead,
    /// `cancelled`, however it came to be.
    Cancelled,
}

/// A job that ended: what the group needs to follow it.
pub(crate) struct Ended<'a> {
    pub id: i64,
    pub end: End,
    /// The chain column as the claim read it.
    pub chain: Option<&'a Value>,
    /// The batch the job still owed a count to.
    pub batch: Option<&'a str>,
}

/// The transaction of a grouped transition waits at most 5 s for a lock, so a batch row held
/// long fails it (and `write` tries again) instead of stopping the queue behind it. Postgres
/// only: SQLite has no row locks.
pub(crate) async fn lock_timeout(conn: &impl ConnectionTrait) -> Result<(), DbErr> {
    if conn.get_database_backend() == sea_orm::DatabaseBackend::Postgres {
        conn.execute_unprepared("SET LOCAL lock_timeout = '5s'")
            .await?;
    }
    Ok(())
}

fn wake_error(error: QueueError) -> DbErr {
    match error {
        QueueError::Database(error) => error,
        other => DbErr::Custom(other.to_string()),
    }
}

/// Insert a row the group makes (a next step, a `catch`): never a conflict, since it has no key.
async fn put<C: ConnectionTrait>(
    conn: &C,
    job: &NewJob,
    now: Option<chrono::DateTime<chrono::Utc>>,
    wake: &mut Vec<String>,
    what: &str,
) -> Result<(), DbErr> {
    match dispatch!(conn, insert(conn, job, now))? {
        Inserted::New(_, available) => {
            if available {
                wake.push(job.queue.clone());
            }
            Ok(())
        }
        Inserted::Nothing => Err(DbErr::Custom(format!(
            "the {what} `{}` did not go in",
            job.name
        ))),
    }
}

/// What follows from the end of a job that is a step of a chain or a member of a batch, in the
/// transaction of its transition: the next step, the `catch`, the count, the callbacks. The
/// member's row was written first, and the batch's is the last this takes: the lock order is
/// the member and then the batch, everywhere. It touches no other connection.
pub(crate) async fn settle<C: ConnectionTrait>(
    jobs: &Jobs,
    conn: &C,
    ended: Ended<'_>,
) -> Result<(), DbErr> {
    let now = jobs.now();
    let chain =
        ended.chain.and_then(
            |value| match serde_json::from_value::<ChainState>(value.clone()) {
                Ok(state) => Some(state),
                Err(error) => {
                    tracing::error!(
                        target: TARGET,
                        "job #{}: its chain does not read, so it stops here: {error}",
                        ended.id
                    );
                    None
                }
            },
        );
    let mut wake: Vec<String> = Vec::new();
    match ended.end {
        End::Completed { cancel_requested } => {
            if let Some(chain) = &chain
                && let Some((job, next)) = chain.next()
            {
                if cancel_requested {
                    tracing::info!(
                        target: TARGET,
                        "chain {} stops at step {}: a cancel was requested of it",
                        chain.id,
                        chain.step
                    );
                } else {
                    let mut job = job;
                    job.chain = Some(serde_json::to_value(&next).map_err(|error| {
                        DbErr::Custom(format!("the chain does not serialize: {error}"))
                    })?);
                    job.batch_id = ended.batch.map(str::to_string);
                    put(conn, &job, now, &mut wake, "next step of a chain").await?;
                }
            }
        }
        End::Dead => {
            if let Some(chain) = &chain
                && !chain.caught
                && let Some(catch) = &chain.catch
            {
                put(conn, &catch.new_job(), now, &mut wake, "catch of a chain").await?;
                dispatch!(conn, mark_caught(conn, ended.id))?;
            }
        }
        End::Cancelled => {}
    }
    wake.sort();
    wake.dedup();
    if !wake.is_empty() {
        jobs.wake(conn, wake.iter().map(String::as_str))
            .await
            .map_err(wake_error)?;
    }
    Ok(())
}
