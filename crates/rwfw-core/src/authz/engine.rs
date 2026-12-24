//! What the methods of [`Authz`] do: the answers, the cache and the writes of the framework's
//! table. The SQL is `query`'s.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use sea_orm::{ConnectionTrait, Value};
use uuid::Uuid;

use super::check::{Authz, Cache, Change};
use super::memberships::Source;
use super::query::{Builder, RootId, warn_unknown_role};
use super::{AuthzId, IdKind, Load, Named, Policy, Principal, Registration, Resource, Who};
use crate::error::AppError;
use crate::sql::{Sql, sql};

/// A group with more members than this publishes `recheck_all`, not one notice for each.
pub(crate) const RECHECK_ALL_ABOVE: usize = 500;

/// How many ids [`Authz::can_many`] sends in one query.
pub(crate) const BATCH: usize = 500;

/// `(tenant, root id as text)`.
type RootKey = (String, String);

/// The name of the role a row gives: a role of the type for a direct row, the mapped one for a
/// row of the type above. A name the code does not know gives nothing, with a warning.
fn map_role<P: Policy>(
    root: &Registration,
    inherit: Option<&super::memberships::Inherit>,
    source: &str,
    role: &str,
) -> Option<&'static str> {
    match (source, inherit) {
        ("u", Some(inherit)) => {
            if !inherit.up_roles.iter().any(|name| *name == role) {
                warn_unknown_role(inherit.kind, role);
                None
            } else {
                inherit
                    .pairs
                    .iter()
                    .find(|(above, _)| *above == role)
                    .map(|(_, here)| *here)
            }
        }
        ("u", None) => None,
        _ => match P::Role::from_name(role) {
            Some(known) => Some(known.name()),
            None => {
                warn_unknown_role(root.kind, role);
                None
            }
        },
    }
}

/// The `refine` of `action`, after the one of `VIEW`.
pub(crate) fn refined<P: Policy>(
    resource: &P,
    who: &Who<P::Role>,
    action: P::Action,
) -> Result<(), super::Denied> {
    if action != P::VIEW {
        resource.refine(who, P::VIEW)?;
    }
    resource.refine(who, action)
}

/// The answer for a resource that is not there, or that the user may not see.
pub(crate) fn not_found() -> AppError {
    AppError::NotFound("Not found".into())
}

fn forbidden() -> AppError {
    AppError::Forbidden("Forbidden".into())
}

fn internal(message: String) -> AppError {
    AppError::Internal(anyhow::anyhow!("authz: {message}"))
}

impl Authz {
    /// The user who asks, or the refusal: `Unauthenticated` for nobody, `pending` for a user who
    /// has to confirm the email.
    fn user(&self) -> Result<(Uuid, bool), AppError> {
        match &self.principal {
            Principal::User { id, admin } => Ok((*id, *admin)),
            _ => Err(AppError::Unauthenticated {
                pending: self.pending,
            }),
        }
    }

    fn unregistered<P: Policy>(&self) -> AppError {
        let message = format!(
            "authz: `{}` (KIND `{}`) is not registered: declare it with RwfwApp::resource",
            std::any::type_name::<P>(),
            P::KIND
        );
        if self.state.config.is_test_harness() {
            panic!("{message}");
        }
        AppError::Internal(anyhow::anyhow!(message))
    }

    fn registration<P: Policy>(&self) -> Result<&Registration, AppError> {
        self.state
            .authz
            .types
            .get(P::KIND)
            .ok_or_else(|| self.unregistered::<P>())
    }

    fn builder(&self, backend: sea_orm::DatabaseBackend) -> Builder<'_> {
        Builder::new(&self.state.authz, backend)
    }

    /// The cache the checks read and fill: none after [`fresh`](Authz::fresh).
    fn cached(&self) -> Option<&Arc<Cache>> {
        self.cache.as_ref().filter(|_| !self.fresh)
    }

    /// Clear the cache of the request, after a write by any of its `Authz`, `fresh` included.
    fn clear_cache(&self) {
        if let Some(cache) = self.cache.as_ref() {
            cache.clear();
        }
    }

    /// The id of the root `id` climbs to, with the climb cached: `None` when the row, or one
    /// between it and the root, is missing. The root's own row is not read.
    async fn root_id<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        registration: &Registration,
        id: &P::Id,
    ) -> Result<Option<RootId>, AppError> {
        if registration.parent.is_none() {
            return Ok(Some(RootId::of(id)));
        }
        let key = (P::KIND, id.canonical());
        if let Some(cache) = self.cached() {
            let hit = cache
                .roots
                .lock()
                .ok()
                .and_then(|roots| roots.get(&key).cloned());
            if let Some(hit) = hit {
                return Ok(hit);
            }
        }
        let query = self
            .builder(db.get_database_backend())
            .root_id(registration, id.value())
            .map_err(internal)?;
        self.reads.roots.fetch_add(1, Ordering::Relaxed);
        let root = match query.optional(db).await? {
            Some(row) => <<P::Root as Resource>::Id as AuthzId>::read_opt(&row, "rwfw_root")?
                .map(|id| RootId::of(&id)),
            None => None,
        };
        if let Some(cache) = self.cached()
            && let Ok(mut roots) = cache.roots.lock()
        {
            roots.insert(key, root.clone());
        }
        Ok(root)
    }

    /// [`root_id`](Self::root_id) of many resources, by the canonical form of each id, in one
    /// query for every 500 that the cache does not have.
    async fn root_ids<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        registration: &Registration,
        resources: &[P],
    ) -> Result<HashMap<String, Option<RootId>>, AppError> {
        let mut out: HashMap<String, Option<RootId>> = HashMap::new();
        let mut missing: Vec<P::Id> = Vec::new();
        for resource in resources {
            let id = resource.id();
            let canonical = id.canonical();
            if out.contains_key(&canonical) {
                continue;
            }
            if registration.parent.is_none() {
                out.insert(canonical, Some(RootId::of(&id)));
                continue;
            }
            let cached = self.cached().and_then(|cache| {
                let roots = cache.roots.lock().ok()?;
                roots.get(&(P::KIND, canonical.clone())).cloned()
            });
            match cached {
                Some(root) => {
                    out.insert(canonical, root);
                }
                None => {
                    // A row the query does not give back is missing: no root, and no role.
                    out.insert(canonical, None);
                    missing.push(id);
                }
            }
        }
        for batch in missing.chunks(BATCH) {
            let query = self
                .builder(db.get_database_backend())
                .climbs(registration, batch.iter().map(AuthzId::value).collect())
                .map_err(internal)?;
            self.reads.roots.fetch_add(1, Ordering::Relaxed);
            for row in query.all(db).await? {
                let id = <P::Id as AuthzId>::read(&row, "rwfw_id")?;
                let root = <<P::Root as Resource>::Id as AuthzId>::read_opt(&row, "rwfw_root")?
                    .map(|id| RootId::of(&id));
                out.insert(id.canonical(), root);
            }
            if let Some(cache) = self.cached()
                && let Ok(mut roots) = cache.roots.lock()
            {
                for id in batch {
                    let canonical = id.canonical();
                    let root = out.get(&canonical).cloned().flatten();
                    roots.insert((P::KIND, canonical), root);
                }
            }
        }
        Ok(out)
    }

    /// The roles of the principal on the resource `id` of `P`, whose memberships `tenant` names
    /// when they are the framework's: the union of their own, their groups' and the inherited
    /// ones, one read per root per request.
    async fn read_roles<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        id: &P::Id,
        tenant: &str,
    ) -> Result<Vec<P::Role>, AppError> {
        let Principal::User { id: user, .. } = &self.principal else {
            return Ok(Vec::new());
        };
        let user = *user;
        let registration = self.registration::<P>()?;
        let Some(root_id) = self.root_id::<P>(db, registration, id).await? else {
            return Ok(Vec::new());
        };
        let root = self
            .builder(db.get_database_backend())
            .root_of(registration)
            .map_err(internal)?;
        let key = (
            Some(user),
            root.kind,
            root_id.canonical.clone(),
            tenant.to_string(),
        );
        let cached = self.cached().and_then(|cache| {
            cache
                .roles
                .lock()
                .ok()
                .and_then(|roles| roles.get(&key).cloned())
        });
        let names = match cached {
            Some(names) => names,
            None => {
                let query = self
                    .builder(db.get_database_backend())
                    .roles(root, &root_id, user, tenant)
                    .map_err(internal)?;
                self.reads.roles.fetch_add(1, Ordering::Relaxed);
                let rows = query.all(db).await?;
                let inherit = match &root.memberships.source {
                    Source::Table(table) => table.inherit.as_ref(),
                    _ => None,
                };
                let mut names: Vec<&'static str> = Vec::new();
                for row in rows {
                    let source: String = row.try_get("", "rwfw_src")?;
                    let Some(role) = row.try_get::<Option<String>>("", "rwfw_role")? else {
                        continue; // a row without a role gives none
                    };
                    let name = map_role::<P>(root, inherit, &source, &role);
                    if let Some(name) = name
                        && !names.contains(&name)
                    {
                        names.push(name);
                    }
                }
                if let Some(cache) = self.cached()
                    && let Ok(mut roles) = cache.roles.lock()
                {
                    roles.insert(key, names.clone());
                }
                names
            }
        };
        // In the order the enum declares them, so the answer does not depend on the database.
        Ok(<P::Role as Named>::ALL
            .iter()
            .copied()
            .filter(|role| names.contains(&role.name()))
            .collect())
    }

    /// The roles on each of `resources`: what `access_many` runs each row's `refine` with. One
    /// query for every 500 roots, and for a child type one more for every 500 rows, to climb to
    /// them. The cache of the request serves what it has.
    pub(crate) async fn roles_many_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resources: &[P],
    ) -> Result<HashMap<P::Id, Vec<P::Role>>, AppError> {
        let mut out: HashMap<P::Id, Vec<P::Role>> = HashMap::new();
        let Principal::User { id: user, .. } = &self.principal else {
            for resource in resources {
                out.insert(resource.id(), Vec::new());
            }
            return Ok(out);
        };
        let user = *user;
        let registration = self.registration::<P>()?;
        let root = self
            .builder(db.get_database_backend())
            .root_of(registration)
            .map_err(internal)?;
        let inherit = match &root.memberships.source {
            Source::Table(table) => table.inherit.as_ref(),
            _ => None,
        };
        let climbed = self.root_ids::<P>(db, registration, resources).await?;
        // Each resource's root, and the names known for it; the rest is read by tenant.
        let mut of_root: HashMap<RootKey, Vec<&'static str>> = HashMap::new();
        let mut missing: HashMap<String, Vec<RootId>> = HashMap::new();
        let mut keys: Vec<(P::Id, Option<RootKey>)> = Vec::new();
        for resource in resources {
            let tenant = resource.tenant().unwrap_or_default();
            let id = resource.id();
            let Some(root_id) = climbed.get(&id.canonical()).cloned().flatten() else {
                keys.push((id, None));
                continue;
            };
            let key = (tenant.clone(), root_id.canonical.clone());
            if !of_root.contains_key(&key) {
                let cached = self.cached().and_then(|cache| {
                    cache.roles.lock().ok().and_then(|roles| {
                        roles
                            .get(&(Some(user), root.kind, key.1.clone(), tenant.clone()))
                            .cloned()
                    })
                });
                match cached {
                    Some(names) => {
                        of_root.insert(key.clone(), names);
                    }
                    None => {
                        of_root.insert(key.clone(), Vec::new());
                        missing.entry(tenant).or_default().push(root_id);
                    }
                }
            }
            keys.push((id, Some(key)));
        }
        for (tenant, roots) in missing {
            for batch in roots.chunks(BATCH) {
                let query = self
                    .builder(db.get_database_backend())
                    .roles_many(root, batch, user, &tenant)
                    .map_err(internal)?;
                self.reads.roles.fetch_add(1, Ordering::Relaxed);
                let mut found: HashMap<String, Vec<&'static str>> = HashMap::new();
                for row in query.all(db).await? {
                    let canonical = match root.memberships.source {
                        Source::Framework => row.try_get::<String>("", "rwfw_rid")?,
                        _ => <<P::Root as Resource>::Id as AuthzId>::read(&row, "rwfw_rid")?
                            .canonical(),
                    };
                    let source: String = row.try_get("", "rwfw_src")?;
                    let Some(role) = row.try_get::<Option<String>>("", "rwfw_role")? else {
                        continue; // a row without a role gives none
                    };
                    if let Some(name) = map_role::<P>(root, inherit, &source, &role) {
                        let names = found.entry(canonical).or_default();
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                for root_id in batch {
                    let names = found.remove(&root_id.canonical).unwrap_or_default();
                    if let Some(cache) = self.cached()
                        && let Ok(mut roles) = cache.roles.lock()
                    {
                        roles.insert(
                            (
                                Some(user),
                                root.kind,
                                root_id.canonical.clone(),
                                tenant.clone(),
                            ),
                            names.clone(),
                        );
                    }
                    of_root.insert((tenant.clone(), root_id.canonical.clone()), names);
                }
            }
        }
        for (id, key) in keys {
            let names = key
                .and_then(|key| of_root.get(&key))
                .cloned()
                .unwrap_or_default();
            let roles = <P::Role as Named>::ALL
                .iter()
                .copied()
                .filter(|role| names.contains(&role.name()))
                .collect();
            out.insert(id, roles);
        }
        Ok(out)
    }

    /// The decision on a resource already loaded: 404 for whoever may not `VIEW`, 403 for whoever
    /// sees and may not act, the `Denied` of `refine` for whoever the role allowed. The `refine`
    /// runs in every form by id, for `VIEW` first: a resource it hides takes no other action, and
    /// the answer does not say it is there.
    pub(crate) async fn check_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
        action: P::Action,
    ) -> Result<(), AppError> {
        let (_, admin) = self.user()?;
        let tenant = resource.tenant().unwrap_or_default();
        let roles = self.read_roles::<P>(db, &resource.id(), &tenant).await?;
        let passes = |action: P::Action| {
            (admin && P::admin_passes(action)) || roles.iter().any(|role| P::allows(*role, action))
        };
        if !passes(P::VIEW) {
            return Err(not_found());
        }
        if !passes(action) {
            return Err(forbidden());
        }
        let who = Who::new(self.principal.clone(), roles);
        refined(resource, &who, action).map_err(AppError::from)
    }

    pub(crate) async fn find_impl<P: Load>(
        &self,
        db: &impl ConnectionTrait,
        id: P::Id,
        action: P::Action,
    ) -> Result<P, AppError> {
        self.mark();
        // The refusal of nobody comes before the row is read, so it says nothing of it.
        self.user()?;
        let resource = P::load(db, id).await?.ok_or_else(not_found)?;
        self.check_impl(db, &resource, action).await?;
        Ok(resource)
    }

    pub(crate) async fn can_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
        action: P::Action,
    ) -> bool {
        self.mark();
        match self.check_impl(db, resource, action).await {
            Ok(()) => true,
            Err(error) => {
                if error.parts().0.is_server_error() {
                    tracing::error!(
                        target: "rwfw::authz",
                        kind = P::KIND,
                        "the check failed, so it says no: {error:?}"
                    );
                }
                false
            }
        }
    }

    pub(crate) async fn roles_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<Vec<P::Role>, AppError> {
        let tenant = resource.tenant().unwrap_or_default();
        self.read_roles::<P>(db, &resource.id(), &tenant).await
    }

    /// The condition of a list. `refine` adds the type's `refine_sql`.
    fn condition<P: Policy>(
        &self,
        alias: &'static str,
        action: P::Action,
        refine: bool,
    ) -> Result<Sql, AppError> {
        assert!(
            Sql::is_ident(alias) && !alias.contains('.'),
            "Authz::filter({alias:?}): the alias is [A-Za-z_][A-Za-z0-9_]*"
        );
        let Principal::User { id: user, admin } = &self.principal else {
            return Ok(sql!("(1=0)"));
        };
        let registration = self.registration::<P>()?;
        let who = Who::new(self.principal.clone(), Vec::new());
        // `VIEW`'s cut too, as the check does.
        let mut cuts = Vec::new();
        if refine {
            if action != P::VIEW {
                cuts.extend(P::refine_sql(&who, P::VIEW, alias).map(|cut| sql!("({cut})")));
            }
            cuts.extend(P::refine_sql(&who, action, alias).map(|cut| sql!("({cut})")));
        }
        let refinement = (!cuts.is_empty()).then(|| Sql::join(cuts, " AND "));
        let condition = if *admin && P::admin_passes(action) {
            Some(sql!("1=1"))
        } else {
            let names: Vec<&'static str> = <P::Role as Named>::ALL
                .iter()
                .filter(|role| P::allows(**role, action))
                .map(|role| role.name())
                .collect();
            let tenant = self.tenant.clone().unwrap_or_default();
            self.builder(self.state.db.get_database_backend())
                .visible(registration, alias, *user, &tenant, &names)
                .map_err(internal)?
        };
        Ok(match (condition, refinement) {
            (Some(condition), Some(refinement)) => sql!("({condition} AND {refinement})"),
            (Some(condition), None) => sql!("({condition})"),
            (None, _) => sql!("(1=0)"),
        })
    }

    pub(crate) fn filter_impl<P: Policy>(
        &self,
        alias: &'static str,
        action: P::Action,
        refine: bool,
    ) -> Sql {
        self.mark();
        match self.condition::<P>(alias, action, refine) {
            Ok(condition) => condition,
            Err(error) => {
                tracing::error!(
                    target: "rwfw::authz",
                    kind = P::KIND,
                    "the filter could not be built, so it matches nothing: {error}"
                );
                sql!("(1=0)")
            }
        }
    }

    pub(crate) async fn can_many_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        ids: &[P::Id],
        action: P::Action,
    ) -> Result<HashSet<P::Id>, AppError> {
        self.mark();
        let mut allowed = HashSet::new();
        if ids.is_empty() {
            return Ok(allowed);
        }
        if let Principal::Anonymous = self.principal {
            return Ok(allowed);
        }
        let condition = self.condition::<P>("rwfw_row", action, false)?;
        for batch in ids.chunks(BATCH) {
            let values: Vec<Value> = batch.iter().map(AuthzId::value).collect();
            let query = super::query::candidates(P::TABLE, P::ID_COLUMN, &values, &condition);
            for row in query.all(db).await? {
                allowed.insert(<P::Id as AuthzId>::read(&row, "rwfw_id")?);
            }
        }
        Ok(allowed)
    }

    /// The tenant and the text of the id a write on the framework's table names. A type with
    /// its own table or a root's keeps no row there.
    fn framework_target<P: Policy>(&self, resource: &P) -> Result<(String, String), AppError> {
        let registration = self.registration::<P>()?;
        if !matches!(registration.memberships.source, Source::Framework) {
            return Err(internal(format!(
                "`{}` does not keep its memberships in rwfw_memberships: grant, revoke and \
                 forget write only there; for the app's own table write it and call \
                 `authz.changed(..)`",
                P::KIND
            )));
        }
        Ok((
            resource.tenant().unwrap_or_default(),
            resource.id().canonical(),
        ))
    }

    /// Tell the open channels of `users` to check again: one notice each, or one for everyone
    /// past [`RECHECK_ALL_ABOVE`].
    async fn notify(&self, db: &impl ConnectionTrait, users: &[Uuid]) -> Result<(), AppError> {
        if users.len() > RECHECK_ALL_ABOVE {
            crate::streams::recheck_all(&self.state.bus, db).await?;
            return Ok(());
        }
        for user in users {
            crate::streams::recheck_user(&self.state.bus, db, *user).await?;
        }
        Ok(())
    }

    pub(crate) async fn grant_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        resource: &P,
        role: P::Role,
    ) -> Result<bool, AppError> {
        let (tenant, canonical) = self.framework_target(resource)?;
        let changed = Builder::grant(&tenant, P::KIND, &canonical, user, role.name())
            .execute(db)
            .await?
            > 0;
        self.clear_cache();
        if changed {
            self.notify(db, &[user]).await?;
        }
        Ok(changed)
    }

    pub(crate) async fn revoke_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        user: Uuid,
        resource: &P,
        role: P::Role,
    ) -> Result<bool, AppError> {
        let (tenant, canonical) = self.framework_target(resource)?;
        let changed = Builder::revoke(&tenant, P::KIND, &canonical, user, role.name())
            .execute(db)
            .await?
            > 0;
        self.clear_cache();
        if changed {
            self.notify(db, &[user]).await?;
        }
        Ok(changed)
    }

    pub(crate) async fn forget_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<u64, AppError> {
        let (tenant, canonical) = self.framework_target(resource)?;
        let mut users = Vec::new();
        for row in Builder::members(&tenant, P::KIND, &canonical)
            .all(db)
            .await?
        {
            users.push(row.try_get::<Uuid>("", "user_id")?);
        }
        let removed = Builder::forget(&tenant, P::KIND, &canonical)
            .execute(db)
            .await?;
        self.clear_cache();
        if removed > 0 {
            self.notify(db, &users).await?;
        }
        Ok(removed)
    }

    pub(crate) async fn changed_impl(
        &self,
        db: &impl ConnectionTrait,
        change: Change,
    ) -> Result<(), AppError> {
        self.clear_cache();
        match change {
            Change::User(user) => self.notify(db, &[user]).await,
            Change::Group(group) => {
                let kind = match &group {
                    Value::Uuid(_) => Some(IdKind::Uuid),
                    Value::TinyInt(_)
                    | Value::SmallInt(_)
                    | Value::Int(_)
                    | Value::BigInt(_)
                    | Value::TinyUnsigned(_)
                    | Value::SmallUnsigned(_)
                    | Value::Unsigned(_)
                    | Value::BigUnsigned(_) => Some(IdKind::Int),
                    Value::String(_) => Some(IdKind::Text),
                    _ => None,
                };
                // Postgres does not compare values of two types. SQLite does, and there the boot
                // cannot tell what a text or untyped column holds.
                let any = db.get_database_backend() == sea_orm::DatabaseBackend::Sqlite;
                let tables: Vec<_> = self
                    .state
                    .authz
                    .group_tables
                    .iter()
                    .filter(|table| any || Some(table.kind) == kind)
                    .collect();
                // Without a table that can hold the group we cannot say whose it is.
                if tables.is_empty() {
                    crate::streams::recheck_all(&self.state.bus, db).await?;
                    return Ok(());
                }
                let mut members = HashSet::new();
                for table in &tables {
                    let query = super::query::members_of(
                        table.table,
                        table.group,
                        table.user,
                        group.clone(),
                    );
                    for row in query.all(db).await? {
                        if let Some(user) = row.try_get::<Option<Uuid>>("", "rwfw_user")? {
                            members.insert(user);
                        }
                    }
                }
                // No one, and a column that may keep the id in another form (a UUID as text):
                // not a proof that the group is empty.
                if members.is_empty() && tables.iter().any(|table| Some(table.kind) != kind) {
                    crate::streams::recheck_all(&self.state.bus, db).await?;
                    return Ok(());
                }
                let members: Vec<Uuid> = members.into_iter().collect();
                self.notify(db, &members).await
            }
        }
    }
}
