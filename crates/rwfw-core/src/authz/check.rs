//! [`Authz`]: the checks, the filter of a list and the writes of memberships.
//!
//! **Stage 0 of R33:** the signatures, with `todo!()`. Stage A writes the queries (the union of
//! the person's, the groups' and the inherited roles, the chain of parents, the active
//! memberships, the types), the request's cache, the answers (404 for whoever may not `VIEW`,
//! 403, the `Denied` of `refine`, the anonymous's and the pending's), the admin, and `grant`,
//! `revoke`, `changed` and `forget`. Every check marks the request as authorized
//! ([`Authz::mark`]), for `verify_authorized`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use sea_orm::ConnectionTrait;
use uuid::Uuid;

use super::{AuthzId, Load, Named, Policy, Principal, Registration};
use crate::app::AppState;
use crate::error::AppError;
use crate::sql::Sql;

/// The resource types of the app, by `KIND`: what `RwfwApp::resource` registered, checked at
/// the boot.
#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) types: HashMap<&'static str, Registration>,
}

/// The cache of a request: the roles of `(principal, KIND, root id)`, the chain up and the
/// principal's groups. Every `Authz` of the request shares it; nothing stays between requests.
#[derive(Default)]
pub(crate) struct Cache {}

/// The checks of whoever asks. In a handler it is an extractor; elsewhere `auth.authz()` in an
/// `#[input]`'s rule, `listen.authz()` in a channel's, `call.authz()` in a socket's route and
/// `ctx.authz()` in a job. Every method takes the connection: the request's `ScopedDb`, a
/// transaction already open, or the resolver's.
///
/// ```ignore
/// async fn publish(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<Html<String>, AppError> {
///     let project = authz.find::<Project>(&db, id, ProjectAction::Publish).await?;
///     // ...
/// }
/// ```
#[derive(Clone)]
pub struct Authz {
    pub(crate) principal: Principal,
    /// The request's tenant, for the filter of the framework's table.
    pub(crate) tenant: Option<String>,
    pub(crate) state: AppState,
    pub(crate) cache: Option<Arc<Cache>>,
    /// The marker of `verify_authorized`, when the route is inside it.
    pub(crate) marker: Option<Arc<AtomicBool>>,
}

impl std::fmt::Debug for Authz {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authz")
            .field("principal", &self.principal)
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

/// What changed in the memberships of the app's own table, for [`Authz::changed`]: the open
/// channels of the users it touches check again, and the request's cache is cleared.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Change {
    User(Uuid),
    /// A group, by its id as a bind parameter.
    Group(sea_orm::Value),
}

impl Change {
    pub fn group(id: impl AuthzId) -> Change {
        Change::Group(id.value())
    }
}

/// What a page shows of a resource: the roles, and for each action whether it may and, when
/// not, why. Serialized for the template: `access.can.publish`, `access.why.publish`.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Access {
    pub roles: Vec<&'static str>,
    pub can: BTreeMap<&'static str, bool>,
    pub why: BTreeMap<&'static str, String>,
}

impl Authz {
    /// The checks of `principal`, with a cache of their own. For code without a request: a job's
    /// `ctx.authz()` and a socket's `call.authz()` build theirs with it.
    pub(crate) fn new(state: &AppState, principal: Principal, tenant: Option<String>) -> Self {
        Authz {
            principal,
            tenant,
            state: state.clone(),
            cache: Some(Arc::new(Cache::default())),
            marker: None,
        }
    }

    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// The same checks without the cache: to read again inside the transaction that already
    /// locked the row.
    pub fn fresh(&self) -> Authz {
        Authz {
            cache: None,
            ..self.clone()
        }
    }

    /// Mark the request as authorized, for `verify_authorized`.
    pub(crate) fn mark(&self) {
        if let Some(marker) = &self.marker {
            marker.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Say why the route needs no check, for `verify_authorized`: a public page.
    pub fn skip(&self, reason: &'static str) {
        let _ = reason;
        self.mark();
    }

    /// Load `id` and check `action` on it: the way to check by id. Absent and forbidden to
    /// `VIEW` give the same 404.
    pub async fn find<P: Load>(
        &self,
        db: &impl ConnectionTrait,
        id: P::Id,
        action: P::Action,
    ) -> Result<P, AppError> {
        let _ = (db, id, action);
        todo!("R33 stage A")
    }

    /// Check `action` on a resource already loaded.
    pub async fn require<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
        action: P::Action,
    ) -> Result<(), AppError> {
        let _ = (db, resource, action);
        todo!("R33 stage A")
    }

    /// [`find`](Self::find) without the resource.
    pub async fn require_id<P: Load>(
        &self,
        db: &impl ConnectionTrait,
        id: P::Id,
        action: P::Action,
    ) -> Result<(), AppError> {
        let _ = (db, id, action);
        todo!("R33 stage A")
    }

    /// Whether `action` passes, with the `refine`. A failed query is `false`, with the error in
    /// the log: the check fails closed.
    #[must_use]
    pub async fn can<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
        action: P::Action,
    ) -> bool {
        let _ = (db, resource, action);
        todo!("R33 stage A")
    }

    /// The union of the roles on `resource`.
    pub async fn roles<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<Vec<P::Role>, AppError> {
        let _ = (db, resource);
        todo!("R33 stage A")
    }

    /// The roles and every action, with the `refine`, for the page. It does not mark the request.
    pub async fn access<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<Access, AppError> {
        let _ = (db, resource);
        todo!("R33 stage B")
    }

    /// [`access`](Self::access) of each row, in one query: the buttons of a table.
    pub async fn access_many<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resources: &[P],
    ) -> Result<HashMap<P::Id, Access>, AppError> {
        let _ = (db, resources);
        todo!("R33 stage B")
    }

    /// The condition of a list, in parentheses: `alias.id IN (SELECT ..)`, with the groups, the
    /// inheritance, the active memberships, the chain of parents and the `refine_sql`. `1=0` for
    /// the anonymous, `1=1` for the admin where [`Policy::admin_passes`].
    pub fn filter<P: Policy>(&self, alias: &'static str, action: P::Action) -> Sql {
        let _ = (alias, action);
        todo!("R33 stage A")
    }

    /// Which of `ids` pass `action`, in batches of 500. It does not run the `refine`, which
    /// needs the rows: use [`filter`](Self::filter) with the `refine_sql` for that.
    pub async fn can_many<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        ids: &[P::Id],
        action: P::Action,
    ) -> Result<HashSet<P::Id>, AppError> {
        let _ = (db, ids, action);
        todo!("R33 stage A")
    }

    /// Give `user` the role `role` on `resource`, in the framework's table, with the resource's
    /// tenant. Whether it changed.
    pub async fn grant<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        resource: &P,
        role: P::Role,
    ) -> Result<bool, AppError> {
        let _ = (db, user, resource, role);
        todo!("R33 stage A")
    }

    /// Take the role back, in the framework's table. Whether it changed.
    pub async fn revoke<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        resource: &P,
        role: P::Role,
    ) -> Result<bool, AppError> {
        let _ = (db, user, resource, role);
        todo!("R33 stage A")
    }

    /// The app wrote its own table: clear the cache and tell the open channels of whoever it
    /// touches (with the commit, on Postgres).
    pub async fn changed(&self, db: &impl ConnectionTrait, change: Change) -> Result<(), AppError> {
        let _ = (db, change);
        todo!("R33 stage A")
    }

    /// The memberships of a resource that was deleted, in the framework's table. How many.
    pub async fn forget<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<u64, AppError> {
        let _ = (db, resource);
        todo!("R33 stage A")
    }
}

/// The name of each action, in order.
pub(crate) fn action_names<A: Named>() -> impl Iterator<Item = &'static str> {
    A::ALL.iter().map(|action| action.name())
}
