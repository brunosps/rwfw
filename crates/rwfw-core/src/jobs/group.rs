//! Chains and batches of jobs (R28). The guide is `docs/JOBS.md`, "Chains" and "Batches".
//!
//! A chain is a column: the steps still to run, prepared when the chain was made, ride on the
//! job that runs now, and [`settle`] inserts the next one in the transaction of its completion.
//! [`settle`] is the one place every end of a job goes through; it holds the SQL of no table.

use sea_orm::{ConnectionTrait, DbErr, TransactionTrait};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::driver::{Counted, Inserted, NewBatch, NewJob, Tally, dispatch};
use super::enqueue::{JobConnection, Prepared, filter_of};
use super::{Dedupe, Enqueue, Enqueued, Job, Jobs, QueueError, TARGET, UniqueMode};
use crate::scope::Scope;

/// The longest `delay` or `expire_after` of a job of a group: 100 years.
const MAX_TIME: std::time::Duration = std::time::Duration::from_secs(100 * 365 * 24 * 3600);

/// The tenants of the jobs the session's tenant must match, with the type that carries each.
pub(crate) type Guarded = Vec<(String, &'static str)>;

fn note_guard(guarded: &mut Guarded, prepared: &Prepared) {
    if !prepared.job.guard_free {
        guarded.push((prepared.job.tenant.clone(), prepared.name));
    }
}

/// The most steps a chain has.
pub(crate) const MAX_STEPS: usize = 100;

/// A job decided when its chain (or batch) was made: every value of its row, so the advance
/// needs no registry, no scope and no clock but the database's.
#[derive(Clone, Serialize, Deserialize)]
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

impl std::fmt::Debug for Step {
    /// Never the args: they may be sensitive.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Step")
            .field("name", &self.name)
            .field("queue", &self.queue)
            .field("tenant", &self.tenant)
            .field("sensitive", &self.sensitive)
            .finish_non_exhaustive()
    }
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
            // A later step goes in while the one before it ends, inside its trace.
            trace: crate::trace::for_row(),
        }
    }
}

/// `rwfw_jobs.chain`: what rides on the step that runs now.
#[derive(Clone, Serialize, Deserialize)]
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

impl std::fmt::Debug for ChainState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChainState")
            .field("id", &self.id)
            .field("step", &self.step)
            .field("steps", &self.steps)
            .field("catch", &self.catch)
            .field("caught", &self.caught)
            .field("sensitive", &self.sensitive)
            .finish()
    }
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
#[derive(Clone)]
pub(crate) struct Erased {
    pub name: &'static str,
    pub args: Value,
    pub key: Option<String>,
    pub options: Enqueue<()>,
}

impl std::fmt::Debug for Erased {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Erased")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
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
///
/// The steps after the first, the `catch` and a batch's callbacks have no key: the `unique` rule
/// of their type does not apply to them, `"pending"` included. `"pending"` is refused only on
/// the first step and on a batch's members. `debounce` and `throttle` are refused everywhere.
#[derive(Default)]
#[must_use]
pub struct Chain {
    pub(crate) steps: Vec<Erased>,
    pub(crate) catch: Option<Erased>,
    pub(crate) scope: Option<Scope>,
    pub(crate) error: Option<serde_json::Error>,
}

impl std::fmt::Debug for Chain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chain")
            .field("steps", &self.steps)
            .field("catch", &self.catch)
            .finish_non_exhaustive()
    }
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
    /// A member of a batch.
    Member,
    /// The `then`, `catch` or `finally` of a batch.
    Callback,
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
        if !matches!(role, Role::First | Role::Member) {
            if options.key.is_some() {
                return Err(refuse(".key(..)"));
            }
            if options.run_at.is_some() {
                return Err(refuse(".run_at(..)"));
            }
        }
        // What the advance would feed to the database as a time: refused here, not there.
        for (option, value) in [
            ("delay", options.delay),
            ("expire_after", options.expire_after),
        ] {
            if value.is_some_and(|value| value > MAX_TIME) {
                return Err(QueueError::TooFar { job: name, option });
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
            Dedupe::Unique(UniqueMode::Pending) if matches!(role, Role::First | Role::Member) => {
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
        guarded: &mut Guarded,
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
                let prepared = self.prepare_erased(source, scope, erased, Role::First, brake)?;
                note_guard(guarded, &prepared);
                first = Some(prepared);
            } else {
                let prepared = self.prepare_erased(source, scope, erased, Role::Later, false)?;
                note_guard(guarded, &prepared);
                later.push(Step::of(&prepared.job));
            }
        }
        let catch = catch
            .map(|erased| {
                self.prepare_erased(source, scope, &erased, Role::Catch, false)
                    .map(|prepared| {
                        note_guard(guarded, &prepared);
                        Step::of(&prepared.job)
                    })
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
        let mut guarded = Guarded::new();
        let prepared = self.prepare_chain(conn.__scope(), chain, None, true, &mut guarded)?;
        // Every job the chain will make, not only the first, as the tenant guard of the session.
        self.guard_tenants(conn.__connection(), &guarded).await?;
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

/// Count members that ended in their batch and enqueue the callbacks this makes due: the `catch`
/// at the first failure, `finally` at the last member, and `then` when every member completed
/// and no cancel was asked. Each goes in once, since the count that decides it happens once.
async fn count_in_batch<C: ConnectionTrait>(
    jobs: &Jobs,
    conn: &C,
    id: &str,
    tally: Tally,
    wake: &mut Vec<String>,
) -> Result<(), DbErr> {
    let now = jobs.now();
    let Some(counted) = dispatch!(conn, count_batch(conn, id, &tally, now))? else {
        tracing::warn!(
            target: TARGET,
            "batch {id} does not take the count of {} jobs: it has no row, is finished, or has \
             fewer pending",
            tally.total()
        );
        return Ok(());
    };
    fire(jobs, conn, id, &counted, wake).await
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Callbacks {
    pub then: Option<Step>,
    pub catch: Option<Step>,
    pub finally: Option<Step>,
}

impl std::fmt::Debug for Callbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Callbacks")
            .field("then", &self.then)
            .field("catch", &self.catch)
            .field("finally", &self.finally)
            .finish()
    }
}

async fn fire<C: ConnectionTrait>(
    jobs: &Jobs,
    conn: &C,
    id: &str,
    counted: &Counted,
    wake: &mut Vec<String>,
) -> Result<(), DbErr> {
    let finished = counted.pending == 0;
    if !finished && !counted.fire_catch {
        return Ok(());
    }
    let callbacks: Callbacks = match &counted.callbacks {
        Some(value) => serde_json::from_value(value.clone()).unwrap_or_else(|error| {
            tracing::error!(target: TARGET, "batch {id}: its callbacks do not read: {error}");
            Callbacks::default()
        }),
        None => Callbacks::default(),
    };
    let now = jobs.now();
    let mut due: Vec<(&'static str, Step)> = Vec::new();
    if counted.fire_catch
        && let Some(step) = callbacks.catch
    {
        due.push(("catch of a batch", step));
    }
    if finished {
        if counted.completed == counted.total
            && !counted.cancelled_at
            && let Some(step) = callbacks.then
        {
            due.push(("then of a batch", step));
        }
        if let Some(step) = callbacks.finally {
            due.push(("finally of a batch", step));
        }
    }
    // The maintenance ends jobs too, outside any trace: the callbacks keep the batch's.
    let trace = match crate::trace::for_row() {
        None if !due.is_empty() => dispatch!(conn, trace_of_batch(conn, id))?,
        trace => trace,
    };
    for (what, step) in due {
        let mut job = step.new_job();
        job.trace.clone_from(&trace);
        put(conn, &job, now, wake, what).await?;
    }
    if finished {
        dispatch!(conn, clear_callbacks(conn, id))?;
    }
    Ok(())
}

async fn flush<C: ConnectionTrait>(
    jobs: &Jobs,
    conn: &C,
    mut wake: Vec<String>,
) -> Result<(), DbErr> {
    wake.sort();
    wake.dedup();
    if !wake.is_empty() {
        jobs.wake(conn, wake.iter().map(String::as_str))
            .await
            .map_err(wake_error)?;
    }
    Ok(())
}

/// What follows from the end of a job that is a step of a chain or a member of a batch, in the
/// transaction of its transition: the next step, the `catch`, the count, the callbacks. The
/// member's row was written first, and the batch's is the last this takes: the lock order is
/// the member and then the batch, everywhere. It touches no other connection.
///
/// With `defer`, what the batch is owed is returned for the caller to add to its `Tallies` once
/// its savepoint commits, and `apply` after every member row of its transaction is written: a
/// round that settles many jobs holds no batch row while it still takes member rows.
pub(crate) async fn settle<C: ConnectionTrait>(
    jobs: &Jobs,
    conn: &C,
    ended: Ended<'_>,
    defer: bool,
) -> Result<Option<(String, Tally)>, DbErr> {
    let now = jobs.now();
    let mut unreadable = false;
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
                    unreadable = true;
                    None
                }
            },
        );
    let mut wake: Vec<String> = Vec::new();
    // What the batch is owed, if the job owes it anything: a step that passes the baton owes
    // nothing, its next step does.
    let tally = match ended.end {
        End::Completed { cancel_requested } => match chain.as_ref().and_then(ChainState::next) {
            // A chain that does not read stopped here: its member did not complete its work.
            None if unreadable => Tally {
                failed: 1,
                ..Tally::default()
            },
            None => Tally {
                completed: 1,
                ..Tally::default()
            },
            Some((job, next)) => {
                let chain_id = chain.as_ref().map(|chain| chain.id.as_str()).unwrap_or("");
                let stopped = if cancel_requested {
                    tracing::info!(
                        target: TARGET,
                        "chain {chain_id} stops after step {}: a cancel was requested of it",
                        next.step - 1
                    );
                    true
                } else if let Some(batch) = ended.batch
                    && dispatch!(conn, batch_cancelled(conn, batch))? == Some(true)
                {
                    tracing::info!(
                        target: TARGET,
                        "chain {chain_id} stops after step {}: its batch was cancelled",
                        next.step - 1
                    );
                    true
                } else {
                    false
                };
                if stopped {
                    Tally {
                        cancelled: 1,
                        ..Tally::default()
                    }
                } else {
                    let mut job = job;
                    job.chain = Some(serde_json::to_value(&next).map_err(|error| {
                        DbErr::Custom(format!("the chain does not serialize: {error}"))
                    })?);
                    job.batch_id = ended.batch.map(str::to_string);
                    put(conn, &job, now, &mut wake, "next step of a chain").await?;
                    Tally::default()
                }
            }
        },
        End::Dead => {
            if let Some(chain) = &chain
                && !chain.caught
                && let Some(catch) = &chain.catch
            {
                let mut job = catch.new_job();
                if job.trace.is_none() {
                    // A step the maintenance ended, outside any trace.
                    job.trace = dispatch!(conn, trace_of(conn, ended.id))?;
                }
                put(conn, &job, now, &mut wake, "catch of a chain").await?;
                dispatch!(conn, mark_caught(conn, ended.id))?;
            }
            Tally {
                failed: 1,
                ..Tally::default()
            }
        }
        End::Cancelled => Tally {
            cancelled: 1,
            ..Tally::default()
        },
    };
    let mut owed = None;
    if let Some(batch) = ended.batch
        && tally.total() > 0
    {
        if defer {
            owed = Some((batch.to_string(), tally));
        } else {
            count_in_batch(jobs, conn, batch, tally, &mut wake).await?;
        }
    }
    flush(jobs, conn, wake).await?;
    Ok(owed)
}

/// What a round owes each batch, by batch id.
#[derive(Debug, Default)]
pub(crate) struct Tallies(std::collections::BTreeMap<String, Tally>);

impl Tallies {
    pub(crate) fn add(&mut self, owed: Option<(String, Tally)>) {
        let Some((batch, tally)) = owed else { return };
        let total = self.0.entry(batch).or_default();
        total.completed += tally.completed;
        total.failed += tally.failed;
        total.cancelled += tally.cancelled;
    }
}

/// Count what a round owes its batches, in batch id order, as the last statements of its
/// transaction: no member row is written after a batch row is locked, and two rounds lock the
/// batches in the same order.
pub(crate) async fn apply<C: ConnectionTrait>(
    jobs: &Jobs,
    conn: &C,
    tallies: Tallies,
) -> Result<(), DbErr> {
    let mut wake = Vec::new();
    for (batch, tally) in tallies.0 {
        count_in_batch(jobs, conn, &batch, tally, &mut wake).await?;
    }
    flush(jobs, conn, wake).await
}

// --- batches -------------------------------------------------------------------------------------

/// What `batch_in` made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchEnqueued {
    pub id: String,
    /// The members that went in.
    pub added: u64,
    /// The members a `unique` job already held, which do not count.
    pub duplicates: u64,
}

enum Member {
    Job(Erased),
    Chain(Chain),
}

/// Jobs that run on their own, counted: `then` when they all complete, `catch` at the first
/// that dies, `finally` when the last ends.
///
/// ```ignore
/// state.jobs.batch_in(&db, Batch::new("import-42")
///     .add_many(rows.iter().map(|row| ImportRow { id: row.id }))
///     .then(ImportDone { import })
///     .catch(ImportFailed { import })).await?;
/// ```
///
/// The `then`, the `catch` and the `finally` have no key: the `unique` rule of their type does
/// not apply to them, `"pending"` included. `"pending"` is refused only on the members.
/// `debounce` and `throttle` are refused everywhere.
#[must_use]
pub struct Batch {
    name: String,
    members: Vec<Member>,
    then: Option<Erased>,
    catch: Option<Erased>,
    finally: Option<Erased>,
    scope: Option<Scope>,
    error: Option<serde_json::Error>,
}

impl std::fmt::Debug for Batch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Batch")
            .field("name", &self.name)
            .field("members", &self.members.len())
            .finish_non_exhaustive()
    }
}

impl Batch {
    /// `name` follows the rules of a job's name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            members: Vec::new(),
            then: None,
            catch: None,
            finally: None,
            scope: None,
            error: None,
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn add<J: Job>(mut self, job: impl Into<Enqueue<J>>) -> Self {
        let mut list = Vec::new();
        push_erased(&mut list, &mut self.error, job);
        self.members.extend(list.into_iter().map(Member::Job));
        self
    }

    pub fn add_many<J: Job, E: Into<Enqueue<J>>>(
        mut self,
        jobs: impl IntoIterator<Item = E>,
    ) -> Self {
        let mut list = Vec::new();
        for job in jobs {
            push_erased::<J>(&mut list, &mut self.error, job);
        }
        self.members.extend(list.into_iter().map(Member::Job));
        self
    }

    /// A chain as one member: it counts when it ends, not at each step.
    pub fn add_chain(mut self, chain: Chain) -> Self {
        self.members.push(Member::Chain(chain));
        self
    }

    /// Enqueued once, when every member completed and no cancel was asked.
    pub fn then<J: Job>(mut self, job: impl Into<Enqueue<J>>) -> Self {
        self.then = one(&mut self.error, job);
        self
    }

    /// Enqueued once, at the first member that dies.
    pub fn catch<J: Job>(mut self, job: impl Into<Enqueue<J>>) -> Self {
        self.catch = one(&mut self.error, job);
        self
    }

    /// Enqueued once, when the last member ends, however it ends.
    pub fn finally<J: Job>(mut self, job: impl Into<Enqueue<J>>) -> Self {
        self.finally = one(&mut self.error, job);
        self
    }

    /// The scope the members and the callbacks run with, over the connection's.
    pub fn scope(mut self, scope: Scope) -> Self {
        self.scope = Some(scope);
        self
    }
}

fn one<J: Job>(
    error: &mut Option<serde_json::Error>,
    job: impl Into<Enqueue<J>>,
) -> Option<Erased> {
    let mut list = Vec::new();
    push_erased(&mut list, error, job);
    list.pop()
}

/// The tenant, the user and the values of a scope, as a job row keeps them.
fn scope_parts(scope: Option<&Scope>) -> (String, Option<String>, Option<Value>) {
    let Some(scope) = scope.filter(|scope| scope.unscoped_reason().is_none()) else {
        return (String::new(), None, None);
    };
    let map: serde_json::Map<String, Value> = scope
        .values()
        .map(|(key, value)| (key.to_string(), Value::from(value)))
        .collect();
    (
        scope.tenant_id().unwrap_or_default().to_string(),
        scope.user_id().map(str::to_string),
        (!map.is_empty()).then_some(Value::Object(map)),
    )
}

impl Jobs {
    /// Enqueue a batch in `conn`'s transaction: its members, then its row, all or none. The
    /// members run on their own, in any order; the callbacks follow the counts.
    ///
    /// A member a `unique = "active"` job already holds is not added and is not counted. A batch
    /// with no member is finished at once and runs `then` and `finally`.
    pub async fn batch_in<C: JobConnection>(
        &self,
        conn: &C,
        batch: Batch,
    ) -> Result<BatchEnqueued, QueueError> {
        let Batch {
            name,
            members,
            then,
            catch,
            finally,
            scope,
            error,
        } = batch;
        if let Some(error) = error {
            return Err(QueueError::Encode(error));
        }
        if !super::registry::valid_job_name(&name) {
            return Err(QueueError::BatchName(name));
        }
        let id = uuid::Uuid::now_v7().to_string();
        let source = conn.__scope();
        let scope = scope.as_ref();
        let mut guarded = Guarded::new();
        let mut prepared: Vec<Prepared> = Vec::with_capacity(members.len());
        for member in members {
            match member {
                Member::Job(erased) => {
                    let mut one =
                        self.prepare_erased(source, scope, &erased, Role::Member, false)?;
                    note_guard(&mut guarded, &one);
                    one.job.batch_id = Some(id.clone());
                    prepared.push(one);
                }
                Member::Chain(mut chain) => {
                    if chain.scope.is_some() {
                        return Err(QueueError::NotInGroup {
                            job: "chain",
                            option: ".scope(..)",
                        });
                    }
                    chain.scope = scope.cloned();
                    prepared.push(self.prepare_chain(
                        source,
                        chain,
                        Some(&id),
                        false,
                        &mut guarded,
                    )?);
                }
            }
        }
        let mut callback = |erased: Option<Erased>| -> Result<Option<Step>, QueueError> {
            erased
                .map(|erased| {
                    self.prepare_erased(source, scope, &erased, Role::Callback, false)
                        .map(|prepared| {
                            note_guard(&mut guarded, &prepared);
                            Step::of(&prepared.job)
                        })
                })
                .transpose()
        };
        let callbacks = Callbacks {
            then: callback(then)?,
            catch: callback(catch)?,
            finally: callback(finally)?,
        };
        let bytes = serde_json::to_string(&callbacks)
            .map_err(QueueError::Encode)?
            .len();
        let max = self.config().max_args_bytes;
        if bytes > max {
            return Err(QueueError::BatchTooLarge { bytes, max });
        }
        // The brake, once for the batch: what each queue has waiting plus the members that go in.
        let mut per_queue: std::collections::BTreeMap<&str, u64> = Default::default();
        for one in &prepared {
            *per_queue.entry(one.job.queue.as_str()).or_default() += 1;
        }
        for (queue, extra) in per_queue {
            self.check_backlog_plus(queue, extra)?;
        }
        // The session's tenant against every job the batch makes, before the first insert.
        self.guard_tenants(conn.__connection(), &guarded).await?;

        let connection = conn.__connection();
        let tx = connection.begin().await?;
        let done = self
            .batch_inserts(&tx, &id, &name, scope.or(source), prepared, callbacks)
            .await;
        match done {
            Ok(result) => {
                tx.commit().await?;
                Ok(result)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn batch_inserts<C: ConnectionTrait + TransactionTrait>(
        &self,
        tx: &C,
        id: &str,
        name: &str,
        scope: Option<&Scope>,
        prepared: Vec<Prepared>,
        callbacks: Callbacks,
    ) -> Result<BatchEnqueued, QueueError> {
        let now = self.now();
        let (plain, mut ruled): (Vec<&Prepared>, Vec<&Prepared>) = prepared
            .iter()
            .partition(|one| matches!(one.dedupe, Dedupe::None));
        let mut added = plain.len() as u64;
        let mut duplicates = 0u64;
        self.enqueue_prepared_many(tx, &plain).await?;
        // The ones under a key go in key order, so two batches at once do not deadlock.
        ruled.sort_by(|a, b| (&a.job.tenant, &a.job.key).cmp(&(&b.job.tenant, &b.job.key)));
        for one in ruled {
            match self.enqueue_prepared(tx, one).await? {
                Enqueued::New(_) => added += 1,
                _ => duplicates += 1,
            }
        }
        let (tenant, user, values) = scope_parts(scope);
        let finished = added == 0;
        let batch = NewBatch {
            id: id.to_string(),
            name: name.to_string(),
            tenant,
            user,
            values,
            total: added as i64,
            callbacks: if finished {
                None
            } else {
                Some(serde_json::to_value(&callbacks).map_err(QueueError::Encode)?)
            },
            finished,
        };
        dispatch!(tx, insert_batch(tx, &batch, now))?;
        if finished {
            // Nothing to wait for: `then` and `finally` are due now.
            let mut wake = Vec::new();
            for (what, step) in [("then", callbacks.then), ("finally", callbacks.finally)] {
                if let Some(step) = step {
                    put(tx, &step.new_job(), now, &mut wake, what)
                        .await
                        .map_err(QueueError::Database)?;
                }
            }
            flush(self, tx, wake).await.map_err(QueueError::Database)?;
        }
        tracing::debug!(target: TARGET, batch = id, added, duplicates, "batch enqueued");
        Ok(BatchEnqueued {
            id: id.to_string(),
            added,
            duplicates,
        })
    }

    /// Cancel a batch the caller's scope sees: its waiting members are cancelled and counted,
    /// its running ones asked to cancel, and the chains among them stop. `then` does not run.
    /// False when the caller has no such batch.
    ///
    /// The batch must be committed: one made in a transaction that is still open is not seen.
    /// On Postgres the cancel runs on the app's pool, in statements of its own that a rollback
    /// of `conn` does not undo, as `cancel_in` does for a running job; on SQLite, through `conn`.
    pub async fn cancel_batch_in<C: JobConnection>(
        &self,
        conn: &C,
        id: &str,
    ) -> Result<bool, QueueError> {
        let connection = conn.__connection();
        let who = match filter_of(conn).await? {
            Some(who) => who,
            None => dispatch!(connection, caller_filter(connection))?,
        };
        if !dispatch!(connection, batch_visible(connection, id, &who))? {
            return Ok(false);
        }
        match connection.get_database_backend() {
            sea_orm::DatabaseBackend::Postgres => {
                let db = &self.inner.db;
                self.cancel_batch(db, id).await?;
            }
            _ => self.cancel_batch(connection, id).await?,
        }
        Ok(true)
    }

    /// The statements of `cancel_batch_in`, in the order the locks allow: the member rows
    /// first and the batch row last, as every transition of a member takes them.
    ///
    /// 1. `cancelled_at`, alone and committed: a step of a chain that ends from now on sees it
    ///    and does not go on. It touches no member.
    /// 2. The running members are asked to cancel, alone.
    /// 3. One transaction: the waiting members are cancelled (marked counted), the running ones
    ///    asked again (a member claimed in between), and the batch row is counted once, last.
    async fn cancel_batch<C: ConnectionTrait + TransactionTrait>(
        &self,
        conn: &C,
        id: &str,
    ) -> Result<(), DbErr> {
        let now = self.now();
        dispatch!(conn, mark_batch_cancelled(conn, id, now))?;
        dispatch!(conn, request_cancel_batch(conn, id, now))?;
        let tx = conn.begin().await?;
        let done = async {
            lock_timeout(&tx).await?;
            let waiting = dispatch!(&tx, cancel_batch_waiting(&tx, id, now))?;
            dispatch!(&tx, request_cancel_batch(&tx, id, now))?;
            let mut wake = Vec::new();
            if waiting > 0 {
                count_in_batch(
                    self,
                    &tx,
                    id,
                    Tally {
                        cancelled: waiting,
                        ..Tally::default()
                    },
                    &mut wake,
                )
                .await?;
            }
            flush(self, &tx, wake).await
        }
        .await;
        match done {
            Ok(()) => tx.commit().await,
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }
}

/// A member that ended without a count (cancelled while waiting, one by one) and is about to be
/// retried: count it now, in the transaction of the retry, so it runs again on its own and the
/// batch does not take it a second time when the sweep passes. Does nothing for any other job.
pub(crate) async fn count_before_retry<C: ConnectionTrait>(
    jobs: &Jobs,
    conn: &C,
    id: i64,
) -> Result<(), DbErr> {
    let Some((state, batch)) = dispatch!(conn, take_unsettled_job(conn, id))? else {
        return Ok(());
    };
    let tally = if state == "dead" {
        Tally {
            failed: 1,
            ..Tally::default()
        }
    } else {
        Tally {
            cancelled: 1,
            ..Tally::default()
        }
    };
    let mut wake = Vec::new();
    count_in_batch(jobs, conn, &batch, tally, &mut wake).await?;
    flush(jobs, conn, wake).await
}

// --- the maintenance's part ------------------------------------------------------------------

/// The batches a round looks at.
const ROUND: i64 = 100;

/// Count the members that ended and nothing counted: cancelled while waiting, or completed by
/// a worker older than the batches. Each batch in a transaction of its own.
pub(crate) async fn sweep(jobs: &Jobs, db: &sea_orm::DatabaseConnection) -> Result<(), DbErr> {
    for id in dispatch!(db, unsettled_batches(db, ROUND * 10))? {
        let tx = db.begin().await?;
        let result = async {
            lock_timeout(&tx).await?;
            let rows = dispatch!(&tx, take_unsettled(&tx, &id))?;
            let mut tally = Tally::default();
            for row in &rows {
                match row.state.as_str() {
                    "completed" => match &row.unfinished_chain {
                        Some(chain) => {
                            tracing::error!(
                                target: TARGET,
                                "chain {chain} stopped at job #{}: a worker older than alpha.30 \
                                 completed it, and counts as failed",
                                row.id
                            );
                            tally.failed += 1;
                        }
                        None => tally.completed += 1,
                    },
                    "dead" => tally.failed += 1,
                    _ => tally.cancelled += 1,
                }
            }
            let mut wake = Vec::new();
            if tally.total() > 0 {
                count_in_batch(jobs, &tx, &id, tally, &mut wake).await?;
            }
            flush(jobs, &tx, wake).await
        }
        .await;
        match result {
            Ok(()) => tx.commit().await?,
            Err(error) => {
                let _ = tx.rollback().await;
                tracing::warn!(target: TARGET, "the sweep left batch {id}: {error}");
            }
        }
    }
    let old = jobs.clock().now() - chrono::Duration::minutes(10);
    let stuck = dispatch!(db, stale_unsettled(db, old))?;
    if stuck > 0 {
        tracing::error!(
            target: TARGET,
            "{stuck} batch members ended more than 10 minutes ago and are still not counted"
        );
    }
    Ok(())
}

/// Close the batches whose members are gone (deleted by hand): what is still pending counts as
/// failed, and the callbacks that follow run.
pub(crate) async fn reconcile(jobs: &Jobs, db: &sea_orm::DatabaseConnection) -> Result<(), DbErr> {
    let before = jobs.clock().now() - chrono::Duration::seconds(60);
    for id in dispatch!(db, open_batches(db, before, ROUND))? {
        let tx = db.begin().await?;
        let result = async {
            lock_timeout(&tx).await?;
            let Some(pending) = dispatch!(&tx, orphaned_pending(&tx, &id))? else {
                return Ok(());
            };
            tracing::error!(
                target: TARGET,
                "batch {id} has {pending} members that no longer exist: they count as failed"
            );
            let mut wake = Vec::new();
            let tally = Tally {
                failed: pending,
                ..Tally::default()
            };
            count_in_batch(jobs, &tx, &id, tally, &mut wake).await?;
            flush(jobs, &tx, wake).await
        }
        .await;
        match result {
            Ok(()) => tx.commit().await?,
            Err(error) => {
                let _ = tx.rollback().await;
                tracing::warn!(target: TARGET, "the reconcile left batch {id}: {error}");
            }
        }
    }
    Ok(())
}

/// Delete the rows of batches finished more than `jobs.batch_days` days ago.
pub(crate) async fn retain(jobs: &Jobs, db: &sea_orm::DatabaseConnection) -> Result<(), DbErr> {
    let before =
        jobs.clock().now() - chrono::Duration::days(jobs.config().batch_days.min(36_500) as i64);
    loop {
        let deleted = dispatch!(db, purge_batches(db, before))?;
        if deleted < 1000 {
            return Ok(());
        }
    }
}
