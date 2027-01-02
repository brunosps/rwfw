//! The scope of a request: resolved once, and the transaction of [`ScopedDb`], which the layer
//! commits or rolls back when the handler is done.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};

use axum::extract::{FromRef, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseBackend, DatabaseConnection, DatabaseTransaction, DbErr,
    ExecResult, IsolationLevel, QueryResult, Statement, TransactionError, TransactionTrait,
};
use tokio::sync::{Mutex, MutexGuard};

use super::Scope;
use super::resolver::{ErasedResolver, ScopeResolver, user_scope};
use crate::api_tokens::{TokenAccess, answers};
use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::authz::guests::{GuestAccess, GuestOnly};
use crate::error::AppError;
use crate::input::Authorize;

const NO_LAYER: &str = "ScopedDb needs the scope layer that RwfwApp::build adds; this route was \
                        added outside it";
const ENDED: &str = "this ScopedDb ended with its request or job; for work that outlives it, \
                     clone `db.scope()` and call `scope.begin(&state.db)` (docs/TENANCY.md)";
const HELD_ENDED: &str = "the preview's transaction ended: a mail's context in a preview cannot \
                          commit or roll back";
const TOKEN_STOPPED: &str = "the API token of this request stopped serving, so what it wrote was \
                             rolled back";
const IN_RESOLVER: &str = "a scope resolver cannot use the request's ScopedDb, which depends on \
                           it; open `Scope::begin` with the scope the check needs";

/// A response extension: the request's transaction rolls back instead of committing. Every
/// `AppError` answer has it; an app with an error type of its own adds it to its answers.
#[derive(Debug, Clone, Copy)]
pub struct Rollback;

/// What the app keeps of the scope: its resolver and, on Postgres, the pool of the requests'
/// transactions.
#[derive(Default)]
pub(crate) struct Scoping {
    resolver: Option<Arc<dyn ErasedResolver>>,
    /// `None` on SQLite, where a [`ScopedDb`] runs each statement on `state.db`.
    pool: Option<DatabaseConnection>,
}

impl Scoping {
    pub(crate) fn new(
        resolver: Option<Arc<dyn ErasedResolver>>,
        pool: Option<DatabaseConnection>,
    ) -> Self {
        Self { resolver, pool }
    }

    pub(crate) fn resolver_of(resolver: impl ScopeResolver) -> Arc<dyn ErasedResolver> {
        Arc::new(resolver)
    }

    /// Whether the app's requests have a tenant, as far as its resolver says.
    pub(crate) fn names_tenant(&self) -> bool {
        self.resolver
            .as_ref()
            .is_some_and(|resolver| resolver.names_tenant())
    }

    pub(crate) fn has_resolver(&self) -> bool {
        self.resolver.is_some()
    }

    /// The pool of the requests' transactions: `None` on SQLite and in an app that serves no
    /// request. Only the harness reads it (`app.jobs()`).
    #[cfg(feature = "testing")]
    pub(crate) fn pool(&self) -> Option<&DatabaseConnection> {
        self.pool.as_ref()
    }
}

/// The resolved scope, kept in the request's extensions.
#[derive(Clone)]
struct ResolvedScope(Scope);

/// In the extensions while the resolver runs, so `auth.db()` inside it fails clearly.
#[derive(Clone)]
struct Resolving;

/// What the layer puts in each request: the shared state of the request's [`ScopedDb`], made the
/// first time one is asked for.
#[derive(Clone, Default)]
pub(crate) struct RequestSlot(Arc<OnceLock<Arc<Shared>>>);

impl RequestSlot {
    /// Whether the request holds a transaction of the pool now. A statement that is running counts.
    pub(crate) fn is_open(&self) -> bool {
        self.0.get().is_some_and(|shared| {
            matches!(shared.conn, Conn::Pool(_))
                && shared
                    .state
                    .try_lock()
                    .map_or(true, |state| matches!(&*state, TxState::Open(_)))
        })
    }
}

/// The layer around the routes: gives each request its slot, and when the handler is done
/// commits the transaction, or rolls it back on an `AppError` ([`Rollback`]) or a 5xx. A commit
/// that fails turns the answer into a 500, so the client does not believe it was saved.
pub(crate) async fn scope_middleware(mut request: Request, next: Next) -> Response {
    let slot = RequestSlot::default();
    request.extensions_mut().insert(slot.clone());
    let response = next.run(request).await;
    let Some(shared) = slot.0.get() else {
        return response;
    };
    let rollback =
        response.extensions().get::<Rollback>().is_some() || response.status().is_server_error();
    let ended = shared.finish(rollback).await;
    if shared.guard.as_ref().is_some_and(Guard::has_stopped) {
        let mut response = answers::unauthorized();
        response.extensions_mut().insert(Rollback);
        return response;
    }
    match ended {
        Ok(()) => response,
        Err(error) => commit_failed(&error),
    }
}

/// The answer of a commit that failed: a 500. A full notification queue of Postgres gets its
/// explanation in the log, at the bus's target.
fn commit_failed(error: &DbErr) -> Response {
    if crate::db_errors::is_notify_queue_full(error) {
        tracing::error!(target: "rwfw::bus", "{}", crate::bus::QUEUE_FULL);
    }
    AppError::Internal(anyhow::anyhow!(
        "the request's transaction did not commit: {error}"
    ))
    .into_response()
}

/// The tenant of the request's scope, when it was resolved already: `None` before, which the
/// checks of `authz` take as a request without a tenant.
pub(crate) fn resolved_tenant(parts: &Parts) -> Option<String> {
    parts
        .extensions
        .get::<ResolvedScope>()
        .and_then(|ResolvedScope(scope)| scope.tenant_id().map(str::to_string))
}

/// The request's scope: from the cache, else from the app's resolver, else the user alone.
pub(crate) async fn resolve(parts: &mut Parts, state: &AppState) -> Result<Scope, AppError> {
    if let Some(ResolvedScope(scope)) = parts.extensions.get::<ResolvedScope>() {
        return Ok(scope.clone());
    }
    if parts.extensions.get::<Resolving>().is_some() {
        return Err(AppError::Internal(anyhow::anyhow!(IN_RESOLVER)));
    }
    let scope = match state.scoping().resolver.clone() {
        Some(resolver) => {
            parts.extensions.insert(Resolving);
            let mut auth = Authorize::new(parts, state);
            let result = resolver.resolve_boxed(&mut auth).await;
            parts.extensions.remove::<Resolving>();
            result?
        }
        None => user_scope(parts.extensions.get::<CurrentUser>()),
    };
    let scope = match parts.extensions.get::<Arc<TokenAccess>>() {
        Some(token) => token.impose(scope)?,
        None => scope,
    };
    let scope = match parts.extensions.get::<Arc<GuestAccess>>() {
        Some(guest) => scope.of_guest(guest.ticket_owner(&state.config)),
        None => scope,
    };
    if scope.is_guest_only() {
        GuestOnly::leave_out(&mut parts.extensions);
    }
    crate::trace::record::tenant(scope.tenant_id());
    parts.extensions.insert(ResolvedScope(scope.clone()));
    Ok(scope)
}

/// Resolve the scope before the route asks, and forget it: a layer closer to the handler may still
/// add what the resolver reads. What stays is who asks, when the scope is only a guest's.
pub(crate) async fn resolve_ahead(parts: &mut Parts, state: &AppState) -> Result<(), AppError> {
    let before = parts.extensions.get::<ResolvedScope>().is_some();
    resolve(parts, state).await?;
    if !before {
        parts.extensions.remove::<ResolvedScope>();
    }
    Ok(())
}

/// The request's [`ScopedDb`]: every one of a request shares the same transaction.
pub(crate) async fn scoped_db(parts: &mut Parts, state: &AppState) -> Result<ScopedDb, AppError> {
    let slot = parts
        .extensions
        .get::<RequestSlot>()
        .cloned()
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!(NO_LAYER)))?;
    if let Some(shared) = slot.0.get() {
        return Ok(ScopedDb {
            shared: shared.clone(),
        });
    }
    let scope = resolve(parts, state).await?;
    // A request that only reads commits nothing worth asking for again.
    let guard = parts
        .extensions
        .get::<Arc<TokenAccess>>()
        .filter(|_| !parts.method.is_safe())
        .map(|token| Guard {
            token: token.clone(),
            state: state.clone(),
        });
    let shared = slot
        .0
        .get_or_init(|| Arc::new(Shared::new(scope, Conn::of(state)).guarded(guard)))
        .clone();
    Ok(ScopedDb { shared })
}

impl<S> FromRequestParts<S> for Scope
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        resolve(parts, &AppState::from_ref(state)).await
    }
}

/// The database of a handler, in the request's transaction, with the request's scope.
///
/// ```ignore
/// async fn show(db: ScopedDb, Path((_, id)): Path<(Uuid, Uuid)>) -> Result<Html<String>, AppError> {
///     let item = sql!("SELECT * FROM items WHERE id = {id}").optional(&db).await?;
///     ..
/// }
/// ```
///
/// - It works where `state.db` works: `sql!`, entities, a repository over `C: ConnectionTrait`.
/// - The transaction opens at the first statement, on a pool of its own, with the scope set.
///   Every clone shares it. `db.begin()` opens a savepoint in it.
/// - When the handler is done it commits, also for a 4xx the handler returned as `Ok`. It rolls
///   back when the handler returned an `AppError`, the answer is a 5xx or the handler panicked.
/// - [`commit`](Self::commit) and [`rollback`](Self::rollback) end it halfway; the next
///   statement opens another with the same scope.
/// - Used after the request ended (in a `tokio::spawn`), it fails: clone [`scope`](Self::scope)
///   and call `scope.begin(&state.db)` there.
///
/// On SQLite there is no transaction per request, since its pool has one connection: each
/// statement commits on its own, as on `state.db`, and `db.begin()` opens a real transaction.
#[derive(Clone)]
pub struct ScopedDb {
    shared: Arc<Shared>,
}

impl<S> FromRequestParts<S> for ScopedDb
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        scoped_db(parts, &AppState::from_ref(state)).await
    }
}

impl std::fmt::Debug for ScopedDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopedDb")
            .field("scope", &self.shared.scope)
            .finish_non_exhaustive()
    }
}

impl ScopedDb {
    /// A job's database (`ctx.db()`): on Postgres the transaction opens at the first statement,
    /// on `pool` (the jobs' pool), with the job's scope; on SQLite each statement runs on `db`.
    pub(crate) fn for_job(
        scope: Scope,
        pool: Option<DatabaseConnection>,
        db: DatabaseConnection,
    ) -> Self {
        let conn = match pool {
            Some(pool) => Conn::Pool(pool),
            None => Conn::Direct(db),
        };
        Self {
            shared: Arc::new(Shared::new(scope, conn)),
        }
    }

    /// A socket call's database (`call.db()`): as a request's, on the requests' pool with
    /// `scope`, which the call's supervisor ends with [`finish`](Self::finish).
    pub(crate) fn for_call(scope: Scope, state: &AppState) -> Self {
        Self {
            shared: Arc::new(Shared::new(scope, Conn::of(state))),
        }
    }

    /// The database of a token's call (`ApiToken::run`): as a request's, in the token's tenant,
    /// with the token read again before each commit.
    pub(crate) fn for_token(token: Arc<TokenAccess>, state: &AppState) -> Self {
        let scope = token.scope();
        let guard = Guard {
            token,
            state: state.clone(),
        };
        Self {
            shared: Arc::new(Shared::new(scope, Conn::of(state)).guarded(Some(guard))),
        }
    }

    /// End it as the scope layer ends a request's: commit, or roll back with `rollback`, what
    /// is open, and refuse anything after.
    pub(crate) async fn finish(&self, rollback: bool) -> Result<(), DbErr> {
        self.shared.finish(rollback).await
    }

    /// A database inside `tx`, which the caller ends with
    /// [`take_transaction`](Self::take_transaction): a mail's preview, on both databases. A
    /// commit or a rollback inside ends it, and the statements after fail.
    pub(crate) fn held(scope: Scope, tx: DatabaseTransaction) -> Self {
        let backend = tx.get_database_backend();
        Self {
            shared: Arc::new(Shared {
                scope,
                conn: Conn::Held(backend),
                state: Mutex::new(TxState::Open(tx)),
                undo: std::sync::Mutex::default(),
                guard: None,
                step: AtomicU8::new(NO_STEP),
            }),
        }
    }

    /// End it, and hand over the transaction it has open, if any: the worker writes the job's
    /// completion in it and commits. Anything after fails as after a request.
    pub(crate) async fn take_transaction(&self) -> Option<DatabaseTransaction> {
        let previous = std::mem::replace(&mut *self.shared.state.lock().await, TxState::Ended);
        self.shared.settle(false);
        match previous {
            TxState::Open(tx) => Some(tx),
            TxState::Idle | TxState::Ended => None,
        }
    }

    /// Hand over the transaction open now, if any, and go on: the next statement opens another
    /// with the same scope. A step of a job (R29) writes its record in it and ends it, then says
    /// how with [`transaction_ended`](Self::transaction_ended). An error once the attempt ended.
    pub(crate) async fn take_open(&self) -> Result<Option<DatabaseTransaction>, DbErr> {
        let mut state = self.shared.state.lock().await;
        match std::mem::replace(&mut *state, TxState::Idle) {
            TxState::Open(tx) => Ok(Some(tx)),
            TxState::Idle => Ok(None),
            TxState::Ended => {
                *state = TxState::Ended;
                Err(DbErr::Custom(ENDED.into()))
            }
        }
    }

    /// The transaction of [`take_open`](Self::take_open) ended: its hooks run if it rolled back.
    pub(crate) fn transaction_ended(&self, rolled_back: bool) {
        self.shared.settle(rolled_back);
    }

    /// A step of a job begins: until it ends, `commit` and `rollback` are refused, since what it
    /// writes ends with its record.
    pub(crate) fn step_begins(&self) {
        self.shared.step.store(IN_STEP, Ordering::Release);
    }

    /// The step ended: whether it tried to commit or roll back. A step dropped halfway never gets
    /// here, and the refusal stays to the end of the attempt.
    pub(crate) fn step_ends(&self) -> bool {
        self.shared.step.swap(NO_STEP, Ordering::AcqRel) == BROKEN_STEP
    }

    /// The request's scope: clone it for work that outlives the request.
    pub fn scope(&self) -> &Scope {
        &self.shared.scope
    }

    /// Commit what was done so far. The next statement opens another transaction with the same
    /// scope: to keep a failed attempt and then return the error, for instance. No-op on SQLite.
    ///
    /// Inside a step of a job it is an error, and the job dies: the step commits what it wrote.
    pub async fn commit(&self) -> Result<(), DbErr> {
        self.shared.outside_a_step()?;
        self.shared.end_now(false).await
    }

    /// Roll back what was done so far, and go on as [`commit`](Self::commit) does.
    pub async fn rollback(&self) -> Result<(), DbErr> {
        self.shared.outside_a_step()?;
        self.shared.end_now(true).await
    }

    /// Run `undo` if the transaction open now rolls back: when the request ends with an error,
    /// or at [`rollback`](Self::rollback). Only where the request has a transaction (Postgres).
    pub(crate) fn on_rollback(&self, undo: Box<dyn FnOnce() + Send>) {
        if matches!(self.shared.conn, Conn::Pool(_)) {
            self.shared
                .undo
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(undo);
        }
    }
}

enum Conn {
    /// Postgres: the requests' pool, where the transaction opens.
    Pool(DatabaseConnection),
    /// SQLite: `state.db`, each statement on its own.
    Direct(DatabaseConnection),
    /// A transaction someone else opened and ends: a mail's preview, which always rolls back.
    Held(DatabaseBackend),
}

impl Conn {
    /// The connections of the requests.
    fn of(state: &AppState) -> Self {
        match &state.scoping().pool {
            Some(pool) => Conn::Pool(pool.clone()),
            None => Conn::Direct(state.db.clone()),
        }
    }
}

enum TxState {
    Idle,
    Open(DatabaseTransaction),
    Ended,
}

/// What a commit asks first, in a request that came with an API token: whether it still serves,
/// with the token and its owner's account locked until the commit ends. A revocation, or a change
/// of password, that returned leaves nothing of that token to be written after it.
struct Guard {
    token: Arc<TokenAccess>,
    state: AppState,
}

impl Guard {
    fn has_stopped(&self) -> bool {
        self.token.has_stopped()
    }

    async fn ask(&self, tx: &DatabaseTransaction) -> Result<(), DbErr> {
        match self.token.still(&self.state, tx, true).await {
            Ok(()) => Ok(()),
            Err(_) if self.has_stopped() => Err(DbErr::Custom(TOKEN_STOPPED.into())),
            Err(error) => Err(DbErr::Custom(format!(
                "the API token could not be read again before the commit: {error}"
            ))),
        }
    }
}

struct Shared {
    scope: Scope,
    conn: Conn,
    state: Mutex<TxState>,
    /// What runs if the open transaction rolls back ([`ScopedDb::on_rollback`]).
    undo: std::sync::Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    guard: Option<Guard>,
    /// Of a job: whether a step runs ([`NO_STEP`], [`IN_STEP`]), and whether it asked for a commit
    /// or a rollback ([`BROKEN_STEP`]).
    step: AtomicU8,
}

const NO_STEP: u8 = 0;
const IN_STEP: u8 = 1;
const BROKEN_STEP: u8 = 2;

impl Shared {
    fn new(scope: Scope, conn: Conn) -> Self {
        Self {
            scope,
            conn,
            state: Mutex::new(TxState::Idle),
            undo: std::sync::Mutex::default(),
            guard: None,
            step: AtomicU8::new(NO_STEP),
        }
    }

    fn outside_a_step(&self) -> Result<(), DbErr> {
        if self.step.load(Ordering::Acquire) == NO_STEP {
            return Ok(());
        }
        self.step.store(BROKEN_STEP, Ordering::Release);
        Err(DbErr::Custom(
            "a step of a job commits what it writes with its record: no commit() nor rollback() of \
             ctx.db() inside ctx.step(..)"
                .into(),
        ))
    }

    fn guarded(mut self, guard: Option<Guard>) -> Self {
        self.guard = guard;
        self
    }

    /// Commit, once the guard, if any, says yes; else roll back.
    async fn commit(&self, tx: DatabaseTransaction) -> Result<(), DbErr> {
        if let Some(guard) = &self.guard
            && let Err(error) = guard.ask(&tx).await
        {
            let _ = tx.rollback().await;
            return Err(error);
        }
        tx.commit().await
    }

    /// The open transaction ended: run the hooks if it rolled back, drop them if not.
    fn settle(&self, rolled_back: bool) {
        let hooks = std::mem::take(
            &mut *self
                .undo
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if rolled_back {
            for hook in hooks {
                hook();
            }
        }
    }

    /// The open transaction, opened now on the pool when there is none. Not on SQLite.
    async fn open(&self, conn: &Conn) -> Result<MutexGuard<'_, TxState>, DbErr> {
        let mut state = self.state.lock().await;
        match (&*state, conn) {
            (TxState::Open(_), _) => {}
            (TxState::Ended, _) => return Err(DbErr::Custom(ENDED.into())),
            (TxState::Idle, Conn::Pool(pool)) => {
                let tx = self.scope.begin(pool).await?.into_inner();
                *state = TxState::Open(tx);
            }
            (TxState::Idle, _) => return Err(DbErr::Custom(HELD_ENDED.into())),
        }
        Ok(state)
    }

    /// Fail once the request ended. SQLite only.
    async fn live(&self) -> Result<(), DbErr> {
        match &*self.state.lock().await {
            TxState::Ended => Err(DbErr::Custom(ENDED.into())),
            _ => Ok(()),
        }
    }

    /// End the request: commit or roll back what is open, and refuse anything after.
    async fn finish(&self, rollback: bool) -> Result<(), DbErr> {
        let previous = std::mem::replace(&mut *self.state.lock().await, TxState::Ended);
        let result = match previous {
            TxState::Open(tx) if rollback => tx.rollback().await,
            TxState::Open(tx) => self.commit(tx).await,
            TxState::Idle | TxState::Ended => Ok(()),
        };
        self.settle(rollback || result.is_err());
        result
    }

    /// End what is open now, and go back to idle.
    async fn end_now(&self, rollback: bool) -> Result<(), DbErr> {
        let mut state = self.state.lock().await;
        let result = match std::mem::replace(&mut *state, TxState::Idle) {
            TxState::Open(tx) if rollback => tx.rollback().await,
            TxState::Open(tx) => self.commit(tx).await,
            TxState::Idle => Ok(()),
            TxState::Ended => {
                *state = TxState::Ended;
                return Err(DbErr::Custom(ENDED.into()));
            }
        };
        self.settle(rollback || result.is_err());
        result
    }

    /// A refusal of row-level security names the parts of the scope that were set.
    fn annotate(&self, error: DbErr) -> DbErr {
        if crate::db_errors::is_row_security_refusal(&error) {
            let scope = format!("(scope: {})", self.scope.summary());
            crate::db_errors::note_row_security_refusal(&error, &scope)
        } else {
            error
        }
    }
}

fn open_tx(state: &TxState) -> &DatabaseTransaction {
    match state {
        TxState::Open(tx) => tx,
        _ => unreachable!("Shared::open leaves the transaction open"),
    }
}

#[async_trait::async_trait]
impl ConnectionTrait for ScopedDb {
    fn get_database_backend(&self) -> DatabaseBackend {
        match &self.shared.conn {
            Conn::Pool(_) => DatabaseBackend::Postgres,
            Conn::Direct(db) => db.get_database_backend(),
            Conn::Held(backend) => *backend,
        }
    }

    async fn execute(&self, stmt: Statement) -> Result<ExecResult, DbErr> {
        match &self.shared.conn {
            Conn::Pool(_) | Conn::Held(_) => {
                let state = self.shared.open(&self.shared.conn).await?;
                open_tx(&state)
                    .execute(stmt)
                    .await
                    .map_err(|e| self.shared.annotate(e))
            }
            Conn::Direct(db) => {
                self.shared.live().await?;
                db.execute(stmt).await
            }
        }
    }

    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        match &self.shared.conn {
            Conn::Pool(_) | Conn::Held(_) => {
                let state = self.shared.open(&self.shared.conn).await?;
                open_tx(&state)
                    .execute_unprepared(sql)
                    .await
                    .map_err(|e| self.shared.annotate(e))
            }
            Conn::Direct(db) => {
                self.shared.live().await?;
                db.execute_unprepared(sql).await
            }
        }
    }

    async fn query_one(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr> {
        match &self.shared.conn {
            Conn::Pool(_) | Conn::Held(_) => {
                let state = self.shared.open(&self.shared.conn).await?;
                open_tx(&state)
                    .query_one(stmt)
                    .await
                    .map_err(|e| self.shared.annotate(e))
            }
            Conn::Direct(db) => {
                self.shared.live().await?;
                db.query_one(stmt).await
            }
        }
    }

    async fn query_all(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr> {
        match &self.shared.conn {
            Conn::Pool(_) | Conn::Held(_) => {
                let state = self.shared.open(&self.shared.conn).await?;
                open_tx(&state)
                    .query_all(stmt)
                    .await
                    .map_err(|e| self.shared.annotate(e))
            }
            Conn::Direct(db) => {
                self.shared.live().await?;
                db.query_all(stmt).await
            }
        }
    }
}

#[async_trait::async_trait]
impl TransactionTrait for ScopedDb {
    /// A savepoint in the request's transaction on Postgres; a transaction on SQLite.
    async fn begin(&self) -> Result<DatabaseTransaction, DbErr> {
        self.begin_with_config(None, None).await
    }

    async fn begin_with_config(
        &self,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<DatabaseTransaction, DbErr> {
        match &self.shared.conn {
            Conn::Pool(_) | Conn::Held(_) => {
                let state = self.shared.open(&self.shared.conn).await?;
                open_tx(&state)
                    .begin_with_config(isolation_level, access_mode)
                    .await
            }
            Conn::Direct(db) => {
                self.shared.live().await?;
                db.begin_with_config(isolation_level, access_mode).await
            }
        }
    }

    async fn transaction<F, T, E>(&self, callback: F) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, E>> + Send + 'c>,
            > + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        self.transaction_with_config(callback, None, None).await
    }

    /// Runs `callback` in a savepoint, and lets go of the request's transaction meanwhile, so the
    /// callback may use the `ScopedDb` too.
    async fn transaction_with_config<F, T, E>(
        &self,
        callback: F,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, E>> + Send + 'c>,
            > + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        let tx = self
            .begin_with_config(isolation_level, access_mode)
            .await
            .map_err(TransactionError::Connection)?;
        match callback(&tx).await {
            Ok(value) => {
                tx.commit().await.map_err(TransactionError::Connection)?;
                Ok(value)
            }
            Err(error) => {
                tx.rollback().await.map_err(TransactionError::Connection)?;
                Err(TransactionError::Transaction(error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::{Context, SubscriberExt};

    use super::*;

    /// The events logged: target and message.
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<(String, String)>>>);

    struct Text(String);

    impl Visit for Text {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            let mut text = Text(String::new());
            event.record(&mut text);
            self.0
                .lock()
                .unwrap()
                .push((event.metadata().target().to_string(), text.0));
        }
    }

    fn logged(error: DbErr) -> (Response, Vec<(String, String)>) {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        let response = tracing::subscriber::with_default(subscriber, || commit_failed(&error));
        let events = capture.0.lock().unwrap().clone();
        (response, events)
    }

    /// The commit of the request failed on Postgres's full notification queue (SQLSTATE
    /// 54000): a 500, and the explanation in the log at the bus's target.
    #[test]
    fn a_commit_on_a_full_queue_logs_the_explanation() {
        let (response, events) = logged(crate::db_errors::answered(
            "54000",
            "too many notifications in the NOTIFY queue",
        ));
        assert_eq!(
            response.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );
        assert!(
            events
                .iter()
                .any(|(target, message)| target == "rwfw::bus" && message == crate::bus::QUEUE_FULL),
            "{events:?}"
        );
    }

    #[test]
    fn another_commit_failure_says_nothing_of_the_bus() {
        let (response, events) = logged(crate::db_errors::answered("40P01", "deadlock detected"));
        assert_eq!(
            response.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );
        assert!(
            events.iter().all(|(target, _)| target != "rwfw::bus"),
            "{events:?}"
        );
    }
}
