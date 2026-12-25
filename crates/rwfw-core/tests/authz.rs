//! R33, stage A: the roles of a user on a resource, from the app's tables and from the
//! framework's `rwfw_memberships`. SQLite by default; Postgres (with row-level security on the
//! projects) with `RWFW_TEST_DATABASE_URL`.
//!
//! The model: an organization (inherited manager), a project (person, group, active, until), its
//! prototypes (a child with a policy of its own), their screens (a third level) and a vault with
//! an integer id, whose roles live in the framework's table.

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::{CurrentUser, PendingUser};
use rwfw_core::authz::testing::filter_vs_find;
use rwfw_core::authz::{
    Action, Authz, AuthzId, Change, Denied, Load, Memberships, Named, Parent, Policy, Resource,
    Role, Who,
};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{Scope, ScopeResolver, ScopedDb};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::{ConnectionTrait, DatabaseBackend, TransactionTrait};
use serde_json::{Value, json};
use uuid::Uuid;

/// The runtime role of the Postgres run, which the policies keep to their tenant.
const ROLE: &str = "rwfw_authz_test_runtime";

const fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

const T1: Uuid = id(0x71);
const T2: Uuid = id(0x72);
const ANA: Uuid = id(0xa1); // manager of P1 and P2
const BEN: Uuid = id(0xa2); // viewer of P1
const CAL: Uuid = id(0xa3); // developer of P1
const DAN: Uuid = id(0xa4); // in the group that is author of P1
const EVA: Uuid = id(0xa5); // owner of the organization O1
const FOX: Uuid = id(0xa6); // manager of P1, removed
const GIL: Uuid = id(0xa7); // manager of P1, until the year 2000
const HAL: Uuid = id(0xa8); // a role the code does not know
const NOB: Uuid = id(0xa9); // nothing
const ADM: Uuid = id(0xaa); // the global admin
const IAN: Uuid = id(0xab); // viewer by himself and author by the group
const ZED: Uuid = id(0xac); // manager of P4, in another tenant
const G1: Uuid = id(0x61);
const O1: Uuid = id(0x51);
const O2: Uuid = id(0x52);
const P1: Uuid = id(0x11);
const P2: Uuid = id(0x12);
const P3: Uuid = id(0x13);
const P4: Uuid = id(0x14);
const PT1: Uuid = id(0x21);
const PT2: Uuid = id(0x22);
const S1: Uuid = id(0x31);

// --- the organization ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Role)]
enum OrgRole {
    Owner,
    Member,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Action)]
enum OrgAction {
    View,
}

struct Org {
    id: Uuid,
}

impl Resource for Org {
    const KIND: &'static str = "org";
    const TABLE: &'static str = "ac_orgs";
    type Id = Uuid;
    fn id(&self) -> Uuid {
        self.id
    }
}

impl Policy for Org {
    type Root = Self;
    type Role = OrgRole;
    type Action = OrgAction;
    const VIEW: OrgAction = OrgAction::View;
    fn allows(_: OrgRole, _: OrgAction) -> bool {
        true
    }
}

// --- the project, a root with groups, states and inheritance -----------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Role)]
enum ProjectRole {
    Manager,
    Author,
    Developer,
    Viewer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Action)]
enum ProjectAction {
    View,
    Comment,
    Publish,
    Manage,
}

struct Project {
    id: Uuid,
    archived: bool,
}

impl Resource for Project {
    const KIND: &'static str = "project";
    const TABLE: &'static str = "ac_projects";
    type Id = Uuid;
    fn id(&self) -> Uuid {
        self.id
    }
}

impl Policy for Project {
    type Root = Self;
    type Role = ProjectRole;
    type Action = ProjectAction;
    const VIEW: ProjectAction = ProjectAction::View;

    fn allows(role: ProjectRole, action: ProjectAction) -> bool {
        use {ProjectAction::*, ProjectRole::*};
        match action {
            View => true,
            Comment => role != Viewer,
            Publish => matches!(role, Manager | Author),
            Manage => role == Manager,
        }
    }

    fn admin_passes(action: ProjectAction) -> bool {
        action == ProjectAction::View
    }

    fn refine(&self, _: &Who<ProjectRole>, action: ProjectAction) -> Result<(), Denied> {
        if self.archived && action != ProjectAction::View {
            return Err(Denied::conflict(
                "project_archived",
                "The project is archived.",
            ));
        }
        Ok(())
    }

    fn refine_sql(_: &Who<ProjectRole>, action: ProjectAction, alias: &'static str) -> Option<Sql> {
        (action != ProjectAction::View).then(|| sql!("NOT {alias:raw}.archived"))
    }
}

impl Load for Project {
    async fn load(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Project>, AppError> {
        let row = sql!("SELECT id, archived FROM ac_projects WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|row| Project {
            id,
            archived: rwfw_core::sql::get_bool(&row, "archived").expect("archived"),
        }))
    }
}

// --- the prototype, a child whose Developer does not see it --------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Action)]
enum PrototypeAction {
    View,
    Edit,
}

struct Prototype {
    id: Uuid,
    locked: bool,
}

impl Resource for Prototype {
    const KIND: &'static str = "prototype";
    const TABLE: &'static str = "ac_prototypes";
    type Id = Uuid;
    fn id(&self) -> Uuid {
        self.id
    }
}

impl Policy for Prototype {
    type Root = Project;
    type Role = ProjectRole;
    type Action = PrototypeAction;
    const VIEW: PrototypeAction = PrototypeAction::View;
    const PARENT: Option<Parent> = Some(Parent::of::<Project>("project_id"));

    fn allows(role: ProjectRole, action: PrototypeAction) -> bool {
        match action {
            PrototypeAction::View => role != ProjectRole::Developer,
            PrototypeAction::Edit => matches!(role, ProjectRole::Manager | ProjectRole::Author),
        }
    }

    fn refine(&self, _: &Who<ProjectRole>, action: PrototypeAction) -> Result<(), Denied> {
        if self.locked && action == PrototypeAction::Edit {
            return Err(Denied::conflict("prototype_locked", "It is locked."));
        }
        Ok(())
    }

    fn refine_sql(
        _: &Who<ProjectRole>,
        action: PrototypeAction,
        alias: &'static str,
    ) -> Option<Sql> {
        (action == PrototypeAction::Edit).then(|| sql!("NOT {alias:raw}.locked"))
    }
}

impl Load for Prototype {
    async fn load(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Prototype>, AppError> {
        let row = sql!("SELECT id, locked FROM ac_prototypes WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|row| Prototype {
            id,
            locked: rwfw_core::sql::get_bool(&row, "locked").expect("locked"),
        }))
    }
}

// --- the screen, a third level --------------------------------------------------------------------

struct Screen {
    id: Uuid,
}

impl Resource for Screen {
    const KIND: &'static str = "screen";
    const TABLE: &'static str = "ac_screens";
    type Id = Uuid;
    fn id(&self) -> Uuid {
        self.id
    }
}

impl Policy for Screen {
    type Root = Project;
    type Role = ProjectRole;
    type Action = PrototypeAction;
    const VIEW: PrototypeAction = PrototypeAction::View;
    const PARENT: Option<Parent> = Some(Parent::of::<Prototype>("prototype_id"));

    fn allows(role: ProjectRole, action: PrototypeAction) -> bool {
        match action {
            PrototypeAction::View => role != ProjectRole::Developer,
            PrototypeAction::Edit => role == ProjectRole::Manager,
        }
    }
}

impl Load for Screen {
    async fn load(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Screen>, AppError> {
        let row = sql!("SELECT id FROM ac_screens WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|_| Screen { id }))
    }
}

// --- the vault: an integer id, the framework's table, a tenant of its own ------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Role)]
enum VaultRole {
    Admin,
    Member,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Action)]
enum VaultAction {
    View,
    Edit,
    Manage,
}

struct Vault {
    id: i64,
    tenant: Option<String>,
}

impl Resource for Vault {
    const KIND: &'static str = "vault";
    const TABLE: &'static str = "ac_vaults";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
    fn tenant(&self) -> Option<String> {
        self.tenant.clone()
    }
}

impl Policy for Vault {
    type Root = Self;
    type Role = VaultRole;
    type Action = VaultAction;
    const VIEW: VaultAction = VaultAction::View;
    fn allows(role: VaultRole, action: VaultAction) -> bool {
        match action {
            VaultAction::View | VaultAction::Edit => true,
            VaultAction::Manage => role == VaultRole::Admin,
        }
    }
}

impl Load for Vault {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Vault>, AppError> {
        let row = sql!("SELECT tenant_id FROM ac_vaults WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|row| Vault {
            id,
            tenant: row.try_get::<String>("", "tenant_id").ok(),
        }))
    }
}

/// A type whose table has no index on the columns the checks start from.
struct Loose {
    id: Uuid,
}

impl Resource for Loose {
    const KIND: &'static str = "loose";
    const TABLE: &'static str = "ac_loose";
    type Id = Uuid;
    fn id(&self) -> Uuid {
        self.id
    }
}

impl Policy for Loose {
    type Root = Self;
    type Role = ProjectRole;
    type Action = ProjectAction;
    const VIEW: ProjectAction = ProjectAction::View;
    fn allows(_: ProjectRole, _: ProjectAction) -> bool {
        true
    }
}

// --- the schema ------------------------------------------------------------------------------------

const POSTGRES: &str = "
CREATE TABLE ac_orgs (id UUID PRIMARY KEY);
CREATE TABLE ac_org_roles (org_id UUID NOT NULL, user_id UUID, role TEXT);
CREATE INDEX ac_org_roles_user ON ac_org_roles (user_id);
CREATE INDEX ac_org_roles_org ON ac_org_roles (org_id);
CREATE TABLE ac_projects (id UUID PRIMARY KEY, tenant_id TEXT NOT NULL, org_id UUID,
    archived BOOLEAN NOT NULL DEFAULT FALSE);
SELECT rwfw_protect('ac_projects', 'tenant_id');
CREATE TABLE ac_project_roles (project_id UUID NOT NULL, user_id UUID, group_id UUID,
    role TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', expires_at TIMESTAMPTZ,
    seq INTEGER);
CREATE INDEX ac_project_roles_user ON ac_project_roles (user_id);
CREATE INDEX ac_project_roles_project ON ac_project_roles (project_id);
CREATE TABLE ac_group_members (group_id UUID NOT NULL, user_id UUID NOT NULL);
CREATE INDEX ac_group_members_user ON ac_group_members (user_id);
CREATE TABLE ac_prototypes (id UUID PRIMARY KEY, project_id UUID NOT NULL,
    locked BOOLEAN NOT NULL DEFAULT FALSE);
CREATE TABLE ac_screens (id UUID PRIMARY KEY, prototype_id UUID NOT NULL);
CREATE TABLE ac_vaults (id BIGINT PRIMARY KEY, tenant_id TEXT NOT NULL);
CREATE TABLE ac_loose (id UUID PRIMARY KEY);
CREATE TABLE ac_loose_roles (loose_id UUID NOT NULL, user_id UUID NOT NULL, role TEXT NOT NULL);
";

const SQLITE: &str = "
CREATE TABLE ac_orgs (id BLOB PRIMARY KEY);
CREATE TABLE ac_org_roles (org_id BLOB NOT NULL, user_id BLOB, role TEXT);
CREATE TABLE ac_projects (id BLOB PRIMARY KEY, tenant_id TEXT NOT NULL, org_id BLOB,
    archived INTEGER NOT NULL DEFAULT 0);
CREATE TABLE ac_project_roles (project_id BLOB NOT NULL, user_id BLOB, group_id BLOB,
    role TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', expires_at TEXT, seq INTEGER);
CREATE TABLE ac_group_members (group_id BLOB NOT NULL, user_id BLOB NOT NULL);
CREATE TABLE ac_prototypes (id BLOB PRIMARY KEY, project_id BLOB NOT NULL,
    locked INTEGER NOT NULL DEFAULT 0);
CREATE TABLE ac_screens (id BLOB PRIMARY KEY, prototype_id BLOB NOT NULL);
CREATE TABLE ac_vaults (id INTEGER PRIMARY KEY, tenant_id TEXT NOT NULL);
CREATE TABLE ac_loose (id BLOB PRIMARY KEY);
CREATE TABLE ac_loose_roles (loose_id BLOB NOT NULL, user_id BLOB NOT NULL, role TEXT NOT NULL);
";

// --- the app -----------------------------------------------------------------------------------------

struct Ac;

#[async_trait::async_trait]
impl Module for Ac {
    fn name(&self) -> &str {
        "ac"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612240201",
            "create_ac_tables",
            POSTGRES,
            SQLITE,
        )]
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/find/{kind}/{id}/{action}", get(find))
            .route("/page/{id}", get(page))
            .route("/roles/{id}", get(roles))
            .route("/roles-many", get(roles_many))
            .route("/roles-many-child", get(roles_many_child))
            .route("/list/{kind}/{action}", get(list))
            .route("/agree/{kind}/{action}", get(agree))
            .route("/many/{kind}/{action}", get(many))
            .route("/cache", get(cache))
            .route("/cache-child", get(cache_child))
            .route("/cache-fresh", post(cache_fresh))
            .route("/group-changed", post(group_changed))
            .route("/group-text-changed", post(group_text_changed))
            .route("/group-emptied", post(group_emptied))
            .route("/txn/{id}", get(in_a_transaction))
            .route(
                "/vault/{tenant}/{id}/grant/{user}/{role}",
                post(vault_grant),
            )
            .route(
                "/vault/{tenant}/{id}/revoke/{user}/{role}",
                post(vault_revoke),
            )
            .route("/vault/{tenant}/{id}/forget", post(vault_forget))
            .route("/vault/{tenant}/{id}/{action}", get(vault_require))
            .layer(axum::middleware::from_fn(test_user))
    }
}

/// `x-test-user: <uuid>` signs the user in; `x-test-admin` makes them the global admin and
/// `x-test-pending` a user who has to confirm the email.
async fn test_user(mut request: Request, next: Next) -> Response {
    let user = request
        .headers()
        .get("x-test-user")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uuid>().ok());
    let admin = request.headers().contains_key("x-test-admin");
    let pending = request.headers().contains_key("x-test-pending");
    if let Some(user) = user {
        let current = CurrentUser::new(user, "Test", "test@example.test");
        if pending {
            request.extensions_mut().insert(PendingUser(current));
        } else {
            let current = if admin {
                current.roles(["admin"])
            } else {
                current
            };
            request.extensions_mut().insert(current);
        }
    }
    next.run(request).await
}

/// The tenant of the request, from `x-tenant`.
struct Tenant;

impl ScopeResolver for Tenant {
    async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
        Ok(match auth.header("x-tenant") {
            Some(tenant) => Scope::new().tenant(tenant),
            None => Scope::new(),
        })
    }
}

fn project_roles() -> rwfw_core::authz::TableMemberships {
    Memberships::table("ac_project_roles")
        .resource("project_id")
        .user("user_id")
        .role("role")
        .groups(
            "group_id",
            Memberships::groups("ac_group_members", "group_id", "user_id"),
        )
        .active("status", &["active"])
        .until("expires_at")
        .inherit::<Org, _>("org_id", |role| {
            matches!(role, OrgRole::Owner).then_some(ProjectRole::Manager)
        })
}

fn declared(app: RwfwApp) -> RwfwApp {
    app.resource::<Org>(
        Memberships::table("ac_org_roles")
            .resource("org_id")
            .user("user_id")
            .role("role"),
    )
    .resource::<Project>(project_roles())
    .resource::<Prototype>(Memberships::root())
    .resource::<Screen>(Memberships::root())
    .resource::<Vault>(Memberships::framework())
    .resource::<Loose>(
        Memberships::table("ac_loose_roles")
            .resource("loose_id")
            .user("user_id")
            .role("role"),
    )
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    declared(RwfwApp::new(config).module(Box::new(Ac)).scope(Tenant))
        .build()
        .await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Ac)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn builder() -> TestAppBuilder {
    TestApp::builder().config("database.runtime_role", ROLE)
}

async fn app() -> TestApp {
    let app = builder().boot(build, run_migrations).await;
    seed(&app).await;
    app
}

fn postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == DatabaseBackend::Postgres
}

// --- the data ------------------------------------------------------------------------------------------

async fn run(app: &TestApp, query: Sql) {
    query.execute(app.db()).await.unwrap();
}

async fn project(app: &TestApp, id: Uuid, tenant: Uuid, org: Option<Uuid>, archived: bool) {
    let tenant = tenant.to_string();
    run(
        app,
        sql!(
            "INSERT INTO ac_projects (id, tenant_id, org_id, archived) \
             VALUES ({id}, {tenant}, {org}, {archived})"
        ),
    )
    .await;
}

async fn role(
    app: &TestApp,
    project: Uuid,
    user: Option<Uuid>,
    group: Option<Uuid>,
    role: &str,
    status: &str,
) {
    run(
        app,
        sql!(
            "INSERT INTO ac_project_roles (project_id, user_id, group_id, role, status) \
             VALUES ({project}, {user}, {group}, {role}, {status})"
        ),
    )
    .await;
}

async fn seed(app: &TestApp) {
    for org in [O1, O2] {
        run(app, sql!("INSERT INTO ac_orgs (id) VALUES ({org})")).await;
    }
    let owner = "owner";
    run(
        app,
        sql!("INSERT INTO ac_org_roles (org_id, user_id, role) VALUES ({O1}, {EVA}, {owner})"),
    )
    .await;
    // A row whose role is NULL gives none, and breaks no check.
    run(
        app,
        sql!("INSERT INTO ac_org_roles (org_id, user_id, role) VALUES ({O1}, {HAL}, NULL)"),
    )
    .await;
    project(app, P1, T1, Some(O1), false).await;
    project(app, P2, T1, Some(O2), true).await;
    project(app, P3, T1, Some(O1), false).await;
    project(app, P4, T2, None, false).await;

    role(app, P1, Some(ANA), None, "manager", "active").await;
    role(app, P2, Some(ANA), None, "manager", "active").await;
    role(app, P1, Some(BEN), None, "viewer", "active").await;
    role(app, P1, Some(CAL), None, "developer", "active").await;
    role(app, P1, None, Some(G1), "author", "active").await;
    role(app, P1, Some(FOX), None, "manager", "removed").await;
    role(app, P1, Some(GIL), None, "manager", "active").await;
    let past = Sql::time(
        chrono::DateTime::parse_from_rfc3339("2000-01-01T00:00:00Z")
            .unwrap()
            .into(),
    );
    run(
        app,
        sql!("UPDATE ac_project_roles SET expires_at = {past} WHERE user_id = {GIL}"),
    )
    .await;
    role(app, P1, Some(HAL), None, "wizard", "active").await;
    role(app, P1, Some(IAN), None, "viewer", "active").await;
    // A row with neither a user nor a group never matches.
    role(app, P1, None, None, "manager", "active").await;
    role(app, P4, Some(ZED), None, "manager", "active").await;
    for user in [DAN, IAN] {
        run(
            app,
            sql!("INSERT INTO ac_group_members (group_id, user_id) VALUES ({G1}, {user})"),
        )
        .await;
    }

    run(
        app,
        sql!("INSERT INTO ac_prototypes (id, project_id, locked) VALUES ({PT1}, {P1}, {false})"),
    )
    .await;
    run(
        app,
        sql!("INSERT INTO ac_prototypes (id, project_id, locked) VALUES ({PT2}, {P1}, {true})"),
    )
    .await;
    run(
        app,
        sql!("INSERT INTO ac_screens (id, prototype_id) VALUES ({S1}, {PT1})"),
    )
    .await;
    let t1 = T1.to_string();
    for vault in [1_i64, 2] {
        run(
            app,
            sql!("INSERT INTO ac_vaults (id, tenant_id) VALUES ({vault}, {t1})"),
        )
        .await;
    }
}

// --- the handlers ----------------------------------------------------------------------------------------

fn not_found() -> AppError {
    AppError::NotFound("Not found".into())
}

fn action_of<A: Named>(name: &str) -> Result<A, AppError> {
    A::from_name(name).ok_or_else(|| AppError::BadRequest(format!("no action {name}")))
}

async fn find_one<P: Load>(
    authz: &Authz,
    db: &ScopedDb,
    id: P::Id,
    action: &str,
) -> Result<Json<Value>, AppError> {
    authz.find::<P>(db, id, action_of(action)?).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn find(
    authz: Authz,
    db: ScopedDb,
    Path((kind, id, action)): Path<(String, String, String)>,
) -> Result<Json<Value>, AppError> {
    let uuid = || id.parse::<Uuid>().map_err(|_| not_found());
    match kind.as_str() {
        "project" => find_one::<Project>(&authz, &db, uuid()?, &action).await,
        "prototype" => find_one::<Prototype>(&authz, &db, uuid()?, &action).await,
        "screen" => find_one::<Screen>(&authz, &db, uuid()?, &action).await,
        _ => Err(not_found()),
    }
}

/// The page of a browser: `find` and nothing else.
async fn page(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<Json<Value>, AppError> {
    find_one::<Project>(&authz, &db, id, "view").await
}

fn names<R: Named>(roles: &[R]) -> Vec<&'static str> {
    roles.iter().map(|role| role.name()).collect()
}

async fn roles(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<Json<Value>, AppError> {
    let project = Project::load(&db, id).await?.ok_or_else(not_found)?;
    Ok(Json(json!(names(&authz.roles(&db, &project).await?))))
}

/// The roles of the projects 1 to 3 in one go.
async fn roles_many(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    let mut projects = Vec::new();
    for id in [P1, P2, P3] {
        projects.extend(Project::load(&db, id).await?);
    }
    let roles = authz.roles_many(&db, &projects).await?;
    Ok(Json(json!(
        roles
            .iter()
            .map(|(id, roles)| (id.simple().to_string(), names(roles)))
            .collect::<std::collections::BTreeMap<_, _>>()
    )))
}

/// The roles of two prototypes, one that is not in the table and a screen, with how many reads
/// each step had made.
async fn roles_many_child(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    let mut prototypes = Vec::new();
    for id in [PT1, PT2] {
        prototypes.extend(Prototype::load(&db, id).await?);
    }
    prototypes.push(Prototype {
        id: id(0x2f),
        locked: false,
    });
    let of = authz.roles_many(&db, &prototypes).await?;
    let first = json!([authz.chain_queries(), authz.queries()]);
    let _ = authz.roles_many(&db, &prototypes).await?;
    let again = json!([authz.chain_queries(), authz.queries()]);
    let mut screens = Vec::new();
    screens.extend(Screen::load(&db, S1).await?);
    let screen = authz.roles_many(&db, &screens).await?;
    let of_prototypes = [PT1, PT2, id(0x2f)].map(|id| names(&of[&id]));
    Ok(Json(json!({
        "prototypes": of_prototypes,
        "screen": names(&screen[&S1]),
        "first": first,
        "again": again,
        "screens": [authz.chain_queries(), authz.queries()],
    })))
}

fn canonical(ids: impl IntoIterator<Item = impl AuthzId>) -> Vec<String> {
    let mut ids: Vec<String> = ids.into_iter().map(|id| id.canonical()).collect();
    ids.sort();
    ids
}

async fn all_ids<P: Resource>(db: &ScopedDb) -> Result<Vec<P::Id>, AppError> {
    let (table, column) = (Sql::ident(P::TABLE), Sql::ident(P::ID_COLUMN));
    let mut ids = Vec::new();
    for row in sql!("SELECT {column} AS id FROM {table}").all(db).await? {
        ids.push(<P::Id as AuthzId>::read(&row, "id")?);
    }
    Ok(ids)
}

async fn list_of<P: Policy>(
    authz: &Authz,
    db: &ScopedDb,
    action: &str,
) -> Result<Json<Value>, AppError> {
    let condition = authz.filter::<P>("t", action_of(action)?);
    let (table, column) = (Sql::ident(P::TABLE), Sql::ident(P::ID_COLUMN));
    let mut ids = Vec::new();
    for row in sql!("SELECT t.{column} AS id FROM {table} AS t WHERE {condition}")
        .all(db)
        .await?
    {
        ids.push(<P::Id as AuthzId>::read(&row, "id")?);
    }
    Ok(Json(json!(canonical(ids))))
}

async fn agree_on<P: Load>(
    authz: &Authz,
    db: &ScopedDb,
    action: &str,
) -> Result<Json<Value>, AppError> {
    let differences = filter_vs_find::<P>(authz, db, action_of(action)?).await?;
    Ok(Json(json!(
        differences
            .iter()
            .map(|difference| format!("{difference:?}"))
            .collect::<Vec<_>>()
    )))
}

async fn many_of<P: Policy>(
    authz: &Authz,
    db: &ScopedDb,
    action: &str,
) -> Result<Json<Value>, AppError> {
    let ids = all_ids::<P>(db).await?;
    let allowed = authz.can_many::<P>(db, &ids, action_of(action)?).await?;
    Ok(Json(json!(canonical(allowed))))
}

/// `$run::<Type>(..)` for the type a path names.
macro_rules! by_kind {
    ($kind:expr, $run:ident($($arg:expr),*)) => {
        match $kind.as_str() {
            "project" => $run::<Project>($($arg),*).await,
            "prototype" => $run::<Prototype>($($arg),*).await,
            "screen" => $run::<Screen>($($arg),*).await,
            "vault" => $run::<Vault>($($arg),*).await,
            _ => Err(not_found()),
        }
    };
}

async fn list(
    authz: Authz,
    db: ScopedDb,
    Path((kind, action)): Path<(String, String)>,
) -> Result<Json<Value>, AppError> {
    by_kind!(kind, list_of(&authz, &db, &action))
}

async fn agree(
    authz: Authz,
    db: ScopedDb,
    Path((kind, action)): Path<(String, String)>,
) -> Result<Json<Value>, AppError> {
    by_kind!(kind, agree_on(&authz, &db, &action))
}

async fn many(
    authz: Authz,
    db: ScopedDb,
    Path((kind, action)): Path<(String, String)>,
) -> Result<Json<Value>, AppError> {
    by_kind!(kind, many_of(&authz, &db, &action))
}

/// How many reads of the database the checks made, after each step.
async fn cache(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    let project = Project::load(&db, P1).await?.ok_or_else(not_found)?;
    let mut reads = Vec::new();
    let _ = authz.can(&db, &project, ProjectAction::Publish).await;
    reads.push(authz.queries());
    let _ = authz.can(&db, &project, ProjectAction::Manage).await;
    reads.push(authz.queries());
    // Another `Authz` of the same request shares the cache.
    let _ = authz.can(&db, &project, ProjectAction::Comment).await;
    reads.push(authz.queries());
    // `fresh` reads again.
    let _ = authz
        .fresh()
        .can(&db, &project, ProjectAction::Publish)
        .await;
    reads.push(authz.queries());
    let _ = authz.can(&db, &project, ProjectAction::Publish).await;
    reads.push(authz.queries());
    // A change clears it.
    authz.changed(&db, Change::User(ANA)).await?;
    let _ = authz.can(&db, &project, ProjectAction::Publish).await;
    reads.push(authz.queries());
    Ok(Json(json!(reads)))
}

/// A role taken away with `fresh()` inside the request, and what the request says after it.
async fn cache_fresh(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    let vault = vault(&T1.to_string(), 5);
    authz.grant(&db, ANA, &vault, VaultRole::Admin).await?;
    let before = authz.can(&db, &vault, VaultAction::Manage).await;
    authz
        .fresh()
        .revoke(&db, ANA, &vault, VaultRole::Admin)
        .await?;
    let after = authz.can(&db, &vault, VaultAction::Manage).await;
    Ok(Json(json!([before, after])))
}

async fn group_changed(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    authz.changed(&db, Change::group(G1)).await?;
    Ok(Json(json!(true)))
}

/// The same group in the form its column does not hold.
async fn group_text_changed(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    authz.changed(&db, Change::group(G1.to_string())).await?;
    Ok(Json(json!(true)))
}

/// The last members leave the group: its list is empty when the change is told.
async fn group_emptied(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    sql!("DELETE FROM ac_group_members WHERE group_id = {G1}")
        .execute(&db)
        .await?;
    authz.changed(&db, Change::group(G1)).await?;
    Ok(Json(json!(true)))
}

/// Three children and a grandchild of one root: one read of the roles, a climb for each.
async fn cache_child(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    authz
        .find::<Prototype>(&db, PT1, PrototypeAction::View)
        .await?;
    authz
        .find::<Prototype>(&db, PT2, PrototypeAction::View)
        .await?;
    authz.find::<Screen>(&db, S1, PrototypeAction::View).await?;
    authz.find::<Project>(&db, P1, ProjectAction::View).await?;
    Ok(Json(
        json!({ "roles": authz.queries(), "climbs": authz.chain_queries() }),
    ))
}

/// The check inside a transaction the handler opened: it must use it, and not wait for the pool.
async fn in_a_transaction(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let tx = state.db.begin().await?;
    sql!("UPDATE ac_project_roles SET role = role WHERE project_id = {id}")
        .execute(&tx)
        .await?;
    let can = authz
        .can(
            &tx,
            &Project {
                id,
                archived: false,
            },
            ProjectAction::Manage,
        )
        .await;
    tx.commit().await?;
    Ok(Json(json!({ "can": can })))
}

fn vault(tenant: &str, id: i64) -> Vault {
    Vault {
        id,
        tenant: (tenant != "-").then(|| tenant.to_string()),
    }
}

async fn vault_grant(
    authz: Authz,
    db: ScopedDb,
    Path((tenant, id, user, role)): Path<(String, i64, Uuid, String)>,
) -> Result<Json<Value>, AppError> {
    let role = action_of::<VaultRole>(&role)?;
    Ok(Json(json!(
        authz.grant(&db, user, &vault(&tenant, id), role).await?
    )))
}

async fn vault_revoke(
    authz: Authz,
    db: ScopedDb,
    Path((tenant, id, user, role)): Path<(String, i64, Uuid, String)>,
) -> Result<Json<Value>, AppError> {
    let role = action_of::<VaultRole>(&role)?;
    Ok(Json(json!(
        authz.revoke(&db, user, &vault(&tenant, id), role).await?
    )))
}

async fn vault_forget(
    authz: Authz,
    db: ScopedDb,
    Path((tenant, id)): Path<(String, i64)>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(json!(authz.forget(&db, &vault(&tenant, id)).await?)))
}

async fn vault_require(
    authz: Authz,
    db: ScopedDb,
    Path((tenant, id, action)): Path<(String, i64, String)>,
) -> Result<Json<Value>, AppError> {
    authz
        .require(&db, &vault(&tenant, id), action_of(&action)?)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

// --- helpers of the tests --------------------------------------------------------------------------------------

/// A GET as `user` (none for the anonymous), in the tenant T1.
async fn get_as(app: &TestApp, path: &str, user: Option<Uuid>) -> (StatusCode, Value) {
    let mut request = app
        .get(path)
        .accept_json()
        .header("x-tenant", &T1.to_string());
    if let Some(user) = user {
        request = request.header("x-test-user", &user.to_string());
    }
    let response = request.send().await;
    (response.status(), response.json_value())
}

async fn status_of(app: &TestApp, path: &str, user: Uuid) -> u16 {
    get_as(app, path, Some(user)).await.0.as_u16()
}

fn find_path(kind: &str, id: impl std::fmt::Display, action: &str) -> String {
    format!("/ac/find/{kind}/{id}/{action}")
}

const USERS: [Uuid; 11] = [ANA, BEN, CAL, DAN, EVA, FOX, GIL, HAL, NOB, IAN, ZED];

// --- the matrix and the union ---------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn each_user_gets_the_answer_of_their_roles(app: TestApp) {
    let p1 = |action: &str| find_path("project", P1, action);
    // The person.
    assert_eq!(status_of(&app, &p1("manage"), ANA).await, 200);
    // The viewer sees, comments no, publishes no.
    assert_eq!(status_of(&app, &p1("view"), BEN).await, 200);
    assert_eq!(status_of(&app, &p1("comment"), BEN).await, 403);
    assert_eq!(status_of(&app, &p1("publish"), BEN).await, 403);
    assert_eq!(status_of(&app, &p1("comment"), CAL).await, 200);
    assert_eq!(status_of(&app, &p1("publish"), CAL).await, 403);
    // The group's author.
    assert_eq!(status_of(&app, &p1("publish"), DAN).await, 200);
    assert_eq!(status_of(&app, &p1("manage"), DAN).await, 403);
    // The organization's owner is a manager by inheritance, here and on a project of the same
    // organization that has no role of its own.
    assert_eq!(status_of(&app, &p1("manage"), EVA).await, 200);
    assert_eq!(
        status_of(&app, &find_path("project", P3, "manage"), EVA).await,
        200
    );
    assert_eq!(
        status_of(&app, &find_path("project", P3, "view"), ANA).await,
        404
    );
    // The union: the viewer by himself and the author by the group.
    assert_eq!(status_of(&app, &p1("publish"), IAN).await, 200);
    // Removed, expired and a role the code does not know give nothing; nor does a stranger.
    for user in [FOX, GIL, HAL, NOB] {
        assert_eq!(status_of(&app, &p1("view"), user).await, 404, "{user}");
    }
}

#[rwfw_macros::test(app = app)]
async fn the_roles_are_the_union_in_the_order_of_the_enum(app: TestApp) {
    let roles = |user| {
        let app = &app;
        async move { get_as(app, &format!("/ac/roles/{P1}"), Some(user)).await.1 }
    };
    assert_eq!(roles(ANA).await, json!(["manager"]));
    assert_eq!(roles(IAN).await, json!(["author", "viewer"]));
    assert_eq!(roles(EVA).await, json!(["manager"]));
    assert_eq!(roles(HAL).await, json!([]));
    assert_eq!(roles(FOX).await, json!([]));
    assert_eq!(roles(GIL).await, json!([]));
    let anonymous = get_as(&app, &format!("/ac/roles/{P1}"), None).await;
    assert_eq!(anonymous.1, json!([]));

    let (_, many) = get_as(&app, "/ac/roles-many", Some(IAN)).await;
    assert_eq!(many[P1.simple().to_string()], json!(["author", "viewer"]));
    assert_eq!(many[P2.simple().to_string()], json!([]));
    let (status, many) = get_as(&app, "/ac/roles-many", Some(HAL)).await;
    assert_eq!(status, 200);
    assert_eq!(many[P1.simple().to_string()], json!([]));
    let (_, many) = get_as(&app, "/ac/roles-many", Some(EVA)).await;
    assert_eq!(many[P1.simple().to_string()], json!(["manager"]));
    assert_eq!(many[P3.simple().to_string()], json!(["manager"]));
    assert_eq!(many[P2.simple().to_string()], json!([]));
}

#[rwfw_macros::test(app = app)]
async fn the_admin_passes_only_where_the_type_says(app: TestApp) {
    let as_admin = |path: String| {
        let app = &app;
        async move {
            app.get(&path)
                .accept_json()
                .header("x-tenant", &T1.to_string())
                .header("x-test-user", &ADM.to_string())
                .header("x-test-admin", "1")
                .send()
                .await
                .status()
                .as_u16()
        }
    };
    // `admin_passes` is true for `view` alone: the admin sees, and a role is needed to act.
    assert_eq!(as_admin(find_path("project", P1, "view")).await, 200);
    assert_eq!(as_admin(find_path("project", P1, "manage")).await, 403);
    // The prototype's type says nothing: no role, no prototype.
    assert_eq!(as_admin(find_path("prototype", PT1, "view")).await, 404);
    // Without the admin role the same user sees nothing.
    assert_eq!(
        status_of(&app, &find_path("project", P1, "view"), ADM).await,
        404
    );
}

#[rwfw_macros::test(app = app)]
async fn nobody_and_the_pending_get_their_own_answer(app: TestApp) {
    let (status, body) = get_as(&app, &find_path("project", P1, "view"), None).await;
    assert_eq!(status, 401);
    assert_eq!(body["error"], "Unauthenticated");

    let response = app
        .get(&find_path("project", P1, "view"))
        .accept_json()
        .header("x-tenant", &T1.to_string())
        .header("x-test-user", &ANA.to_string())
        .header("x-test-pending", "1")
        .send()
        .await;
    assert_eq!(response.status().as_u16(), 403);
    assert_eq!(response.json_value()["error"], "email_not_confirmed");
}

#[rwfw_macros::test(app = app)]
async fn a_browser_without_a_session_goes_to_the_login(app: TestApp) {
    let response = app
        .get(&format!("/ac/page/{P1}"))
        .header("x-tenant", &T1.to_string())
        .send()
        .await;
    assert_eq!(response.status().as_u16(), 303);
    let location = response.header("location").unwrap_or_default().to_string();
    assert!(location.starts_with("/auth/login?return_to="), "{location}");

    let (status, body) = get_as(&app, &format!("/ac/page/{P1}"), None).await;
    assert_eq!(status, 401);
    assert_eq!(body["error"], "Unauthenticated");
}

// --- 404, 403 and the Denied ------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_absent_and_the_forbidden_have_the_same_body(app: TestApp) {
    let absent = get_as(&app, &find_path("project", id(0xdead), "view"), Some(ANA)).await;
    let forbidden = get_as(&app, &find_path("project", P1, "view"), Some(NOB)).await;
    assert_eq!(absent.0, 404);
    assert_eq!(forbidden.0, 404);
    assert_eq!(absent.1, forbidden.1);
    // Through the child's own policy too.
    let proto = get_as(&app, &find_path("prototype", PT1, "view"), Some(CAL)).await;
    assert_eq!(proto, absent);
}

#[rwfw_macros::test(app = app)]
async fn the_refine_denies_after_the_role_allowed(app: TestApp) {
    // The role may publish on P2, but the project is archived.
    let (status, body) = get_as(&app, &find_path("project", P2, "publish"), Some(ANA)).await;
    assert_eq!(status, 409);
    assert_eq!(body["code"], "project_archived");
    assert_eq!(body["error"], "The project is archived.");
    // Whoever may not publish is refused by the role first: 403, not 409.
    assert_eq!(
        status_of(&app, &find_path("project", P2, "publish"), BEN).await,
        404
    );
    assert_eq!(
        status_of(&app, &find_path("project", P2, "view"), ANA).await,
        200
    );
    let (status, body) = get_as(&app, &find_path("prototype", PT2, "edit"), Some(ANA)).await;
    assert_eq!(
        (status.as_u16(), body["code"].clone()),
        (409, json!("prototype_locked"))
    );
}

// --- the children -----------------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_child_has_a_policy_of_its_own_and_the_roles_of_its_root(app: TestApp) {
    // The developer sees the project and not the prototype nor its screen.
    assert_eq!(
        status_of(&app, &find_path("project", P1, "view"), CAL).await,
        200
    );
    assert_eq!(
        status_of(&app, &find_path("prototype", PT1, "view"), CAL).await,
        404
    );
    assert_eq!(
        status_of(&app, &find_path("screen", S1, "view"), CAL).await,
        404
    );
    // The viewer sees them and edits neither.
    assert_eq!(
        status_of(&app, &find_path("prototype", PT1, "view"), BEN).await,
        200
    );
    assert_eq!(
        status_of(&app, &find_path("prototype", PT1, "edit"), BEN).await,
        403
    );
    assert_eq!(
        status_of(&app, &find_path("screen", S1, "edit"), BEN).await,
        403
    );
    // The manager does; the organization's owner too, by inheritance, three levels down.
    assert_eq!(
        status_of(&app, &find_path("prototype", PT1, "edit"), ANA).await,
        200
    );
    assert_eq!(
        status_of(&app, &find_path("screen", S1, "edit"), ANA).await,
        200
    );
    assert_eq!(
        status_of(&app, &find_path("screen", S1, "edit"), EVA).await,
        200
    );
    // The author edits the prototype, and not the screen: the policy is the child's.
    assert_eq!(
        status_of(&app, &find_path("prototype", PT1, "edit"), DAN).await,
        200
    );
    assert_eq!(
        status_of(&app, &find_path("screen", S1, "edit"), DAN).await,
        403
    );
    // Nobody with no role on the root sees a child.
    assert_eq!(
        status_of(&app, &find_path("screen", S1, "view"), NOB).await,
        404
    );
}

#[rwfw_macros::test(app = app)]
async fn the_lists_have_what_each_user_may_see(app: TestApp) {
    let ids = |ids: &[Uuid]| {
        let mut ids: Vec<String> = ids.iter().map(|id| id.simple().to_string()).collect();
        ids.sort();
        json!(ids)
    };
    let list = |kind: &str, action: &str, user: Option<Uuid>| {
        let (app, path) = (&app, format!("/ac/list/{kind}/{action}"));
        async move { get_as(app, &path, user).await.1 }
    };
    assert_eq!(list("project", "view", Some(ANA)).await, ids(&[P1, P2]));
    assert_eq!(list("project", "view", Some(EVA)).await, ids(&[P1, P3]));
    assert_eq!(list("project", "view", Some(DAN)).await, ids(&[P1]));
    assert_eq!(list("project", "view", Some(FOX)).await, ids(&[]));
    assert_eq!(list("project", "view", None).await, ids(&[]));
    // The `refine_sql` leaves the archived project out of what can be published.
    assert_eq!(list("project", "publish", Some(ANA)).await, ids(&[P1]));
    // Children: through one and two levels, with their own policies.
    assert_eq!(list("prototype", "view", Some(BEN)).await, ids(&[PT1, PT2]));
    assert_eq!(list("prototype", "view", Some(CAL)).await, ids(&[]));
    assert_eq!(list("prototype", "edit", Some(ANA)).await, ids(&[PT1]));
    assert_eq!(list("screen", "edit", Some(EVA)).await, ids(&[S1]));
    assert_eq!(list("screen", "edit", Some(DAN)).await, ids(&[]));
    // The admin sees every project of the tenant, and no prototype.
    let admin = app
        .get("/ac/list/project/view")
        .accept_json()
        .header("x-tenant", &T1.to_string())
        .header("x-test-user", &ADM.to_string())
        .header("x-test-admin", "1")
        .send()
        .await
        .json_value();
    for project in [P1, P2, P3] {
        assert!(
            admin
                .as_array()
                .unwrap()
                .contains(&json!(project.simple().to_string()))
        );
    }
}

#[rwfw_macros::test(app = app)]
async fn can_many_is_the_roles_for_a_batch_of_ids(app: TestApp) {
    let many = |kind: &str, action: &str, user| {
        let (app, path) = (&app, format!("/ac/many/{kind}/{action}"));
        async move { get_as(app, &path, Some(user)).await.1 }
    };
    let ids = |ids: &[Uuid]| {
        let mut ids: Vec<String> = ids.iter().map(|id| id.simple().to_string()).collect();
        ids.sort();
        json!(ids)
    };
    // Without the `refine`, which needs the rows: the archived P2 is there for `publish`.
    assert_eq!(many("project", "publish", ANA).await, ids(&[P1, P2]));
    assert_eq!(many("prototype", "view", CAL).await, ids(&[]));
    assert_eq!(many("screen", "edit", EVA).await, ids(&[S1]));
    assert_eq!(many("project", "view", NOB).await, ids(&[]));
}

#[rwfw_macros::test(app = app)]
async fn the_filter_agrees_with_the_check_for_every_user_and_action(app: TestApp) {
    let plan: [(&str, &[&str]); 3] = [
        ("project", &["view", "comment", "publish", "manage"]),
        ("prototype", &["view", "edit"]),
        ("screen", &["view", "edit"]),
    ];
    for user in USERS {
        for (kind, actions) in plan {
            for action in actions {
                let path = format!("/ac/agree/{kind}/{action}");
                let (status, body) = get_as(&app, &path, Some(user)).await;
                assert_eq!(status, 200, "{user} {path}: {body}");
                assert_eq!(body, json!([]), "{user} {path}");
            }
        }
    }
    // The admin and the anonymous too.
    let (_, body) = get_as(&app, "/ac/agree/project/view", None).await;
    assert_eq!(body, json!([]));
    let admin = app
        .get("/ac/agree/project/view")
        .accept_json()
        .header("x-tenant", &T1.to_string())
        .header("x-test-user", &ADM.to_string())
        .header("x-test-admin", "1")
        .send()
        .await
        .json_value();
    assert_eq!(admin, json!([]));
}

// --- the framework's table ------------------------------------------------------------------------------------------------------

/// A POST with no tenant in the scope: the creator of a resource that has its own.
async fn post_json(app: &TestApp, path: &str) -> (StatusCode, Value) {
    let response = app
        .post(path)
        .accept_json()
        .header("x-test-user", &ANA.to_string())
        .send()
        .await;
    (response.status(), response.json_value())
}

#[rwfw_macros::test(app = app)]
async fn the_framework_table_isolates_the_same_id_in_two_tenants(app: TestApp) {
    let (a, b) = (T1.to_string(), T2.to_string());
    // The creator has no tenant in the scope: the row is the resource's.
    let (status, granted) = post_json(&app, &format!("/ac/vault/{a}/7/grant/{ANA}/admin")).await;
    assert_eq!((status.as_u16(), granted), (200, json!(true)));
    let (_, again) = post_json(&app, &format!("/ac/vault/{a}/7/grant/{ANA}/admin")).await;
    assert_eq!(again, json!(false), "the same grant changes nothing");

    let has = |tenant: String, action: &'static str| {
        let (app, path) = (&app, format!("/ac/vault/{tenant}/7/{action}"));
        async move {
            app.get(&path)
                .accept_json()
                .header("x-test-user", &ANA.to_string())
                .send()
                .await
                .status()
                .as_u16()
        }
    };
    assert_eq!(has(a.clone(), "manage").await, 200);
    assert_eq!(
        has(b.clone(), "manage").await,
        404,
        "another tenant has nothing"
    );
    assert_eq!(
        has("-".into(), "manage").await,
        404,
        "nor the absence of one"
    );

    // A role in the other tenant is the other tenant's.
    post_json(&app, &format!("/ac/vault/{b}/7/grant/{ANA}/member")).await;
    assert_eq!(has(b.clone(), "edit").await, 200);
    assert_eq!(has(b.clone(), "manage").await, 403);

    // Revoke says whether it changed, and takes the access with it.
    let (_, revoked) = post_json(&app, &format!("/ac/vault/{a}/7/revoke/{ANA}/admin")).await;
    assert_eq!(revoked, json!(true));
    let (_, revoked) = post_json(&app, &format!("/ac/vault/{a}/7/revoke/{ANA}/admin")).await;
    assert_eq!(revoked, json!(false));
    assert_eq!(has(a.clone(), "manage").await, 404);
    assert_eq!(
        has(b.clone(), "edit").await,
        200,
        "the other tenant keeps its own"
    );
}

#[rwfw_macros::test(app = app)]
async fn forget_takes_every_role_of_a_deleted_resource(app: TestApp) {
    let a = T1.to_string();
    post_json(&app, &format!("/ac/vault/{a}/8/grant/{ANA}/admin")).await;
    post_json(&app, &format!("/ac/vault/{a}/8/grant/{BEN}/member")).await;
    let (_, removed) = post_json(&app, &format!("/ac/vault/{a}/8/forget")).await;
    assert_eq!(removed, json!(2));
    let (status, _) = get_as(&app, &format!("/ac/vault/{a}/8/view"), Some(ANA)).await;
    assert_eq!(status, 404);
}

#[rwfw_macros::test(app = app)]
async fn an_integer_id_in_the_framework_table_filters_like_it_checks(app: TestApp) {
    let a = T1.to_string();
    post_json(&app, &format!("/ac/vault/{a}/1/grant/{ANA}/admin")).await;
    post_json(&app, &format!("/ac/vault/{a}/2/grant/{BEN}/member")).await;
    let (_, list) = get_as(&app, "/ac/list/vault/manage", Some(ANA)).await;
    assert_eq!(list, json!(["1"]));
    let (_, list) = get_as(&app, "/ac/list/vault/view", Some(BEN)).await;
    assert_eq!(list, json!(["2"]));
    let (_, many) = get_as(&app, "/ac/many/vault/view", Some(ANA)).await;
    assert_eq!(many, json!(["1"]));
    for user in [ANA, BEN, NOB] {
        for action in ["view", "edit", "manage"] {
            let (_, body) = get_as(&app, &format!("/ac/agree/vault/{action}"), Some(user)).await;
            assert_eq!(body, json!([]), "{user} {action}");
        }
    }
}

// --- the cache ----------------------------------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_roles_of_a_root_are_read_once_per_request(app: TestApp) {
    let (_, reads) = get_as(&app, "/ac/cache", Some(ANA)).await;
    // Three checks: one read. `fresh` reads again and does not fill the cache; a change clears it.
    assert_eq!(reads, json!([1, 1, 1, 2, 2, 3]));

    let (_, reads) = get_as(&app, "/ac/cache-child", Some(ANA)).await;
    assert_eq!(reads["roles"], 1, "{reads}");
    assert_eq!(reads["climbs"], 3, "{reads}");
}

#[rwfw_macros::test(app = app)]
async fn a_write_with_fresh_clears_the_cache_of_the_request(app: TestApp) {
    let (_, can) = post_json(&app, "/ac/cache-fresh").await;
    assert_eq!(can, json!([true, false]));
}

/// Who the `POST` of `path` told to check again.
async fn told_by(app: &TestApp, path: &str) -> Vec<String> {
    let bus = app.bus().await;
    let (status, _) = post_json(app, path).await;
    assert_eq!(status, 200);
    bus.settle().await;
    let mut told: Vec<String> = bus
        .delivered()
        .iter()
        .filter(|message| message.channel() == rwfw_core::streams::RECHECK)
        .map(|message| message.id().to_string())
        .collect();
    told.sort();
    told
}

#[rwfw_macros::test(app = app)]
async fn a_change_of_a_group_tells_its_members_and_no_one_else(app: TestApp) {
    let told = told_by(&app, "/ac/group-changed").await;
    assert_eq!(told, [DAN.to_string(), IAN.to_string()]);
}

/// The group's id as text, in a column that keeps UUIDs: no one matches, so everyone checks.
#[rwfw_macros::test(app = app)]
async fn a_change_of_a_group_no_table_can_find_tells_everyone(app: TestApp) {
    assert_eq!(told_by(&app, "/ac/group-text-changed").await, ["*"]);
}

/// Nobody left to name: those who were in the group still have pages open.
#[rwfw_macros::test(app = app)]
async fn a_change_of_a_group_that_lost_everyone_tells_everyone(app: TestApp) {
    assert_eq!(told_by(&app, "/ac/group-emptied").await, ["*"]);
}

#[rwfw_macros::test(app = app)]
async fn an_integer_id_is_read_from_a_column_of_any_width(app: TestApp) {
    let row = sql!(
        "SELECT CAST(7 AS SMALLINT) AS small, CAST(7 AS INTEGER) AS medium, \
         CAST(7 AS BIGINT) AS large, CAST(NULL AS INTEGER) AS absent, \
         CAST(5000000000 AS BIGINT) AS huge"
    )
    .optional(app.db())
    .await
    .unwrap()
    .unwrap();
    for column in ["small", "medium", "large"] {
        assert_eq!(<i64 as AuthzId>::read(&row, column).unwrap(), 7, "{column}");
        assert_eq!(<i32 as AuthzId>::read(&row, column).unwrap(), 7, "{column}");
    }
    assert_eq!(<i64 as AuthzId>::read_opt(&row, "absent").unwrap(), None);
    assert!(<i64 as AuthzId>::read(&row, "absent").is_err());
    let error = <i32 as AuthzId>::read(&row, "huge").unwrap_err();
    assert!(error.to_string().contains("not an i32"), "{error}");
}

#[rwfw_macros::test(app = app)]
async fn the_command_lists_people_groups_and_what_is_inherited(app: TestApp) {
    let p1 = P1.to_string();
    let line = ["authz:roles", "project", p1.as_str()];
    let out = rwfw_core::authz::run_for_test(app.state(), &line)
        .await
        .unwrap();
    // The group's id as text, whatever the column holds it in.
    assert!(out.contains(&format!("group {}", G1.simple())), "{out}");
    assert!(out.contains(&BEN.to_string()), "{out}");
    assert!(
        out.contains(&format!("org {} (owner)", O1.simple())),
        "{out}"
    );
    // Removed and expired rows do not count.
    assert!(!out.contains(&FOX.to_string()), "{out}");
    assert!(!out.contains(&GIL.to_string()), "{out}");
}

#[rwfw_macros::test(app = app)]
async fn the_roles_of_many_children_climb_in_one_query(app: TestApp) {
    let (_, one) = get_as(&app, &format!("/ac/roles/{P1}"), Some(ANA)).await;
    let (_, body) = get_as(&app, "/ac/roles-many-child", Some(ANA)).await;
    // The prototypes and the screen have the roles of the project 1; the absent row has none.
    assert_ne!(one, json!([]), "{one}");
    assert_eq!(body["prototypes"], json!([one, one, []]), "{body}");
    assert_eq!(body["screen"], one, "{body}");
    // Climbs, then reads of roles: one of each, then the cache, then the climb of the screen.
    assert_eq!(body["first"], json!([1, 1]), "{body}");
    assert_eq!(body["again"], json!([1, 1]), "{body}");
    assert_eq!(body["screens"], json!([2, 1]), "{body}");
}

#[rwfw_macros::test(app = app)]
async fn a_grant_clears_the_cache_of_the_request(app: TestApp) {
    // Two requests: the cache is the request's, so a role given in between shows in the next.
    let a = T1.to_string();
    let path = format!("/ac/vault/{a}/9/manage");
    assert_eq!(status_of(&app, &path, ANA).await, 404);
    post_json(&app, &format!("/ac/vault/{a}/9/grant/{ANA}/admin")).await;
    assert_eq!(status_of(&app, &path, ANA).await, 200);
}

// --- Postgres: row-level security ------------------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_policies_of_the_apps_table_hold_under_the_filter(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    // P4 is T2's: with the tenant T1 the row is not there, whoever has a role on it.
    assert_eq!(
        status_of(&app, &find_path("project", P4, "view"), ZED).await,
        404
    );
    let (_, list) = get_as(&app, "/ac/list/project/view", Some(ZED)).await;
    assert_eq!(list, json!([]));
    // And the filter agrees with the check under the policy.
    let (_, body) = get_as(&app, "/ac/agree/project/view", Some(ZED)).await;
    assert_eq!(body, json!([]));
}

#[rwfw_macros::test(app = app)]
async fn the_index_check_warns_of_a_table_without_one(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let warnings = rwfw_core::authz::index_warnings(app.state()).await.unwrap();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("ac_loose_roles")),
        "{warnings:?}"
    );
    assert!(
        !warnings
            .iter()
            .any(|warning| warning.contains("ac_project_roles")),
        "{warnings:?}"
    );
}

// --- SQLite: the transaction of the handler ------------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_check_inside_a_transaction_of_the_handler_does_not_wait_for_the_pool(app: TestApp) {
    if postgres(&app) {
        return;
    }
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        app.get(&format!("/ac/txn/{P1}"))
            .accept_json()
            .header("x-tenant", &T1.to_string())
            .header("x-test-user", &ANA.to_string())
            .send(),
    )
    .await
    .expect("the check used another connection and waited for the write lock");
    assert_eq!(response.json_value(), json!({ "can": true }));
}

// --- the boot --------------------------------------------------------------------------------------------------------------------------------------------

async fn boots_with(memberships: rwfw_core::authz::TableMemberships) -> anyhow::Result<TestApp> {
    builder()
        .try_boot(
            async move |config| {
                RwfwApp::new(config)
                    .module(Box::new(Ac))
                    .resource::<Project>(memberships)
                    .build()
                    .await
            },
            run_migrations,
        )
        .await
}

fn base() -> rwfw_core::authz::TableMemberships {
    Memberships::table("ac_project_roles")
        .resource("project_id")
        .user("user_id")
        .role("role")
}

async fn refusal(memberships: rwfw_core::authz::TableMemberships) -> String {
    match boots_with(memberships).await {
        Ok(_) => panic!("the boot should have refused"),
        Err(error) => format!("{error:#}"),
    }
}

#[rwfw_macros::test]
async fn the_boot_refuses_a_table_that_is_not_there() {
    let problem = refusal(
        Memberships::table("ac_nothing")
            .resource("project_id")
            .user("user_id")
            .role("role"),
    )
    .await;
    assert!(
        problem.contains("ac_nothing") && problem.contains("does not exist"),
        "{problem}"
    );
    assert!(problem.contains("Project"), "{problem}");
}

#[rwfw_macros::test]
async fn the_boot_refuses_a_column_that_is_not_there() {
    let problem = refusal(base().role("papel")).await;
    assert!(
        problem.contains("ac_project_roles") && problem.contains("papel"),
        "{problem}"
    );
}

#[rwfw_macros::test]
async fn the_boot_refuses_a_column_of_the_wrong_type() {
    // `seq` is an integer: the user is a uuid.
    let problem = refusal(base().user("seq")).await;
    assert!(
        problem.contains("seq") && problem.contains(".user"),
        "{problem}"
    );
}

#[rwfw_macros::test]
async fn the_boot_refuses_a_group_table_that_is_not_there() {
    let problem = refusal(base().groups(
        "group_id",
        Memberships::groups("ac_nobody", "group_id", "user_id"),
    ))
    .await;
    assert!(problem.contains("ac_nobody"), "{problem}");
}
