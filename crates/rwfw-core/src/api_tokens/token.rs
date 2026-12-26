//! The token of a request: the extractor, and the database and the checks of work that outlives
//! the request's own transaction, such as a tool of an MCP server.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{FromRef, FromRequestParts, OptionalFromRequestParts};
use axum::http::request::Parts;
use axum::response::Response;
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, TransactionTrait};
use uuid::Uuid;

use super::live::{self, Stop};
use super::store::{self, Key};
use super::{answers, kind};
use crate::app::AppState;
use crate::authz::{Actor, Authz, AuthzId, Marker, Named};
use crate::error::AppError;
use crate::scope::{RequestSlot, Scope, ScopedDb};

/// The token that answered a check: what an app writes in its own record. The `owner` and the
/// `created_by` say whose it is; they did not act.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TokenActor {
    pub id: Uuid,
    pub name: String,
    /// The account of a personal token.
    pub owner: Option<Uuid>,
    pub created_by: Option<Uuid>,
}

/// The live token of a request: an extension of a marked route.
#[derive(Debug)]
pub(crate) struct TokenAccess {
    pub(crate) key: Key,
    /// The hash of the value it came with, to read it again.
    pub(crate) hash: String,
    /// A check of a resource ran, or the handler said why none is needed.
    pub(crate) checked: AtomicBool,
    /// It stopped while the request ran: the answer is a 401, whatever the handler gave.
    pub(crate) stopped: AtomicBool,
}

impl TokenAccess {
    pub(crate) fn new(key: Key, hash: String) -> Self {
        TokenAccess {
            key,
            hash,
            checked: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }

    pub(crate) fn mark(&self) {
        self.checked.store(true, Ordering::Relaxed);
    }

    pub(crate) fn has_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    pub(crate) fn actor(&self) -> TokenActor {
        TokenActor {
            id: self.key.id,
            name: self.key.name.clone(),
            owner: self.key.owner,
            created_by: self.key.created_by,
        }
    }

    pub(crate) fn tenant(&self) -> Option<&str> {
        self.key.target.tenant_id()
    }

    /// Whose its upload tickets are.
    fn ticket_owner(&self) -> String {
        format!("token:{}", self.key.id)
    }

    /// The scope of its requests: its tenant and nobody as the user.
    pub(crate) fn scope(&self) -> Scope {
        Scope::new().of_token(self.tenant(), self.ticket_owner())
    }

    /// The scope a request of it runs with, from the one the app's resolver gave: the tenant is
    /// the token's, whatever the resolver said.
    pub(crate) fn impose(&self, scope: Scope) -> Result<Scope, AppError> {
        if let Some(reason) = scope.unscoped_reason() {
            return Err(AppError::Internal(anyhow::anyhow!(
                "the scope resolver gave an unscoped scope ({reason}) to a request with an API \
                 token, which reaches one resource only"
            )));
        }
        Ok(scope.of_token(self.tenant(), self.ticket_owner()))
    }

    /// The scope of a request that names the tenant itself: a 404 when it is not the token's.
    pub(crate) fn claim(&self, tenant: &str) -> Result<Scope, AppError> {
        if self.tenant() == Some(tenant) {
            Ok(self.scope())
        } else {
            Err(AppError::NotFound("Not found".into()))
        }
    }

    async fn read(&self, state: &AppState, db: &impl ConnectionTrait) -> Result<Key, AppError> {
        live::served(state, db, &self.hash)
            .await?
            .map_err(|stop| self.stop(stop))
    }

    /// [`still`](Self::still) without the role of the owner, for a check that has only a
    /// connection.
    pub(crate) async fn serves(
        &self,
        state: &AppState,
        db: &impl ConnectionTrait,
    ) -> Result<(), AppError> {
        self.read(state, db).await.map(|_| ())
    }

    fn stop(&self, stop: Stop) -> AppError {
        self.stopped.store(true, Ordering::Relaxed);
        refused(stop, Some(self.key.id));
        answers::invalid()
    }

    /// Everything the door checks, again and in `db`, by the value the request came with: an error
    /// 401 once it stopped, which the request then answers. `hold` takes the locks first, so a
    /// revocation waits until `db`'s transaction ends: right before a commit, and never while a body
    /// is still to come.
    pub(crate) async fn still<C>(
        &self,
        state: &AppState,
        db: &C,
        hold: bool,
    ) -> Result<(), AppError>
    where
        C: ConnectionTrait + TransactionTrait,
    {
        if hold {
            store::hold(db, &self.key).await?;
        }
        let key = self.read(state, db).await?;
        if let Some(owner) = key.owner
            && !live::owner_holds(state, db, &key.target, &key.role, owner).await?
        {
            return Err(self.stop(Stop::Role));
        }
        Ok(())
    }
}

/// One line for a token that did not serve, with the reason nobody else gets.
pub(super) fn refused(stop: Stop, id: Option<Uuid>) {
    let id = id.map(|id| id.to_string()).unwrap_or_default();
    tracing::info!(target: "rwfw::api_tokens", token = %id, reason = ?stop, "API token refused");
}

/// `token: ApiToken` in a handler of a marked route: the token of the request, or a 401 for
/// whoever sent none, signed in or not. `Option<ApiToken>` for a route both use.
///
/// Asking for it is not a check: an answer still needs one of a resource (`authz.find`..), or a
/// [`skip`](Self::skip) that says why.
#[derive(Clone)]
pub struct ApiToken {
    access: Arc<TokenAccess>,
    state: AppState,
    marker: Option<Arc<AtomicBool>>,
    request: Option<RequestSlot>,
}

impl std::fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiToken")
            .field("id", &self.access.key.id)
            .field("name", &self.access.key.name)
            .finish_non_exhaustive()
    }
}

impl ApiToken {
    pub(crate) fn of(parts: &Parts, state: &AppState) -> Option<Self> {
        let access = parts.extensions.get::<Arc<TokenAccess>>()?.clone();
        Some(ApiToken {
            access,
            state: state.clone(),
            marker: parts
                .extensions
                .get::<Marker>()
                .map(|marker| marker.0.clone()),
            request: parts.extensions.get::<RequestSlot>().cloned(),
        })
    }

    pub fn id(&self) -> Uuid {
        self.access.key.id
    }

    pub fn name(&self) -> &str {
        &self.access.key.name
    }

    /// The account of a personal token.
    pub fn owner(&self) -> Option<Uuid> {
        self.access.key.owner
    }

    pub fn created_by(&self) -> Option<Uuid> {
        self.access.key.created_by
    }

    pub fn expires_at(&self) -> DateTime<Utc> {
        self.access.key.expires_at
    }

    /// The type of the resource: a `Resource::KIND`, or the name of a [`Kind`](super::Kind).
    pub fn kind(&self) -> &str {
        &self.access.key.target.kind
    }

    /// The resource's id, by its type.
    pub fn resource<T: AuthzId>(&self) -> Result<T, AppError> {
        kind::parse(self.kind(), &self.access.key.target.id)
    }

    /// The role, by its name.
    pub fn role_name(&self) -> &str {
        &self.access.key.role
    }

    /// The role, by its type.
    pub fn role<R: Named>(&self) -> Result<R, AppError> {
        R::from_name(self.role_name()).ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "api_tokens: `{}` is not a role of {}",
                self.role_name(),
                std::any::type_name::<R>()
            ))
        })
    }

    pub fn tenant(&self) -> Option<&str> {
        self.access.tenant()
    }

    /// The tenant of the token and nobody as the user: for `scope.begin(..)` in work of the app's
    /// own. [`run`](Self::run) reads the token again, which this does not.
    pub fn scope(&self) -> Scope {
        self.access.scope()
    }

    pub fn actor(&self) -> Actor {
        Actor::Token(self.access.actor())
    }

    /// Say why the route answers a token without checking a resource: the `initialize` of an MCP
    /// server, a list of what the app can do.
    pub fn skip(&self, reason: &'static str) {
        let _ = reason;
        self.access.mark();
        if let Some(marker) = &self.marker {
            marker.store(true, Ordering::Relaxed);
        }
    }

    /// Read the token again in `db`, with everything the door checks: a 401 once it stopped. The
    /// request's own transaction does it before each commit; a handler calls it where nothing
    /// rolls back, before it writes: on SQLite after a body it read itself, before a file it
    /// keeps, before a call to another service.
    pub async fn fresh<C>(&self, db: &C) -> Result<(), AppError>
    where
        C: ConnectionTrait + TransactionTrait,
    {
        self.access.still(&self.state, db, false).await
    }

    /// Run `work` with a database and the checks of the token, apart from the request: each tool
    /// of an MCP server, also in a task of its own. It reads the token again before it starts and
    /// before it commits. `Ok` commits and `Err` rolls back (on SQLite each statement commits on
    /// its own, as in a request).
    ///
    /// It takes a connection of the requests' pool. A request that already holds one, since it used
    /// its `ScopedDb`, ends that with `db.commit()` first: enough of them at once would wait for
    /// each other, so on Postgres it is an error.
    ///
    /// ```ignore
    /// token.run(async |call| {
    ///     let project = call.authz().find::<Project>(call.db(), token.resource()?, Publish).await?;
    ///     sql!("INSERT INTO versions ..").execute(call.db()).await?;
    ///     Ok(project.name)
    /// }).await
    /// ```
    pub async fn run<T, F>(&self, work: F) -> Result<T, AppError>
    where
        F: AsyncFnOnce(TokenCall) -> Result<T, AppError>,
    {
        if self.request.as_ref().is_some_and(RequestSlot::is_open) {
            return Err(AppError::Internal(anyhow::anyhow!(
                "ApiToken::run while the request's ScopedDb has a transaction open: call \
                 db.commit() before it, or use only the run's database"
            )));
        }
        let clock = self.state.clock.clone();
        clock
            .scope(async {
                self.fresh(&self.state.db).await?;
                let db = ScopedDb::for_token(self.access.clone(), &self.state);
                let call = TokenCall {
                    authz: Authz::of_token(&self.state, self.access.clone(), self.marker.clone()),
                    db: db.clone(),
                };
                let done = work(call).await;
                db.finish(done.is_err())
                    .await
                    .map_err(|error| self.ended(error))?;
                done
            })
            .await
    }

    /// A commit that did not happen: the 401 when the token stopped.
    fn ended(&self, error: sea_orm::DbErr) -> AppError {
        if self.access.has_stopped() {
            answers::invalid()
        } else {
            error.into()
        }
    }
}

impl<S> FromRequestParts<S> for ApiToken
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        ApiToken::of(parts, &AppState::from_ref(state)).ok_or_else(answers::missing)
    }
}

impl<S> OptionalFromRequestParts<S> for ApiToken
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(ApiToken::of(parts, &AppState::from_ref(state)))
    }
}

/// What the work of [`ApiToken::run`] gets.
#[derive(Clone, Debug)]
pub struct TokenCall {
    db: ScopedDb,
    authz: Authz,
}

impl TokenCall {
    /// The database, in the token's tenant.
    pub fn db(&self) -> &ScopedDb {
        &self.db
    }

    /// The checks of the token.
    pub fn authz(&self) -> &Authz {
        &self.authz
    }
}
