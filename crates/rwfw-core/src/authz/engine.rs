//! What the methods of [`Authz`] do: the answers, the cache and the writes of the framework's
//! table. The SQL is `query`'s.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use sea_orm::{ConnectionTrait, Value};
use uuid::Uuid;

use super::check::{Authz, Cache, Change};
use super::guests::{GuestAccess, store};
use super::memberships::Source;
use super::query::{Builder, RootId, warn_unknown_role};
use super::{
    Actor, AuthzId, Denied, Grant, IdKind, Load, Named, Policy, Principal, Registration, Resource,
    Who,
};
use crate::api_tokens::{TokenAccess, answers};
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

/// One who may answer for the request on a resource: the signed-in account, or the guest's grant on
/// it. A check has one actor, so the roles of the two never add up.
#[derive(Clone, Debug)]
pub(crate) struct Voice<R> {
    pub(crate) who: Who<R>,
    pub(crate) actor: Actor,
}

impl<R: Named> Voice<R> {
    /// The account of `principal` with its roles; `None` when no account is signed in.
    pub(crate) fn account(principal: &Principal, roles: Vec<R>) -> Option<Self> {
        let id = principal.user_id()?;
        Some(Voice {
            who: Who::new(principal.clone(), roles),
            actor: Actor::User(id),
        })
    }

    pub(crate) fn grant(grant: &Grant, role: R) -> Self {
        Voice {
            who: grant.who(vec![role]),
            actor: grant.actor(),
        }
    }

    /// An API token with its one role.
    fn token(token: &TokenAccess, role: R) -> Self {
        Voice {
            who: Who::new(Principal::Token(token.actor()), vec![role]),
            actor: Actor::Token(token.actor()),
        }
    }

    fn is_guest(&self) -> bool {
        matches!(self.actor, Actor::Guest(_))
    }

    /// Whether a role allows `action`, or the global admin passes it. For an API token, whether
    /// the type frees it too.
    fn passes<P: Policy<Role = R>>(&self, action: P::Action) -> bool {
        if matches!(self.actor, Actor::Token(_)) && !P::token_passes(action) {
            return false;
        }
        (self.who.is_admin() && P::admin_passes(action))
            || self.who.roles().iter().any(|role| P::allows(*role, action))
    }
}

/// The roles a page shows: the account's, or the grant's where the account has none.
pub(crate) fn roles_of<R: Named>(voices: &[Voice<R>]) -> &[R] {
    voices
        .iter()
        .map(|voice| voice.who.roles())
        .find(|roles| !roles.is_empty())
        .unwrap_or_default()
}

/// Why a check says no.
#[derive(Clone, Debug)]
pub(crate) enum Refusal {
    /// Nobody of the request sees the resource.
    Unseen,
    /// Someone sees it, and no role allows the action.
    NoRole,
    /// The `refine` of who answered.
    Denied(Denied),
}

impl From<Refusal> for AppError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Unseen => not_found(),
            Refusal::NoRole => forbidden(),
            Refusal::Denied(denied) => denied.into(),
        }
    }
}

/// Who of `voices` answers for `action` on `resource`: the first whose role allows it, and the
/// `refine` of that one is final. The rule of every check, of `access` and of the filter.
pub(crate) fn decide<'v, P: Policy>(
    resource: &P,
    voices: &'v [Voice<P::Role>],
    action: P::Action,
) -> Result<&'v Voice<P::Role>, Refusal> {
    let mut seen = false;
    for voice in voices {
        if !voice.passes::<P>(P::VIEW) {
            continue;
        }
        if !voice.passes::<P>(action) {
            seen = true;
            continue;
        }
        return refined(resource, &voice.who, action)
            .map(|()| voice)
            .map_err(Refusal::Denied);
    }
    Err(if seen {
        Refusal::NoRole
    } else {
        Refusal::Unseen
    })
}

/// The `refine` of `action`, after the one of `VIEW`.
pub(crate) fn refined<P: Policy>(
    resource: &P,
    who: &Who<P::Role>,
    action: P::Action,
) -> Result<(), Denied> {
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

/// The role of `token` for a check on `P`, when its resource is of the root's type: `None` for a
/// name the code does not know too.
fn token_role<P: Policy>(token: &TokenAccess) -> Option<P::Role> {
    let target = &token.key.target;
    if target.kind != <P::Root as Resource>::KIND {
        return None;
    }
    let role = P::Role::from_name(&token.key.role);
    if role.is_none() {
        warn_unknown_role(&target.kind, &token.key.role);
    }
    role
}

/// Whether `token` is on the root of `resource`, in the tenant the resource says. A child may say
/// none ([`Resource::tenant`]): its root is the token's, which is what the list of
/// [`condition`](Authz::condition) asks too.
fn token_is_on<P: Policy>(token: &TokenAccess, root: &RootId, resource: &P) -> bool {
    let target = &token.key.target;
    target.id == root.canonical
        && match resource.tenant() {
            Some(tenant) => target.tenant == tenant,
            None => target.tenant.is_empty() || P::PARENT.is_some(),
        }
}

impl Authz {
    /// The refusal when neither an account nor a guest nor an API token asks: `Unauthenticated`,
    /// `pending` for a user who has to confirm the email.
    fn someone(&self) -> Result<(), AppError> {
        if self.is_someone() {
            return Ok(());
        }
        Err(self.nobody())
    }

    fn is_someone(&self) -> bool {
        self.principal.user_id().is_some() || self.guest.is_some() || self.token.is_some()
    }

    pub(crate) fn nobody(&self) -> AppError {
        AppError::Unauthenticated {
            pending: self.pending,
        }
    }

    /// An API token neither gives nor takes access.
    fn not_a_token(&self) -> Result<(), AppError> {
        match &self.token {
            Some(_) => Err(answers::insufficient_scope()),
            None => Ok(()),
        }
    }

    /// The API token of the request, read again on `db` after [`fresh`](Authz::fresh). The role of
    /// its owner is asked by the door, and again by the commit.
    async fn token_now(
        &self,
        db: &impl ConnectionTrait,
    ) -> Result<Option<&Arc<TokenAccess>>, AppError> {
        if let Some(token) = self.token.as_ref().filter(|_| self.fresh) {
            token.serves(&self.state, db).await?;
        }
        Ok(self.token.as_ref())
    }

    /// The roles of the signed-in account on `resource`, without a guest's.
    pub(crate) async fn account_roles<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<Vec<P::Role>, AppError> {
        let tenant = resource.tenant().unwrap_or_default();
        self.read_roles::<P>(db, &resource.id(), &tenant).await
    }

    /// What the guest's cookie opens: read once per request, and again on `db` after
    /// [`fresh`](Authz::fresh).
    async fn guest_now(
        &self,
        db: &impl ConnectionTrait,
    ) -> Result<Option<Arc<GuestAccess>>, AppError> {
        match &self.guest {
            Some(guest) if self.fresh => {
                let opened = store::opened(db, &guest.cookie).await?;
                Ok(GuestAccess::new(guest.cookie.clone(), opened.live).map(Arc::new))
            }
            guest => Ok(guest.clone()),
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
    pub(crate) async fn read_roles<P: Policy>(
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

    /// The account's roles on each of `resources`: what `access_many` runs each row's `refine`
    /// with. One query for every 500 roots, and for a child type one more for every 500 rows, to
    /// climb to them. The cache of the request serves what it has.
    async fn account_roles_many<P: Policy>(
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

    /// Who may answer on `resource`: the API token alone; else the account with its roles, then the
    /// guest's grant on its root, when there is one.
    pub(crate) async fn voices<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
    ) -> Result<Vec<Voice<P::Role>>, AppError> {
        let id = resource.id();
        let tenant = resource.tenant().unwrap_or_default();
        if let Some(token) = self.token_now(db).await? {
            let registration = self.registration::<P>()?;
            let Some(role) = token_role::<P>(token) else {
                return Ok(Vec::new());
            };
            let root = self.root_id::<P>(db, registration, &id).await?;
            return Ok(root
                .filter(|root| token_is_on(token, root, resource))
                .map(|_| Voice::token(token, role))
                .into_iter()
                .collect());
        }
        let roles = self.read_roles::<P>(db, &id, &tenant).await?;
        let mut voices: Vec<_> = Voice::account(&self.principal, roles).into_iter().collect();
        if let Some(guest) = self.guest_now(db).await?
            && guest.reaches::<P>()
        {
            let registration = self.registration::<P>()?;
            if let Some(root) = self.root_id::<P>(db, registration, &id).await?
                && let Some((grant, role)) = guest.on::<P>(&root.canonical, &tenant)
            {
                voices.push(Voice::grant(grant, role));
            }
        }
        Ok(voices)
    }

    /// [`voices`](Self::voices) of each of `resources`, with the reads of
    /// [`account_roles_many`](Self::account_roles_many).
    pub(crate) async fn voices_many<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resources: &[P],
    ) -> Result<HashMap<P::Id, Vec<Voice<P::Role>>>, AppError> {
        let mut out: HashMap<P::Id, Vec<Voice<P::Role>>> = HashMap::new();
        if let Some(token) = self.token_now(db).await? {
            let registration = self.registration::<P>()?;
            let role = token_role::<P>(token);
            let climbed = self.root_ids::<P>(db, registration, resources).await?;
            for resource in resources {
                let id = resource.id();
                let root = climbed.get(&id.canonical()).and_then(Option::as_ref);
                let voice = role
                    .filter(|_| root.is_some_and(|root| token_is_on(token, root, resource)))
                    .map(|role| Voice::token(token, role));
                out.insert(id, voice.into_iter().collect());
            }
            return Ok(out);
        }
        for (id, roles) in self.account_roles_many::<P>(db, resources).await? {
            let account = Voice::account(&self.principal, roles).into_iter().collect();
            out.insert(id, account);
        }
        let Some(guest) = self.guest_now(db).await? else {
            return Ok(out);
        };
        if !guest.reaches::<P>() {
            return Ok(out);
        }
        let registration = self.registration::<P>()?;
        let climbed = self.root_ids::<P>(db, registration, resources).await?;
        for resource in resources {
            let id = resource.id();
            let Some(Some(root)) = climbed.get(&id.canonical()) else {
                continue;
            };
            let tenant = resource.tenant().unwrap_or_default();
            if let Some((grant, role)) = guest.on::<P>(&root.canonical, &tenant) {
                out.entry(id).or_default().push(Voice::grant(grant, role));
            }
        }
        Ok(out)
    }

    /// The decision on a resource already loaded, and who answered: 404 when nobody of the request
    /// may `VIEW` it, 403 when one sees it and no role allows the action, the `Denied` of `refine`
    /// of who the role allowed. The `refine` runs in every form by id, for `VIEW` first: a resource
    /// it hides takes no other action, and the answer does not say it is there.
    pub(crate) async fn check_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resource: &P,
        action: P::Action,
    ) -> Result<Actor, AppError> {
        self.someone()?;
        let voices = self.voices(db, resource).await?;
        let decided = decide(resource, &voices, action).map(|voice| voice.actor.clone());
        if decided.is_err()
            && let Some(checks) = &self.guest_marker
            && voices
                .iter()
                .any(|voice| voice.is_guest() && voice.passes::<P>(P::VIEW))
        {
            checks.refused.store(true, Ordering::Relaxed);
        }
        decided.map_err(|refusal| match refusal {
            Refusal::NoRole if self.token.is_some() => answers::insufficient_scope(),
            refusal => refusal.into(),
        })
    }

    pub(crate) async fn find_impl<P: Load>(
        &self,
        db: &impl ConnectionTrait,
        id: P::Id,
        action: P::Action,
    ) -> Result<P, AppError> {
        self.mark();
        // The refusal of nobody comes before the row is read, so it says nothing of it.
        self.someone()?;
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
            Ok(_) => true,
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
        Ok(roles_of(&self.voices(db, resource).await?).to_vec())
    }

    pub(crate) async fn roles_many_impl<P: Policy>(
        &self,
        db: &impl ConnectionTrait,
        resources: &[P],
    ) -> Result<HashMap<P::Id, Vec<P::Role>>, AppError> {
        Ok(self
            .voices_many(db, resources)
            .await?
            .into_iter()
            .map(|(id, voices)| (id, roles_of(&voices).to_vec()))
            .collect())
    }

    /// The condition of a list. `refine` adds the type's `refine_sql`. As in [`decide`], a row is
    /// the account's when a role of it allows `action`, and the grant's only where none does.
    fn condition<P: Policy>(
        &self,
        alias: &'static str,
        action: P::Action,
        refine: bool,
        guest: Option<&GuestAccess>,
    ) -> Result<Sql, AppError> {
        assert!(
            Sql::is_ident(alias) && !alias.contains('.'),
            "Authz::filter({alias:?}): the alias is [A-Za-z_][A-Za-z0-9_]*"
        );
        if !self.is_someone() && guest.is_none() {
            return Ok(sql!("(1=0)"));
        }
        let registration = self.registration::<P>()?;
        let backend = self.state.db.get_database_backend();
        let tenant = self.tenant.clone().unwrap_or_default();
        // The rows of who answers, less what its `refine_sql` cuts: `VIEW`'s cut too, as the check
        // does.
        let cut = |condition: &Sql, who: &Who<P::Role>| {
            let mut all = vec![condition.clone()];
            if refine {
                if action != P::VIEW {
                    all.extend(P::refine_sql(who, P::VIEW, alias).map(|cut| sql!("({cut})")));
                }
                all.extend(P::refine_sql(who, action, alias).map(|cut| sql!("({cut})")));
            }
            let all = Sql::join(all, " AND ");
            sql!("({all})")
        };

        if let Some(token) = &self.token {
            let role = token_role::<P>(token).filter(|role| {
                token.key.target.tenant == tenant
                    && [P::VIEW, action]
                        .iter()
                        .all(|action| P::allows(*role, *action) && P::token_passes(*action))
            });
            if role.is_none() {
                return Ok(sql!("(1=0)"));
            }
            let condition = self
                .builder(backend)
                .within(registration, alias, &token.key.target.id)
                .map_err(internal)?;
            let who = Who::new(Principal::Token(token.actor()), Vec::new());
            return Ok(cut(&condition, &who));
        }

        let mut parts = Vec::new();
        let mut of_account = None;
        if let Principal::User { id: user, admin } = &self.principal {
            of_account = if *admin && P::admin_passes(action) {
                Some(sql!("1=1"))
            } else {
                let names: Vec<&'static str> = <P::Role as Named>::ALL
                    .iter()
                    .filter(|role| P::allows(**role, action))
                    .map(|role| role.name())
                    .collect();
                self.builder(backend)
                    .visible(registration, alias, *user, &tenant, &names)
                    .map_err(internal)?
            };
            if let Some(condition) = &of_account {
                let who = Who::new(self.principal.clone(), Vec::new());
                parts.push(cut(condition, &who));
            }
        }
        // One condition for each grant, since the `refine_sql` may look at the account behind it.
        let mut of_grants = Vec::new();
        for grant in guest
            .into_iter()
            .flat_map(|guest| guest.allowing::<P>(&tenant, action))
        {
            let condition = self
                .builder(backend)
                .within(registration, alias, &grant.resource_id)
                .map_err(internal)?;
            of_grants.push(cut(&condition, &grant.who(Vec::new())));
        }
        if !of_grants.is_empty() {
            let granted = Sql::join(of_grants, " OR ");
            parts.push(match &of_account {
                // Not `NOT (..)`: a NULL in the account's condition is no role, and the row stays.
                Some(account) => sql!("(({granted}) AND ({account}) IS NOT TRUE)"),
                None => sql!("({granted})"),
            });
        }
        Ok(match parts.len() {
            0 => sql!("(1=0)"),
            1 => parts.remove(0),
            _ => {
                let any = Sql::join(parts, " OR ");
                sql!("({any})")
            }
        })
    }

    pub(crate) fn filter_impl<P: Policy>(
        &self,
        alias: &'static str,
        action: P::Action,
        refine: bool,
    ) -> Sql {
        self.mark();
        match self.condition::<P>(alias, action, refine, self.guest.as_deref()) {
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
        self.token_now(db).await?;
        let guest = self.guest_now(db).await?;
        if !self.is_someone() && guest.is_none() {
            return Ok(allowed);
        }
        let condition = self.condition::<P>("rwfw_row", action, false, guest.as_deref())?;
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
        self.not_a_token()?;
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
        self.not_a_token()?;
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
        self.not_a_token()?;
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
        // Off too: turned on again, a token left here would open whatever takes the id.
        if self.state.api_tokens.is_on() || crate::auth::has_table(db, "rwfw_api_tokens").await? {
            crate::api_tokens::forget(db, &crate::api_tokens::Target::of(resource)).await?;
        }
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
        self.not_a_token()?;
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
                // No one: the group lost its last member, or a column keeps the id in another
                // form (a UUID as text). Whoever it was, we cannot name them.
                if members.is_empty() {
                    crate::streams::recheck_all(&self.state.bus, db).await?;
                    return Ok(());
                }
                let members: Vec<Uuid> = members.into_iter().collect();
                self.notify(db, &members).await
            }
        }
    }
}
