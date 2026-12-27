//! `state.jobs`: enqueue in the caller's transaction, read and cancel a job, the queues' numbers,
//! pause and resume.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbErr, TransactionTrait};
use sha2::{Digest, Sha256};

use super::driver::{Conflict, Dropped, Filter, Inserted, NewJob, dispatch};
use super::registry::Registry;
use super::{
    CHANNEL, Dedupe, Enqueue, Enqueued, Job, JobId, JobInfo, MAX_KEY, QueueError, QueueStats,
    TARGET,
};
use crate::bus::{Bus, BusError, Message};
use crate::clock::Clock;
use crate::config::JobsConfig;
use crate::scope::{Scope, ScopedDb, ScopedTransaction};

mod sealed {
    pub trait Sealed {}
}

/// A connection a job can be enqueued through: the [`ScopedDb`], a [`ScopedTransaction`], a
/// `DatabaseTransaction`, the `DatabaseConnection`, or a reference to one. The job runs with the
/// scope of the first two; the others give the empty scope, unless the enqueue has `.scope(..)`.
#[diagnostic::on_unimplemented(
    message = "jobs are not enqueued through `{Self}`",
    note = "enqueue through the ScopedDb, a ScopedTransaction (Scope::begin), a \
            DatabaseTransaction or the DatabaseConnection (state.db)"
)]
pub trait JobConnection: sealed::Sealed + Send + Sync {
    #[doc(hidden)]
    type Conn: ConnectionTrait + TransactionTrait + Send + Sync;
    #[doc(hidden)]
    fn __connection(&self) -> &Self::Conn;
    /// The scope the job inherits, `None` for a raw connection.
    #[doc(hidden)]
    fn __scope(&self) -> Option<&Scope>;
    /// The transaction of a dispatch's listeners, when this is one: an event dispatched in it
    /// goes in its savepoint and its messages out with the outer dispatch's.
    #[doc(hidden)]
    fn __event_db(&self) -> Option<&crate::events::EventDb> {
        None
    }
    /// Run `undo` if the transaction this connection's statements go into rolls back later,
    /// out of the caller's hands: the request's, for the test harness's record of a dispatch.
    #[doc(hidden)]
    fn __on_rollback(&self, undo: Box<dyn FnOnce() + Send>) {
        drop(undo);
    }
}

impl sealed::Sealed for ScopedDb {}
impl JobConnection for ScopedDb {
    type Conn = ScopedDb;
    fn __connection(&self) -> &ScopedDb {
        self
    }
    fn __scope(&self) -> Option<&Scope> {
        Some(self.scope())
    }
    fn __on_rollback(&self, undo: Box<dyn FnOnce() + Send>) {
        self.on_rollback(undo);
    }
}

impl sealed::Sealed for ScopedTransaction {}
impl JobConnection for ScopedTransaction {
    type Conn = ScopedTransaction;
    fn __connection(&self) -> &ScopedTransaction {
        self
    }
    fn __scope(&self) -> Option<&Scope> {
        Some(self.scope())
    }
}

impl sealed::Sealed for DatabaseTransaction {}
impl JobConnection for DatabaseTransaction {
    type Conn = DatabaseTransaction;
    fn __connection(&self) -> &DatabaseTransaction {
        self
    }
    fn __scope(&self) -> Option<&Scope> {
        None
    }
}

impl sealed::Sealed for DatabaseConnection {}
impl JobConnection for DatabaseConnection {
    type Conn = DatabaseConnection;
    fn __connection(&self) -> &DatabaseConnection {
        self
    }
    fn __scope(&self) -> Option<&Scope> {
        None
    }
}

impl<T: JobConnection + ?Sized> sealed::Sealed for &T {}
impl<T: JobConnection + ?Sized> JobConnection for &T {
    type Conn = T::Conn;
    fn __connection(&self) -> &T::Conn {
        (**self).__connection()
    }
    fn __scope(&self) -> Option<&Scope> {
        (**self).__scope()
    }
    fn __event_db(&self) -> Option<&crate::events::EventDb> {
        (**self).__event_db()
    }
    fn __on_rollback(&self, undo: Box<dyn FnOnce() + Send>) {
        (**self).__on_rollback(undo);
    }
}

impl sealed::Sealed for crate::events::EventDb {}
impl JobConnection for crate::events::EventDb {
    type Conn = DatabaseTransaction;
    fn __connection(&self) -> &DatabaseTransaction {
        self.__transaction()
    }
    fn __scope(&self) -> Option<&Scope> {
        self.scope()
    }
    fn __event_db(&self) -> Option<&crate::events::EventDb> {
        Some(self)
    }
}

/// The app's queue: `state.jobs`. Clones share it. The guide is `docs/JOBS.md`.
#[derive(Clone)]
pub struct Jobs {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    /// The app's pool: `enqueue` without a connection, the cancel of a running job, the numbers.
    pub(crate) db: DatabaseConnection,
    pub(crate) bus: Bus,
    pub(crate) clock: Clock,
    pub(crate) config: JobsConfig,
    pub(crate) registry: Arc<Registry>,
    /// The jobs waiting in each queue, as the watcher last read them.
    pub(crate) waiting: Mutex<HashMap<String, u64>>,
    /// The server's notification queue is too full: enqueues do not notify (the breaker).
    pub(crate) quiet: AtomicBool,
    /// The worker of this process, for `/health`.
    pub(crate) health: WorkerHealth,
    /// The app's schedules, checked at the boot (R20); none until then.
    pub(crate) schedules: std::sync::OnceLock<Arc<crate::schedule::Declarations>>,
}

/// What `/health` says of the scheduler of this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchedulerHealth {
    Off = 0,
    Running = 1,
    Failing = 2,
}

/// What `/health` says of the worker: its state, and how many jobs it runs.
#[derive(Default)]
pub(crate) struct WorkerHealth {
    state: std::sync::atomic::AtomicU8,
    running: std::sync::atomic::AtomicUsize,
    scheduler: std::sync::atomic::AtomicU8,
}

impl WorkerHealth {
    pub(crate) const OFF: u8 = 0;
    pub(crate) const RUNNING: u8 = 1;
    pub(crate) const DRAINING: u8 = 2;
    pub(crate) const RESTARTING: u8 = 3;

    pub(crate) fn set(&self, state: u8) {
        self.state.store(state, Ordering::Relaxed);
    }

    pub(crate) fn state(&self) -> &'static str {
        match self.state.load(Ordering::Relaxed) {
            Self::RUNNING => "running",
            Self::DRAINING => "draining",
            Self::RESTARTING => "restarting",
            _ => "off",
        }
    }

    pub(crate) fn started(&self) {
        self.running.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn finished(&self) {
        self.running.fetch_sub(1, Ordering::Relaxed);
    }

    pub(crate) fn running(&self) -> usize {
        self.running.load(Ordering::Relaxed)
    }

    pub(crate) fn set_scheduler(&self, state: SchedulerHealth) {
        self.scheduler.store(state as u8, Ordering::Relaxed);
    }

    /// `running`, `failing` (a schedule's last round failed here) or `off`.
    pub(crate) fn scheduler(&self) -> &'static str {
        match self.scheduler.load(Ordering::Relaxed) {
            1 => "running",
            2 => "failing",
            _ => "off",
        }
    }
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs")
            .field("types", &self.inner.registry.types.len())
            .field("queues", &self.inner.registry.queues)
            .finish_non_exhaustive()
    }
}

/// An enqueue checked and ready for its SQL.
pub(crate) struct Prepared {
    pub(super) name: &'static str,
    pub(super) dedupe: Dedupe,
    pub(super) job: NewJob,
}

impl Prepared {
    /// The tenant the job runs with, `""` for none.
    pub(crate) fn tenant(&self) -> &str {
        &self.job.tenant
    }
}

/// What one insert did, and the queue to wake when the job went in `available`.
pub(super) struct Outcome {
    pub(super) enqueued: Enqueued,
    pub(super) available: bool,
}

/// How many times an insert is tried again when the job that held its key ended in between.
const KEY_TRIES: usize = 3;

/// The most jobs of one `INSERT`: `enqueue_many_in` and a batch's members go in slices of this.
pub(crate) const SLICE: usize = 1000;

impl Jobs {
    pub(crate) fn new(
        db: DatabaseConnection,
        bus: Bus,
        clock: Clock,
        config: JobsConfig,
        registry: Arc<Registry>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                bus,
                clock,
                config,
                registry,
                waiting: Mutex::new(HashMap::new()),
                quiet: AtomicBool::new(false),
                health: WorkerHealth::default(),
                schedules: std::sync::OnceLock::new(),
            }),
        }
    }

    /// The app's schedules, checked at the boot: set once, by the boot.
    pub(crate) fn set_schedules(&self, declarations: crate::schedule::Declarations) {
        let _ = self.inner.schedules.set(Arc::new(declarations));
    }

    /// The app's schedules; none before the boot sets them.
    pub(crate) fn schedules(&self) -> Arc<crate::schedule::Declarations> {
        self.inner.schedules.get().cloned().unwrap_or_default()
    }

    /// The `$now` of the queue's SQL: the test clock's time, or `None` for the statement's own.
    pub(crate) fn now(&self) -> Option<DateTime<Utc>> {
        self.inner
            .clock
            .is_controlled()
            .then(|| self.inner.clock.now())
    }

    pub(crate) fn config(&self) -> &JobsConfig {
        &self.inner.config
    }

    pub(crate) fn registry(&self) -> &Arc<Registry> {
        &self.inner.registry
    }

    pub(crate) fn bus(&self) -> &Bus {
        &self.inner.bus
    }

    pub(crate) fn clock(&self) -> &Clock {
        &self.inner.clock
    }

    pub(crate) fn db(&self) -> &DatabaseConnection {
        &self.inner.db
    }

    pub(crate) fn health(&self) -> &WorkerHealth {
        &self.inner.health
    }

    /// Enqueue in `conn`'s transaction, with its scope: the job exists when the transaction
    /// commits, and not at all when it rolls back. Inside a request that writes through the
    /// [`ScopedDb`], pass it.
    ///
    /// ```ignore
    /// state.jobs.enqueue_in(&db, SendReceipt { invoice_id }).await?;
    /// state.jobs.enqueue_in(&db, Enqueue::new(Reindex { post_id }).delay(Duration::from_secs(600))).await?;
    /// ```
    pub async fn enqueue_in<C: JobConnection, J: Job>(
        &self,
        conn: &C,
        job: impl Into<Enqueue<J>>,
    ) -> Result<Enqueued, QueueError> {
        let prepared = self.prepare(conn.__scope(), job.into())?;
        self.enqueue_prepared(conn.__connection(), &prepared).await
    }

    /// Insert a prepared job in `connection` and wake its queue at the commit.
    pub(crate) async fn enqueue_prepared<C: ConnectionTrait + TransactionTrait>(
        &self,
        connection: &C,
        prepared: &Prepared,
    ) -> Result<Enqueued, QueueError> {
        let now = self.now();
        let outcome = self.insert(connection, prepared, now).await?;
        tracing::debug!(
            target: TARGET,
            outcome = ?outcome.enqueued,
            job.name = prepared.name,
            job.id = outcome.enqueued.id().map(|id| id.0),
            job.queue = %prepared.job.queue,
            "job enqueued"
        );
        if outcome.available {
            self.wake(connection, [prepared.job.queue.as_str()]).await?;
        }
        Ok(outcome.enqueued)
    }

    /// The session's tenant against the tenant of each job that inherits it: the guard of an
    /// insert that has none of its own (a plain set in one statement, a chain's later steps, a
    /// batch's members and callbacks). Postgres only; the first mismatch refuses them all.
    pub(super) async fn guard_tenants<C: ConnectionTrait>(
        &self,
        conn: &C,
        jobs: &[(String, &'static str)],
    ) -> Result<(), QueueError> {
        if jobs.is_empty() {
            return Ok(());
        }
        let Some(session) = dispatch!(conn, session_tenant(conn))? else {
            return Ok(());
        };
        match jobs.iter().find(|(tenant, _)| *tenant != session) {
            Some((_, job)) => Err(QueueError::TenantMismatch {
                tenant: session,
                job,
            }),
            None => Ok(()),
        }
    }

    /// Insert prepared jobs without a key (`Dedupe::None`) in `connection`, 1000 to a statement,
    /// and wake their queues at the commit: their ids, in order.
    pub(crate) async fn enqueue_prepared_many<C: ConnectionTrait + TransactionTrait>(
        &self,
        connection: &C,
        prepared: &[&Prepared],
    ) -> Result<Vec<i64>, QueueError> {
        let now = self.now();
        let guarded: Vec<(String, &'static str)> = prepared
            .iter()
            .filter(|p| !p.job.guard_free)
            .map(|p| (p.job.tenant.clone(), p.name))
            .collect();
        self.guard_tenants(connection, &guarded).await?;
        let mut out = Vec::with_capacity(prepared.len());
        let mut wake: Vec<String> = Vec::new();
        for batch in prepared.chunks(SLICE) {
            debug_assert!(batch.iter().all(|p| matches!(p.dedupe, Dedupe::None)));
            let rows: Vec<NewJob> = batch.iter().map(|p| p.job.clone()).collect();
            let ids = dispatch!(connection, insert_many(connection, &rows, now))?;
            if ids.len() != rows.len() {
                return Err(QueueError::Database(DbErr::Custom(format!(
                    "{} jobs went in of {}; a tenant guard refused the rest",
                    ids.len(),
                    rows.len()
                ))));
            }
            for (index, (id, available)) in ids.into_iter().enumerate() {
                out.push(id);
                if available {
                    wake.push(batch[index].job.queue.clone());
                }
            }
        }
        wake.sort();
        wake.dedup();
        self.wake(connection, wake.iter().map(String::as_str))
            .await?;
        Ok(out)
    }

    /// Whether the breaker of the notices is open: Postgres's notification queue is over half
    /// full, and what can wait does not publish.
    pub(crate) fn notify_quiet(&self) -> bool {
        self.inner.quiet.load(Ordering::Relaxed)
    }

    /// Enqueue now, on the app's pool, as a statement of its own, with the empty scope unless
    /// the enqueue has `.scope(..)`. Inside a request that writes, use
    /// [`enqueue_in`](Self::enqueue_in): this one may run the job before the request commits.
    pub async fn enqueue<J: Job>(
        &self,
        job: impl Into<Enqueue<J>>,
    ) -> Result<Enqueued, QueueError> {
        let db = self.inner.db.clone();
        self.enqueue_in(&db, job).await
    }

    /// Enqueue many jobs of one type in `conn`'s transaction, in one go: one notice per queue.
    /// Jobs of one key are joined first (the first stays under `unique`, the last args under
    /// `debounce`), and the keys go in order, so two of these at once do not deadlock. The
    /// results follow the order given, as calls one by one would: the first job of a key gets
    /// `New` (or what the key's state gives), the later ones `Duplicate` or `Merged`.
    ///
    /// On Postgres up to 1000 plain jobs go in one statement; on SQLite each goes in a statement of
    /// its own. More than that, or jobs under a rule, go in several statements: they run in a
    /// transaction (a savepoint inside one), so a failure leaves none of them.
    pub async fn enqueue_many_in<C: JobConnection, J: Job>(
        &self,
        conn: &C,
        jobs: impl IntoIterator<Item = impl Into<Enqueue<J>>>,
    ) -> Result<Vec<Enqueued>, QueueError> {
        let scope = conn.__scope();
        let prepared = jobs
            .into_iter()
            .map(|job| self.prepare(scope, job.into()))
            .collect::<Result<Vec<_>, _>>()?;
        if prepared.is_empty() {
            return Ok(Vec::new());
        }
        let connection = conn.__connection();
        // One statement a slice on Postgres, one a job on SQLite: more than one is a transaction.
        let several = if matches!(prepared[0].dedupe, Dedupe::None) {
            prepared.len() > SLICE
                || (prepared.len() > 1
                    && connection.get_database_backend() != sea_orm::DatabaseBackend::Postgres)
        } else {
            prepared.len() > 1
        };
        if !several {
            return self.enqueue_set(connection, &prepared, J::NAME).await;
        }
        let tx = connection.begin().await?;
        match self.enqueue_set(&tx, &prepared, J::NAME).await {
            Ok(results) => {
                tx.commit().await?;
                Ok(results)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    /// The statements of `enqueue_many_in`, on a connection that is already the transaction
    /// they need.
    async fn enqueue_set<C: ConnectionTrait + TransactionTrait>(
        &self,
        connection: &C,
        prepared: &[Prepared],
        name: &'static str,
    ) -> Result<Vec<Enqueued>, QueueError> {
        let now = self.now();
        let mut results: Vec<Option<Enqueued>> = vec![None; prepared.len()];
        let mut wake: Vec<String> = Vec::new();
        let dedupe = prepared[0].dedupe;
        if matches!(dedupe, Dedupe::None) {
            let guarded: Vec<(String, &'static str)> = prepared
                .iter()
                .filter(|p| !p.job.guard_free)
                .map(|p| (p.job.tenant.clone(), p.name))
                .collect();
            self.guard_tenants(connection, &guarded).await?;
            for (slice, batch) in prepared.chunks(SLICE).enumerate() {
                let rows: Vec<NewJob> = batch.iter().map(|p| p.job.clone()).collect();
                let ids = dispatch!(connection, insert_many(connection, &rows, now))?;
                if ids.len() != rows.len() {
                    return Err(QueueError::Database(DbErr::Custom(format!(
                        "enqueue_many_in: {} jobs went in of {}; a tenant guard refused the rest",
                        ids.len(),
                        rows.len()
                    ))));
                }
                for (index, (id, available)) in ids.into_iter().enumerate() {
                    let index = slice * SLICE + index;
                    results[index] = Some(Enqueued::New(JobId(id)));
                    if available {
                        wake.push(prepared[index].job.queue.clone());
                    }
                }
            }
        } else {
            // One job per key (and tenant), in key order; the others take its result.
            let mut by_key: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
            for (index, p) in prepared.iter().enumerate() {
                let key = p.job.key.clone().unwrap_or_default();
                by_key
                    .entry((p.job.tenant.clone(), key))
                    .or_default()
                    .push(index);
            }
            for indexes in by_key.values() {
                let throttle = matches!(dedupe, Dedupe::Throttle { .. });
                // Under a throttle each call goes on its own, in order: the window decides.
                if throttle {
                    for &index in indexes {
                        let outcome = self.insert(connection, &prepared[index], now).await?;
                        if outcome.available {
                            wake.push(prepared[index].job.queue.clone());
                        }
                        results[index] = Some(outcome.enqueued);
                    }
                    continue;
                }
                let chosen = match dedupe {
                    Dedupe::Debounce { .. } => *indexes.last().expect("a key has a job"),
                    _ => indexes[0],
                };
                let outcome = self.insert(connection, &prepared[chosen], now).await?;
                if outcome.available {
                    wake.push(prepared[chosen].job.queue.clone());
                }
                // As if called one by one: the first call of the key gets what the insert did,
                // and the later ones join it (under debounce, the insert carried the last args).
                for &index in indexes {
                    results[index] = Some(if index == indexes[0] {
                        outcome.enqueued
                    } else {
                        joined(dedupe, outcome.enqueued)
                    });
                }
            }
        }
        wake.sort();
        wake.dedup();
        tracing::debug!(
            target: TARGET,
            count = prepared.len(),
            job.name = name,
            "jobs enqueued"
        );
        self.wake(connection, wake.iter().map(String::as_str))
            .await?;
        Ok(results
            .into_iter()
            .map(|result| result.expect("every job has a result"))
            .collect())
    }

    /// A job's state, if the caller's scope sees it: the tenant of a [`ScopedDb`] or a
    /// [`ScopedTransaction`] (every tenant when it is unscoped); on a raw connection, the
    /// session's tenant on Postgres and the empty scope on SQLite.
    pub async fn status_in<C: JobConnection>(
        &self,
        conn: &C,
        id: JobId,
    ) -> Result<Option<JobInfo>, QueueError> {
        let connection = conn.__connection();
        let who = filter_of(conn).await?;
        let who = match who {
            Some(who) => who,
            None => dispatch!(connection, caller_filter(connection))?,
        };
        Ok(dispatch!(connection, status(connection, id.0, &who))?)
    }

    /// Cancel a job the caller's scope sees. A waiting one becomes `cancelled` in `conn`'s
    /// transaction. A running one gets a cancel request: on Postgres in a statement of its own
    /// on the app's pool, which a rollback of `conn` does not undo; on SQLite through `conn`.
    /// Its next heartbeat fires its token; it may still finish. True when it did either.
    pub async fn cancel_in<C: JobConnection>(
        &self,
        conn: &C,
        id: JobId,
    ) -> Result<bool, QueueError> {
        let connection = conn.__connection();
        let who = match filter_of(conn).await? {
            Some(who) => who,
            None => dispatch!(connection, caller_filter(connection))?,
        };
        let now = self.now();
        if dispatch!(
            connection,
            cancel_waiting(connection, id.0, &who, "cancelled", now)
        )? {
            return Ok(true);
        }
        let requested = match connection.get_database_backend() {
            sea_orm::DatabaseBackend::Postgres => {
                let db = &self.inner.db;
                dispatch!(db, request_cancel(db, id.0, &who, now))?
            }
            _ => dispatch!(connection, request_cancel(connection, id.0, &who, now))?,
        };
        Ok(requested)
    }

    /// The numbers of each queue: waiting, running and dead jobs (counts up to a cap), how long
    /// the first has waited, whether it is paused, and when a worker last served it.
    pub async fn stats(&self) -> Result<Vec<QueueStats>, QueueError> {
        let db = &self.inner.db;
        let now = self.now();
        let rows = dispatch!(db, queue_rows(db))?;
        let mut names: Vec<String> = self.inner.registry.queues.iter().cloned().collect();
        for row in &rows {
            if !names.contains(&row.name) {
                names.push(row.name.clone());
            }
        }
        names.sort();
        let cap = self
            .inner
            .config
            .max_backlog
            .max(self.inner.config.backlog_warn)
            .saturating_add(1);
        let mut stats = Vec::with_capacity(names.len());
        for queue in names {
            let row = rows.iter().find(|row| row.name == queue);
            let head_wait = dispatch!(db, head_wait(db, &queue, now))?
                .map(|secs| Duration::from_secs_f64(secs.max(0.0)));
            stats.push(QueueStats {
                scheduled: dispatch!(db, count(db, &queue, "scheduled", cap, now))?,
                available: dispatch!(db, count(db, &queue, "available", cap, now))?,
                running: dispatch!(db, count(db, &queue, "running", cap, now))?,
                dead: dispatch!(db, count(db, &queue, "dead", cap, now))?,
                head_wait,
                paused: row.is_some_and(|row| row.paused_at.is_some()),
                worked_at: row.and_then(|row| row.worked_at),
                queue,
            });
        }
        Ok(stats)
    }

    /// Stop claiming from `queue` until [`resume`](Self::resume); running jobs finish. Every
    /// worker of the database sees it at its next claim.
    pub async fn pause(&self, queue: &str, reason: &str) -> Result<(), QueueError> {
        if !crate::config::valid_queue_name(queue) {
            return Err(QueueError::UnknownQueue(queue.to_string()));
        }
        let db = &self.inner.db;
        let now = self.now();
        dispatch!(db, pause(db, queue, reason, now))?;
        tracing::info!(target: TARGET, queue, reason, "queue paused");
        Ok(())
    }

    pub async fn resume(&self, queue: &str) -> Result<(), QueueError> {
        let db = &self.inner.db;
        dispatch!(db, resume(db, queue))?;
        tracing::info!(target: TARGET, queue, "queue resumed");
        self.wake(db, [queue]).await?;
        Ok(())
    }

    /// Check an enqueue and decide its row, before any SQL: the caller's transaction stays
    /// whole when it is refused.
    pub(crate) fn prepare<J: Job>(
        &self,
        source: Option<&Scope>,
        enqueue: Enqueue<J>,
    ) -> Result<Prepared, QueueError> {
        let args = serde_json::to_value(&enqueue.job).map_err(QueueError::Encode)?;
        self.prepare_value(source, J::NAME, args, || enqueue.job.key(), &enqueue)
    }

    /// An enqueue by the job's name and args (the scheduler, `schedule:run`): the type's `key`
    /// comes from the args, through the registry.
    pub(crate) fn prepare_named(
        &self,
        source: Option<&Scope>,
        name: &str,
        args: serde_json::Value,
        enqueue: &Enqueue<()>,
    ) -> Result<Prepared, QueueError> {
        let Some(job_type) = self.inner.registry.get(name) else {
            return Err(QueueError::UnknownJob(name.to_string()));
        };
        let registration = job_type.registration;
        let key = (registration.key)(args.clone()).map_err(QueueError::Encode)?;
        self.prepare_value(source, registration.name, args, || key, enqueue)
    }

    pub(super) fn prepare_value<X>(
        &self,
        source: Option<&Scope>,
        name: &'static str,
        args: serde_json::Value,
        job_key: impl FnOnce() -> Option<String>,
        enqueue: &Enqueue<X>,
    ) -> Result<Prepared, QueueError> {
        let registry = &self.inner.registry;
        if registry.is_off(name) {
            return Err(QueueError::Off { name });
        }
        let Some(job_type) = registry.get(name) else {
            return Err(QueueError::NotRegistered(name));
        };
        let options = &job_type.options;
        let size = args.to_string().len();
        let limit = self.inner.config.max_args_bytes;
        if size > limit {
            return Err(QueueError::ArgsTooLarge { size, limit });
        }
        let queue = enqueue
            .queue
            .clone()
            .unwrap_or_else(|| options.queue.to_string());
        if !registry.queues.contains(&queue) {
            return Err(QueueError::UnknownQueue(queue));
        }
        let key = match options.dedupe {
            Dedupe::None => None,
            _ => Some(
                enqueue
                    .key
                    .clone()
                    .or_else(job_key)
                    .unwrap_or_else(|| hash_args(&args)),
            ),
        };
        if key.as_ref().is_some_and(|key| key.len() > MAX_KEY) {
            return Err(QueueError::KeyTooLong);
        }
        // The scope the job runs with (item 4 of the spec).
        let (scope, guard_free) = if options.unscoped.is_some() {
            (None, true)
        } else if let Some(explicit) = &enqueue.scope {
            if let Some(reason) = explicit.unscoped_reason() {
                return Err(QueueError::Unscoped(reason));
            }
            (Some(explicit), true)
        } else if let Some(source) = source {
            if let Some(reason) = source.unscoped_reason() {
                return Err(QueueError::Unscoped(reason));
            }
            (Some(source), false)
        } else {
            (None, false)
        };
        let tenant = scope
            .and_then(Scope::tenant_id)
            .unwrap_or_default()
            .to_string();
        let user = scope.and_then(Scope::user_id).map(str::to_string);
        let values = scope.and_then(|scope| {
            let map: serde_json::Map<String, serde_json::Value> = scope
                .values()
                .map(|(key, value)| (key.to_string(), serde_json::Value::from(value)))
                .collect();
            (!map.is_empty()).then_some(serde_json::Value::Object(map))
        });
        if enqueue.brake {
            self.check_backlog(&queue)?;
        }
        let (mode, after_dead) = match options.dedupe {
            Dedupe::None => (None, None),
            Dedupe::Unique(mode) => (Some(mode.as_str()), options.after_dead),
            Dedupe::Debounce { .. } => (Some("pending"), options.after_dead),
            Dedupe::Throttle { .. } => (Some("pending"), None),
        };
        let expire_after = enqueue.expire_after.or(options.expire_after);
        Ok(Prepared {
            name,
            dedupe: options.dedupe,
            job: NewJob {
                name: name.to_string(),
                queue,
                priority: enqueue.priority.unwrap_or(options.priority),
                args,
                tenant,
                user,
                values,
                key,
                mode,
                delay_secs: enqueue.delay.unwrap_or_default().as_secs_f64(),
                run_at: enqueue.run_at,
                expire_after_ms: expire_after
                    .map(|after| i64::try_from(after.as_millis()).unwrap_or(i64::MAX)),
                max_attempts: enqueue
                    .attempts
                    .map(|attempts| i32::try_from(attempts).unwrap_or(i32::MAX)),
                timeout_ms: enqueue
                    .timeout
                    .map(|timeout| i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX)),
                sensitive: options.sensitive,
                guard_free,
                after_dead_secs: after_dead.map(|after| after.as_secs_f64()),
                schedule: enqueue.schedule.clone(),
                scheduled_for: enqueue.scheduled_for,
                chain: None,
                batch_id: None,
            },
        })
    }

    /// The brake: refuse when the watcher's last sample of `queue` is above `max_backlog`.
    fn check_backlog(&self, queue: &str) -> Result<(), QueueError> {
        self.check_backlog_plus(queue, 0)
    }

    /// The brake for `extra` jobs that go in at once: the sample plus them, against the limit.
    pub(super) fn check_backlog_plus(&self, queue: &str, extra: u64) -> Result<(), QueueError> {
        let limit = self.inner.config.max_backlog;
        if limit == 0 {
            return Ok(());
        }
        let waiting = self
            .inner
            .waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(queue)
            .copied()
            .unwrap_or(0);
        if waiting.saturating_add(extra) > limit {
            return Err(QueueError::Backlog {
                queue: queue.to_string(),
                waiting: limit,
            });
        }
        Ok(())
    }

    /// The SQL of one job, by its dedupe rule.
    pub(super) async fn insert<C: ConnectionTrait + TransactionTrait>(
        &self,
        conn: &C,
        prepared: &Prepared,
        now: Option<DateTime<Utc>>,
    ) -> Result<Outcome, QueueError> {
        let job = &prepared.job;
        let refused = |tenant: String| QueueError::TenantMismatch {
            tenant,
            job: prepared.name,
        };
        match prepared.dedupe {
            Dedupe::Debounce { wait, max_wait } => {
                let (wait, max_wait) = (wait.as_secs_f64(), max_wait.as_secs_f64());
                for _ in 0..KEY_TRIES {
                    match dispatch!(conn, debounce(conn, job, wait, max_wait, now))? {
                        Some((id, true)) => return Ok(new(id, false)),
                        Some((id, false)) => return Ok(quiet(Enqueued::Merged(JobId(id)))),
                        None => match dispatch!(conn, conflict(conn, job, now))? {
                            Conflict::Tenant(tenant) => return Err(refused(tenant)),
                            Conflict::Dead(dead, until) => {
                                return Ok(quiet(Enqueued::HeldByDead {
                                    dead: JobId(dead),
                                    until,
                                }));
                            }
                            Conflict::Holder(id) => return Ok(quiet(Enqueued::Merged(JobId(id)))),
                            Conflict::Gone => continue,
                        },
                    }
                }
                Err(key_kept_changing(prepared.name))
            }
            Dedupe::Throttle { period, drop } => {
                if !job.guard_free
                    && let Some(session) = dispatch!(conn, session_tenant(conn))?
                    && session != job.tenant
                {
                    return Err(refused(session));
                }
                let period = period.as_secs_f64();
                if drop {
                    Ok(
                        match dispatch!(conn, throttle_drop(conn, job, period, now))? {
                            Dropped::Throttled(until) => quiet(Enqueued::Throttled { until }),
                            Dropped::New(id, available) => new(id, available),
                            Dropped::Duplicate(id) => quiet(Enqueued::Duplicate(JobId(id))),
                            Dropped::Dead(dead, until) => quiet(Enqueued::HeldByDead {
                                dead: JobId(dead),
                                until,
                            }),
                        },
                    )
                } else {
                    let (id, inserted, available) =
                        dispatch!(conn, throttle_merge(conn, job, period, now))?;
                    Ok(if inserted {
                        new(id, available)
                    } else {
                        quiet(Enqueued::Merged(JobId(id)))
                    })
                }
            }
            _ => {
                for _ in 0..KEY_TRIES {
                    match dispatch!(conn, insert(conn, job, now))? {
                        Inserted::New(id, available) => return Ok(new(id, available)),
                        Inserted::Nothing => match dispatch!(conn, conflict(conn, job, now))? {
                            Conflict::Tenant(tenant) => return Err(refused(tenant)),
                            Conflict::Holder(id) => {
                                return Ok(quiet(Enqueued::Duplicate(JobId(id))));
                            }
                            Conflict::Dead(dead, until) => {
                                return Ok(quiet(Enqueued::HeldByDead {
                                    dead: JobId(dead),
                                    until,
                                }));
                            }
                            Conflict::Gone => continue,
                        },
                    }
                }
                Err(key_kept_changing(prepared.name))
            }
        }
    }

    /// Tell the workers that `queues` have a job, in `conn`'s transaction: the notice goes out
    /// at the commit. Off with `jobs.notify: false`, and while the breaker is open.
    pub(crate) async fn wake<'a, C: ConnectionTrait>(
        &self,
        conn: &C,
        queues: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), QueueError> {
        if !self.inner.config.notify || self.inner.quiet.load(Ordering::Relaxed) {
            return Ok(());
        }
        for queue in queues {
            self.inner
                .bus
                .publish_in(conn, Message::new(CHANNEL, queue))
                .await
                .map_err(bus_error)?;
        }
        Ok(())
    }

    /// Open or close the breaker from the notification queue's use, from 0 to 1: open above
    /// half, closed again below a quarter. A `warn` once a minute while open.
    pub(crate) fn observe_notification_usage(&self, usage: f64) -> bool {
        let quiet = &self.inner.quiet;
        if usage > 0.5 {
            quiet.store(true, Ordering::Relaxed);
        } else if usage < 0.25 {
            quiet.store(false, Ordering::Relaxed);
        }
        quiet.load(Ordering::Relaxed)
    }

    /// The watcher's sample of `queue`.
    pub(crate) fn set_waiting(&self, queue: &str, waiting: u64) {
        self.inner
            .waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(queue.to_string(), waiting);
    }
}

/// What the other jobs of a key get, once the chosen one went in.
fn joined(dedupe: Dedupe, chosen: Enqueued) -> Enqueued {
    match (dedupe, chosen) {
        (Dedupe::Debounce { .. }, Enqueued::New(id) | Enqueued::Merged(id)) => Enqueued::Merged(id),
        (_, Enqueued::New(id) | Enqueued::Duplicate(id) | Enqueued::Merged(id)) => {
            Enqueued::Duplicate(id)
        }
        (_, other) => other,
    }
}

fn new(id: i64, available: bool) -> Outcome {
    Outcome {
        enqueued: Enqueued::New(JobId(id)),
        available,
    }
}

fn quiet(enqueued: Enqueued) -> Outcome {
    Outcome {
        enqueued,
        available: false,
    }
}

fn key_kept_changing(name: &str) -> QueueError {
    QueueError::Database(DbErr::Custom(format!(
        "job `{name}`: the job that held its key ended {KEY_TRIES} times while this one went in; \
         try again"
    )))
}

fn bus_error(error: BusError) -> QueueError {
    match error {
        BusError::Database(error) => QueueError::from_db(error),
        other => QueueError::Database(DbErr::Custom(other.to_string())),
    }
}

/// The key of a job without one: the sha-256 of its args as canonical JSON, in hex.
fn hash_args(args: &serde_json::Value) -> String {
    let digest = Sha256::digest(super::canonical_json(args).as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The filter of a scoped connection: its scope's tenant, or every tenant when unscoped.
/// `None` for a raw connection, which the driver reads from the session.
pub(super) async fn filter_of<C: JobConnection>(conn: &C) -> Result<Option<Filter>, QueueError> {
    Ok(conn.__scope().map(|scope| Filter {
        all: scope.is_unscoped(),
        tenant: scope.tenant_id().unwrap_or_default().to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_of_args_is_stable_whatever_the_order() {
        let a = serde_json::json!({"b": 1, "a": [1, {"y": 2, "x": 1}]});
        let b = serde_json::json!({"a": [1, {"x": 1, "y": 2}], "b": 1});
        assert_eq!(hash_args(&a), hash_args(&b));
        assert_eq!(hash_args(&a).len(), 64);
    }

    #[test]
    fn the_jobs_of_a_key_take_the_chosen_ones_result() {
        let debounce = Dedupe::Debounce {
            wait: Duration::from_secs(1),
            max_wait: Duration::from_secs(10),
        };
        let unique = Dedupe::Unique(super::super::UniqueMode::Pending);
        assert_eq!(
            joined(debounce, Enqueued::New(JobId(4))),
            Enqueued::Merged(JobId(4))
        );
        assert_eq!(
            joined(unique, Enqueued::New(JobId(4))),
            Enqueued::Duplicate(JobId(4))
        );
        let until = Utc::now();
        let held = Enqueued::HeldByDead {
            dead: JobId(2),
            until,
        };
        assert_eq!(joined(unique, held), held);
    }
}
