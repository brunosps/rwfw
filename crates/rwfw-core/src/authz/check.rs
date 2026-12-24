//! [`Authz`]: the checks, the filter of a list and the writes of memberships.
//!
//! The methods are thin: `engine` writes what they do (the answers, the cache, the writes) and
//! `query` the SQL. Every check marks the request as authorized ([`Authz::mark`]), for
//! `verify_authorized`. `access` and `access_many` are stage B's.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};

use sea_orm::ConnectionTrait;
use uuid::Uuid;

use super::query::RootId;
use super::{AuthzId, IdKind, Load, Named, Policy, Principal, Registration};
use crate::app::AppState;
use crate::error::AppError;
use crate::sql::Sql;

/// The resource types of the app, by `KIND`: what `RwfwApp::resource` registered, checked at
/// the boot.
#[derive(Default)]
pub(crate) struct Registry {
    /// By `KIND`. With a `KIND` given twice the first stays, and the boot refuses the app.
    pub(crate) types: HashMap<&'static str, Registration>,
    /// Every registration, in the order the app gave them.
    pub(crate) all: Vec<Registration>,
    /// The tables of the groups' members of every type, with the id's form, for
    /// [`Authz::changed`]: filled by the boot.
    pub(crate) group_tables: Vec<GroupTable>,
}

/// A table of the members of a group (`Memberships::groups`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GroupTable {
    pub(crate) table: &'static str,
    pub(crate) group: &'static str,
    pub(crate) user: &'static str,
    pub(crate) kind: IdKind,
}

impl Registry {
    pub(crate) fn new(all: Vec<Registration>) -> Self {
        let mut types = HashMap::new();
        for registration in &all {
            types
                .entry(registration.kind)
                .or_insert_with(|| registration.clone());
        }
        Registry {
            types,
            all,
            group_tables: Vec::new(),
        }
    }
}

/// The cache of a request: the roles of `(principal, KIND, root id)` and the climb from a
/// child to its root. Every `Authz` of the request shares it; nothing stays between requests.
/// The groups of the principal are read inside the roles' query, so they have no entry.
#[derive(Default)]
pub(crate) struct Cache {
    /// The names of the roles, by `(user, root KIND, root id as text, tenant)`.
    pub(crate) roles: Mutex<HashMap<(Option<Uuid>, &'static str, String, String), Vec<&'static str>>>,
    /// The root of a child, by `(KIND, id as text)`; `None` for a row that is not there.
    pub(crate) roots: Mutex<HashMap<(&'static str, String), Option<RootId>>>,
}

impl Cache {
    pub(crate) fn clear(&self) {
        if let Ok(mut roles) = self.roles.lock() {
            roles.clear();
        }
        if let Ok(mut roots) = self.roots.lock() {
            roots.clear();
        }
    }
}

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
    /// A user who still has to confirm the email: refused as `pending_refusal` does.
    pub(crate) pending: bool,
    /// How many times the roles were read from the database, for the tests of "one query per
    /// root". Shared by the clones, `fresh()` included.
    pub(crate) reads: Arc<Reads>,
}

/// The reads of the database a check made.
#[derive(Default)]
pub(crate) struct Reads {
    pub(crate) roles: AtomicUsize,
    pub(crate) roots: AtomicUsize,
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
            pending: false,
            reads: Arc::default(),
        }
    }

    /// How many times the roles of a root were read from the database by this `Authz` and its
    /// clones: one per root per request, whatever the number of checks.
    #[doc(hidden)]
    pub fn queries(&self) -> usize {
        self.reads.roles.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many times a child's root was looked up: one per child per request.
    #[doc(hidden)]
    pub fn chain_queries(&self) -> usize {
        self.reads.roots.load(std::sync::atomic::Ordering::Relaxed)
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
        self.find_impl(db, id, action).await
    }

    /// Check `action` on a resource already loaded.
    pub async fn require<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
        action: P::Action,
    ) -> Result<(), AppError> {
        self.mark();
        self.check_impl(db, resource, action).await
    }

    /// [`find`](Self::find) without the resource.
    pub async fn require_id<P: Load>(
        &self,
        db: &impl ConnectionTrait,
        id: P::Id,
        action: P::Action,
    ) -> Result<(), AppError> {
        self.find_impl(db, id, action).await.map(|_| ())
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
        self.can_impl(db, resource, action).await
    }

    /// The union of the roles on `resource`.
    pub async fn roles<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<Vec<P::Role>, AppError> {
        self.roles_impl(db, resource).await
    }

    /// [`roles`](Self::roles) of each row, in one query for every 500 roots: with the roles
    /// right for each row, `access_many` runs the `refine` of each.
    pub async fn roles_many<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resources: &[P],
    ) -> Result<HashMap<P::Id, Vec<P::Role>>, AppError> {
        self.roles_many_impl(db, resources).await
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
        self.filter_impl::<P>(alias, action, true)
    }

    /// Which of `ids` pass `action`, in batches of 500. It does not run the `refine`, which
    /// needs the rows: use [`filter`](Self::filter) with the `refine_sql` for that.
    pub async fn can_many<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        ids: &[P::Id],
        action: P::Action,
    ) -> Result<HashSet<P::Id>, AppError> {
        self.can_many_impl(db, ids, action).await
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
        self.grant_impl(db, user, resource, role).await
    }

    /// Take the role back, in the framework's table. Whether it changed.
    pub async fn revoke<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        resource: &P,
        role: P::Role,
    ) -> Result<bool, AppError> {
        self.revoke_impl(db, user, resource, role).await
    }

    /// The app wrote its own table: clear the cache and tell the open channels of whoever it
    /// touches (with the commit, on Postgres).
    pub async fn changed(&self, db: &impl ConnectionTrait, change: Change) -> Result<(), AppError> {
        self.changed_impl(db, change).await
    }

    /// The memberships of a resource that was deleted, in the framework's table. How many.
    pub async fn forget<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<u64, AppError> {
        self.forget_impl(db, resource).await
    }
}

/// The name of each action, in order.
pub(crate) fn action_names<A: Named>() -> impl Iterator<Item = &'static str> {
    A::ALL.iter().map(|action| action.name())
}
