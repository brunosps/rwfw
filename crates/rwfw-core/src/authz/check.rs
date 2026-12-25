//! [`Authz`]: the checks, the filter of a list and the writes of memberships.
//!
//! The methods are thin: `engine` writes what they do (the answers, the cache, the writes) and
//! `query` the SQL. Every check marks the request as authorized ([`Authz::mark`]), for
//! `verify_authorized`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};

use sea_orm::ConnectionTrait;
use uuid::Uuid;

use super::query::RootId;
use super::{AuthzId, IdKind, Load, Named, Policy, Principal, Registration, Who};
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

/// `(user, root KIND, root id as text, tenant)`.
type RolesKey = (Option<Uuid>, &'static str, String, String);

/// The cache of a request: the roles of `(principal, KIND, root id)` and the climb from a
/// child to its root. Every `Authz` of the request shares it; nothing stays between requests.
/// The groups of the principal are read inside the roles' query, so they have no entry.
#[derive(Default)]
pub(crate) struct Cache {
    /// The names of the roles.
    pub(crate) roles: Mutex<HashMap<RolesKey, Vec<&'static str>>>,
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
    /// Of [`fresh`](Self::fresh): the checks do not use the cache, and the writes still clear it.
    pub(crate) fresh: bool,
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
    /// A group, by its id as a bind parameter: the people who are in it when this is called, or
    /// everyone when it finds none. Whoever has just left it is no longer there: name them with
    /// [`Change::User`].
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
            fresh: false,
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
    /// locked the row. A `grant`, `revoke`, `forget` or `changed` made with it still clears the
    /// cache of the request.
    pub fn fresh(&self) -> Authz {
        Authz {
            fresh: true,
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
        self.find_impl::<P>(db, id, action).await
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
        self.find_impl::<P>(db, id, action).await.map(|_| ())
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

    /// The roles and every action, with the `refine`, for the page. It does not mark the request:
    /// the template decides what to show, the barrier is the handler's `find`.
    ///
    /// `why` has a sentence for each action that is not allowed: the `Denied`'s own text when the
    /// `refine` cut it, the catalog's `rwfw.authz.no_permission` when the role does not allow it,
    /// in the request's language or, outside a request, in `app.locale`.
    pub async fn access<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<Access, AppError> {
        let roles = self.roles(db, resource).await?;
        let no_permission = || no_permission(&self.state);
        Ok(access_of(&self.principal, resource, roles, &no_permission))
    }

    /// [`access`](Self::access) of each row, in one query for every 500 roots
    /// ([`roles_many`](Self::roles_many)): the buttons of a table. Each row's `refine` runs with
    /// the roles of that row. It does not mark the request.
    pub async fn access_many<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resources: &[P],
    ) -> Result<HashMap<P::Id, Access>, AppError> {
        let roles = self.roles_many(db, resources).await?;
        let no_permission = || no_permission(&self.state);
        Ok(resources
            .iter()
            .map(|resource| {
                let own = roles.get(&resource.id()).cloned().unwrap_or_default();
                let access = access_of(&self.principal, resource, own, &no_permission);
                (resource.id(), access)
            })
            .collect())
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
        self.can_many_impl::<P>(db, ids, action).await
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

/// What `access.why` says of an action the role does not allow, when no `Denied` says better:
/// in the request's language, or in `app.locale` outside a request (a job, a socket's call).
fn no_permission(state: &AppState) -> String {
    crate::i18n::current()
        .unwrap_or_else(|| state.default_locale())
        .t(crate::i18n::key!("rwfw.authz.no_permission"))
}

/// The `Access` of a resource for the principal with these `roles`: the role of each action (or
/// the admin, where the type lets it pass) and then the `refine`. `no_permission` is the sentence
/// of an action the role does not allow, asked for only when there is one.
fn access_of<P: Policy>(
    principal: &Principal,
    resource: &P,
    roles: Vec<P::Role>,
    no_permission: &dyn Fn() -> String,
) -> Access {
    let allowed = |action: P::Action| {
        roles.iter().any(|role| P::allows(*role, action))
            || (principal.is_admin() && P::admin_passes(action))
    };
    let by_role: HashSet<&'static str> = <P::Action as Named>::ALL
        .iter()
        .filter(|action| allowed(**action))
        .map(|action| action.name())
        .collect();
    let role_allows = |action: P::Action| by_role.contains(action.name());
    access_with::<P>(principal, resource, roles, role_allows, no_permission)
}

/// [`access_of`] with the role's answer given: `role_allows` says whether the roles allow an
/// action, and the `refine` of the resource says whether anything else cuts it.
fn access_with<P: Policy>(
    principal: &Principal,
    resource: &P,
    roles: Vec<P::Role>,
    role_allows: impl Fn(P::Action) -> bool,
    no_permission: &dyn Fn() -> String,
) -> Access {
    let who = Who::new(principal.clone(), roles);
    let mut access = Access {
        roles: who.roles().iter().map(|role| role.name()).collect(),
        ..Access::default()
    };
    for action in <P::Action as Named>::ALL {
        let name = action.name();
        let refusal = if role_allows(*action) {
            match super::engine::refined(resource, &who, *action) {
                Ok(()) => None,
                Err(denied) => Some(denied.text().map(str::to_string)),
            }
        } else {
            Some(None)
        };
        match refusal {
            None => {
                access.can.insert(name, true);
            }
            Some(text) => {
                access.can.insert(name, false);
                access.why.insert(name, text.unwrap_or_else(no_permission));
            }
        }
    }
    access
}

#[cfg(test)]
mod tests {
    use super::super::points::fixture::{Doc, DocAction, DocRole};
    use super::*;

    const ANA: Uuid = Uuid::from_u128(1);
    const NO_PERMISSION: &str = "no permission";

    fn no_permission() -> String {
        NO_PERMISSION.to_string()
    }

    fn access_of<P: Policy>(principal: &Principal, resource: &P, roles: Vec<P::Role>) -> Access {
        super::access_of(principal, resource, roles, &no_permission)
    }

    fn user(admin: bool) -> Principal {
        Principal::User { id: ANA, admin }
    }

    fn doc(archived: bool) -> Doc {
        Doc { id: 1, archived }
    }

    #[test]
    fn the_roles_decide_each_action_and_the_text_says_why_not() {
        let access = access_of(&user(false), &doc(false), vec![DocRole::Reader]);
        assert_eq!(access.roles, ["reader"]);
        assert_eq!(access.can["view"], true);
        assert_eq!(access.can["edit"], false);
        assert!(!access.why.contains_key("view"));
        assert_eq!(access.why["edit"], NO_PERMISSION);

        let access = access_of(
            &user(false),
            &doc(false),
            vec![DocRole::Reader, DocRole::Owner],
        );
        assert_eq!(access.roles, ["reader", "owner"]);
        assert!(access.can.values().all(|can| *can));
        assert!(access.why.is_empty());
    }

    #[test]
    fn the_refine_cuts_what_the_role_allowed_with_its_own_sentence() {
        let access = access_of(&user(false), &doc(true), vec![DocRole::Owner]);
        assert_eq!(access.can["view"], true);
        assert_eq!(access.can["edit"], false);
        assert_eq!(access.why["edit"], "The document is archived.");
    }

    /// A document whose `refine` hides it, and that forgets to cut the other actions.
    struct Hidden;

    impl super::super::Resource for Hidden {
        const KIND: &'static str = "hidden";
        const TABLE: &'static str = "docs";
        type Id = i32;
        fn id(&self) -> i32 {
            1
        }
    }

    impl Policy for Hidden {
        type Root = Self;
        type Role = DocRole;
        type Action = DocAction;
        const VIEW: DocAction = DocAction::View;

        fn allows(_: DocRole, _: DocAction) -> bool {
            true
        }

        fn refine(&self, _: &Who<DocRole>, action: DocAction) -> Result<(), super::super::Denied> {
            match action {
                DocAction::View => Err(super::super::Denied::not_found("hidden")),
                DocAction::Edit => Ok(()),
            }
        }
    }

    #[test]
    fn what_the_refine_hides_takes_no_other_action() {
        let who = Who::new(user(false), vec![DocRole::Owner]);
        let refused = super::super::engine::refined(&Hidden, &who, DocAction::Edit).unwrap_err();
        assert_eq!(AppError::from(refused).parts().0.as_u16(), 404);
        let access = access_of(&user(false), &Hidden, vec![DocRole::Owner]);
        assert!(access.can.values().all(|can| !*can));
    }

    #[test]
    fn nobody_can_do_anything_and_the_admin_only_where_the_type_says() {
        let access = access_of(&Principal::Anonymous, &doc(false), vec![]);
        assert!(access.can.values().all(|can| !*can));
        assert_eq!(access.why.len(), 2);

        let access = access_of(&user(true), &doc(false), vec![]);
        assert_eq!(access.can["view"], true, "admin_passes(View)");
        assert_eq!(
            access.can["edit"], false,
            "an admin without a role does not edit"
        );
        assert!(access.roles.is_empty());
    }

    #[test]
    fn the_access_serializes_for_the_template() {
        let access = access_of(&user(false), &doc(true), vec![DocRole::Owner]);
        assert_eq!(
            serde_json::to_value(&access).unwrap(),
            serde_json::json!({
                "roles": ["owner"],
                "can": { "edit": false, "view": true },
                "why": { "edit": "The document is archived." },
            })
        );
    }

    #[test]
    fn a_row_answers_by_what_the_query_gave() {
        // `access_many`: the role's answer comes from `can_many`, the refine from the row.
        let view_only = |action: DocAction| action == DocAction::View;
        let access =
            access_with::<Doc>(&user(false), &doc(false), vec![], view_only, &no_permission);
        assert_eq!(access.can["view"], true);
        assert_eq!(access.can["edit"], false);
        assert!(access.roles.is_empty());
        let access = access_with::<Doc>(&user(false), &doc(true), vec![], |_| true, &no_permission);
        assert_eq!(access.why["edit"], "The document is archived.");
    }
}
