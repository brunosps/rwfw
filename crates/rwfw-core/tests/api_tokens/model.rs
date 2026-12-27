//! The app of these tests: a project (roles in the framework's table) with its versions, a tenant
//! when the app has one, and a workspace whose rules are the app's own ([`Kind`]).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rwfw_core::api_tokens::{
    self, ApiToken, ApiTokensNeedReview, Created, Kind, NewToken, OwnerCheck, Rotate, Target,
    Tokens,
};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::CurrentUser;
use rwfw_core::authz::{
    self, Authz, Denied, Guests, Load, Memberships, Named, Parent, Policy, Resource, Who,
};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::events::EventContext;
use rwfw_core::limits::{self, By};
use rwfw_core::listener;
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{self, ScopedDb};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::storage::{DirectUpload, TicketRequest, UploadTicket};
use rwfw_core::streams::{ChannelName, Data, Socket};
use rwfw_core::testing::{TestApp, TestAppBuilder};
use rwfw_macros::input;
use sea_orm::ConnectionTrait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;
use validator::Validate;

/// The runtime role of the Postgres run, which the policies keep to their tenant.
pub const ROLE: &str = "rwfw_api_tokens_test_runtime";

// --- the project ---------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
pub enum ProjectRole {
    Manager,
    Author,
    Reviewer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum ProjectAction {
    View,
    Comment,
    Publish,
    Approve,
    ManageKeys,
    Invite,
}

#[derive(Clone, Debug)]
pub struct Project {
    pub id: i64,
    pub tenant: Option<String>,
    pub archived: bool,
    pub created_by: Option<Uuid>,
}

impl Resource for Project {
    const KIND: &'static str = "ak_project";
    const TABLE: &'static str = "ak_projects";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
    fn tenant(&self) -> Option<String> {
        self.tenant.clone()
    }
}

impl Policy for Project {
    type Root = Self;
    type Role = ProjectRole;
    type Action = ProjectAction;
    const VIEW: ProjectAction = ProjectAction::View;

    fn allows(role: ProjectRole, action: ProjectAction) -> bool {
        use ProjectAction::*;
        match action {
            View | Comment | Approve => true,
            Publish | ManageKeys => role != ProjectRole::Reviewer,
            Invite => role == ProjectRole::Manager,
        }
    }

    fn admin_passes(_: ProjectAction) -> bool {
        true
    }

    fn token_passes(action: ProjectAction) -> bool {
        use ProjectAction::*;
        matches!(action, View | Comment | Publish | Approve)
    }

    fn token_roles(creator: ProjectRole) -> &'static [ProjectRole] {
        match creator {
            ProjectRole::Manager => &[ProjectRole::Reviewer],
            _ => &[],
        }
    }

    fn refine(&self, who: &Who<ProjectRole>, action: ProjectAction) -> Result<(), Denied> {
        match action {
            ProjectAction::Publish if self.archived => {
                Err(Denied::conflict("archived", "It is archived."))
            }
            ProjectAction::Approve if who.is(self.created_by) => {
                Err(Denied::forbidden("own_project", "You made it."))
            }
            _ => Ok(()),
        }
    }

    fn refine_sql(
        who: &Who<ProjectRole>,
        action: ProjectAction,
        alias: &'static str,
    ) -> Option<Sql> {
        match action {
            ProjectAction::Publish => Some(sql!("NOT {alias:raw}.archived")),
            ProjectAction::Approve => who.user_id().map(|user| {
                sql!("{alias:raw}.created_by IS NULL OR {alias:raw}.created_by <> {user}")
            }),
            _ => None,
        }
    }
}

impl Load for Project {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Project>, AppError> {
        let row = sql!("SELECT tenant_id, archived, created_by FROM ak_projects WHERE id = {id}")
            .optional(db)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(Project {
            id,
            tenant: row.try_get("", "tenant_id")?,
            archived: rwfw_core::sql::get_bool(&row, "archived")?,
            created_by: row.try_get("", "created_by")?,
        }))
    }
}

// --- the version, a child --------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum VersionAction {
    View,
    Sign,
    Delete,
}

pub struct Version {
    id: i64,
    tenant: Option<String>,
}

impl Resource for Version {
    const KIND: &'static str = "ak_version";
    const TABLE: &'static str = "ak_versions";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
    fn tenant(&self) -> Option<String> {
        self.tenant.clone()
    }
}

impl Policy for Version {
    type Root = Project;
    type Role = ProjectRole;
    type Action = VersionAction;
    const VIEW: VersionAction = VersionAction::View;
    const PARENT: Option<Parent> = Some(Parent::of::<Project>("project_id"));

    /// Only the reviewer signs: what a manager does not cover, and only here.
    fn allows(role: ProjectRole, action: VersionAction) -> bool {
        match action {
            VersionAction::View => true,
            VersionAction::Sign => role == ProjectRole::Reviewer,
            VersionAction::Delete => role == ProjectRole::Manager,
        }
    }

    fn token_passes(action: VersionAction) -> bool {
        matches!(action, VersionAction::View | VersionAction::Sign)
    }
}

impl Load for Version {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Version>, AppError> {
        let row = sql!(
            "SELECT p.tenant_id FROM ak_versions v JOIN ak_projects p ON p.id = v.project_id \
              WHERE v.id = {id}"
        )
        .optional(db)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(Version {
            id,
            tenant: row.try_get("", "tenant_id")?,
        }))
    }
}

// --- the sketch, a child that says no tenant ------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum SketchAction {
    View,
}

/// A version seen by a type that leaves the tenant out, which `Resource::tenant` lets a child do.
pub struct Sketch {
    id: i64,
}

impl Resource for Sketch {
    const KIND: &'static str = "ak_sketch";
    const TABLE: &'static str = "ak_versions";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
}

impl Policy for Sketch {
    type Root = Project;
    type Role = ProjectRole;
    type Action = SketchAction;
    const VIEW: SketchAction = SketchAction::View;
    const PARENT: Option<Parent> = Some(Parent::of::<Project>("project_id"));

    fn allows(_: ProjectRole, _: SketchAction) -> bool {
        true
    }

    fn token_passes(_: SketchAction) -> bool {
        true
    }
}

impl Load for Sketch {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Sketch>, AppError> {
        let row = sql!("SELECT id FROM ak_versions WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|_| Sketch { id }))
    }
}

// --- the organization, for the tenant ----------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
pub enum OrgRole {
    Member,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum OrgAction {
    View,
}

pub struct Org {
    pub id: i64,
}

impl Resource for Org {
    const KIND: &'static str = "ak_org";
    const TABLE: &'static str = "ak_orgs";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
    fn tenant(&self) -> Option<String> {
        Some(self.id.to_string())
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

impl Load for Org {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Org>, AppError> {
        let row = sql!("SELECT id FROM ak_orgs WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|_| Org { id }))
    }
}

// --- the schema --------------------------------------------------------------------------------------

const POSTGRES: &str = "
CREATE TABLE auth_users (id UUID PRIMARY KEY, name VARCHAR(255) NOT NULL,
    email VARCHAR(255) NOT NULL UNIQUE, password_hash VARCHAR(255),
    created_at TIMESTAMPTZ NOT NULL, updated_at TIMESTAMPTZ NOT NULL,
    email_verified_at TIMESTAMPTZ,
    credentials_changed_at TIMESTAMPTZ, second_factor_at TIMESTAMPTZ, blocked_at TIMESTAMPTZ, blocked_by TEXT, blocked_reason TEXT);
CREATE TABLE auth_roles (id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name VARCHAR(255) NOT NULL UNIQUE, description TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW());
CREATE TABLE auth_user_roles (user_id UUID NOT NULL, role_id UUID NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), PRIMARY KEY (user_id, role_id));
CREATE TABLE auth_permissions (id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name VARCHAR(255) NOT NULL UNIQUE, description TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW());
CREATE TABLE auth_role_permissions (role_id UUID NOT NULL, permission_id UUID NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), PRIMARY KEY (role_id, permission_id));
CREATE TABLE auth_sessions (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), user_id UUID NOT NULL,
    token TEXT NOT NULL UNIQUE, expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), oidc_provider TEXT, id_token TEXT,
    auth_method TEXT, authenticated_at TIMESTAMPTZ, second_factor_at TIMESTAMPTZ,
    confirmed_at TIMESTAMPTZ);
CREATE TABLE ak_orgs (id BIGINT PRIMARY KEY);
CREATE TABLE ak_projects (id BIGINT PRIMARY KEY, tenant_id TEXT,
    archived BOOLEAN NOT NULL DEFAULT FALSE, created_by UUID);
CREATE TABLE ak_versions (id BIGINT PRIMARY KEY, project_id BIGINT NOT NULL);
CREATE TABLE ak_notes (id BIGSERIAL PRIMARY KEY, project_id BIGINT NOT NULL,
    token_id UUID REFERENCES rwfw_api_tokens (id), text TEXT NOT NULL);
CREATE TABLE ak_org_notes (id BIGSERIAL PRIMARY KEY, tenant_id TEXT NOT NULL,
    project_id BIGINT NOT NULL, token_id UUID REFERENCES rwfw_api_tokens (id),
    text TEXT NOT NULL);
CREATE TABLE ak_members (workspace UUID NOT NULL, user_id UUID NOT NULL, role TEXT NOT NULL);
CREATE TABLE ak_team_roles (project_id BIGINT NOT NULL, user_id UUID, team_id BIGINT,
    role TEXT NOT NULL);
CREATE TABLE ak_team_members (team_id BIGINT NOT NULL, user_id UUID NOT NULL);
SELECT rwfw_protect('ak_org_notes', 'tenant_id');
";

const SQLITE: &str = "
CREATE TABLE auth_users (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL,
    email TEXT NOT NULL UNIQUE, password_hash TEXT, created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL, email_verified_at TEXT,
    credentials_changed_at TEXT, second_factor_at TEXT, blocked_at TEXT, blocked_by TEXT, blocked_reason TEXT);
CREATE TABLE auth_roles (id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    name TEXT NOT NULL UNIQUE, description TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')));
CREATE TABLE auth_user_roles (user_id TEXT NOT NULL, role_id TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    PRIMARY KEY (user_id, role_id));
CREATE TABLE auth_permissions (id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    name TEXT NOT NULL UNIQUE, description TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')));
CREATE TABLE auth_role_permissions (role_id TEXT NOT NULL, permission_id TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    PRIMARY KEY (role_id, permission_id));
CREATE TABLE auth_sessions (id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    user_id TEXT NOT NULL, token TEXT NOT NULL UNIQUE, expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    oidc_provider TEXT, id_token TEXT, auth_method TEXT, authenticated_at TEXT,
    second_factor_at TEXT, confirmed_at TEXT);
CREATE TABLE ak_orgs (id INTEGER PRIMARY KEY);
CREATE TABLE ak_projects (id INTEGER PRIMARY KEY, tenant_id TEXT,
    archived BOOLEAN NOT NULL DEFAULT 0, created_by TEXT);
CREATE TABLE ak_versions (id INTEGER PRIMARY KEY, project_id INTEGER NOT NULL);
CREATE TABLE ak_notes (id INTEGER PRIMARY KEY, project_id INTEGER NOT NULL, token_id TEXT,
    text TEXT NOT NULL);
CREATE TABLE ak_org_notes (id INTEGER PRIMARY KEY, tenant_id TEXT NOT NULL,
    project_id INTEGER NOT NULL, token_id TEXT, text TEXT NOT NULL);
CREATE TABLE ak_members (workspace TEXT NOT NULL, user_id TEXT NOT NULL, role TEXT NOT NULL);
CREATE TABLE ak_team_roles (project_id INTEGER NOT NULL, user_id TEXT, team_id INTEGER,
    role TEXT NOT NULL);
CREATE TABLE ak_team_members (team_id INTEGER NOT NULL, user_id TEXT NOT NULL);
";

// --- the handlers ------------------------------------------------------------------------------------

/// Where a test stops a handler: it says it came, and waits.
#[derive(Default)]
pub struct Gate {
    pub entered: Notify,
    pub go: Notify,
}

impl Gate {
    async fn stop(&self) {
        self.entered.notify_one();
        self.go.notified().await;
    }
}

fn action_of<A: Named>(name: &str) -> Result<A, AppError> {
    A::from_name(name).ok_or_else(|| AppError::BadRequest(format!("no action {name}")))
}

/// `find` with the action of the path.
async fn on_project(
    authz: Authz,
    db: ScopedDb,
    Path((id, action)): Path<(i64, String)>,
) -> Result<Json<i64>, AppError> {
    authz.find::<Project>(&db, id, action_of(&action)?).await?;
    Ok(Json(id))
}

async fn on_version(
    authz: Authz,
    db: ScopedDb,
    Path((id, action)): Path<(i64, String)>,
) -> Result<Json<i64>, AppError> {
    authz.find::<Version>(&db, id, action_of(&action)?).await?;
    Ok(Json(id))
}

async fn on_sketch(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<Json<i64>, AppError> {
    authz.find::<Sketch>(&db, id, SketchAction::View).await?;
    Ok(Json(id))
}

async fn listed(
    authz: Authz,
    db: ScopedDb,
    Path(action): Path<String>,
) -> Result<Json<Vec<i64>>, AppError> {
    let condition = authz.filter::<Project>("t", action_of(&action)?);
    let mut ids = Vec::new();
    for row in sql!("SELECT t.id FROM ak_projects t WHERE {condition} ORDER BY t.id")
        .all(&db)
        .await?
    {
        ids.push(row.try_get::<i64>("", "id")?);
    }
    Ok(Json(ids))
}

/// The list on the pool, with no scope resolved before the `Authz`.
async fn listed_on_the_pool(
    authz: Authz,
    State(state): State<AppState>,
) -> Result<Json<Vec<i64>>, AppError> {
    let condition = authz.filter::<Project>("t", ProjectAction::View);
    let rows = sql!("SELECT t.id FROM ak_projects t WHERE {condition} ORDER BY t.id")
        .all(&state.db)
        .await?;
    let ids = rows.iter().map(|row| row.try_get::<i64>("", "id"));
    Ok(Json(ids.collect::<Result<_, _>>()?))
}

/// Who did it: what an app records.
async fn acted(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<Json<Value>, AppError> {
    let project = authz
        .find::<Project>(&db, id, ProjectAction::Publish)
        .await?;
    let actor = authz.actor(&db, &project, ProjectAction::Publish).await?;
    Ok(Json(json!({
        "user": actor.user_id(),
        "token": actor.token_id(),
        "signed_in": authz.principal().user_id(),
    })))
}

async fn write_note(
    db: &impl ConnectionTrait,
    project: &Project,
    token: Option<Uuid>,
    text: &str,
) -> Result<(), AppError> {
    let id = project.id;
    // The one of the organizations has row-level security.
    let note = match &project.tenant {
        Some(tenant) => sql!(
            "INSERT INTO ak_org_notes (tenant_id, project_id, token_id, text) \
             VALUES ({tenant}, {id}, {token}, {text})"
        ),
        None => {
            sql!("INSERT INTO ak_notes (project_id, token_id, text) VALUES ({id}, {token}, {text})")
        }
    };
    note.execute(db).await?;
    Ok(())
}

/// Writes, and waits at the gate before it answers: the commit comes after.
async fn slow(
    authz: Authz,
    token: Option<ApiToken>,
    db: ScopedDb,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<&'static str, AppError> {
    let project = authz
        .find::<Project>(&db, id, ProjectAction::Publish)
        .await?;
    write_note(&db, &project, token.map(|token| token.id()), "slow").await?;
    state.get::<Gate>()?.stop().await;
    Ok("written")
}

#[input(authorize = can_on(ProjectAction::Comment, Project, "id"))]
#[derive(Debug, Deserialize, Validate)]
struct Note {
    text: String,
}

async fn note(
    db: ScopedDb,
    token: Option<ApiToken>,
    Path(id): Path<i64>,
    input: Note,
) -> Result<&'static str, AppError> {
    let project = Project::load(&db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Not found".into()))?;
    write_note(&db, &project, token.map(|token| token.id()), &input.text).await?;
    Ok("noted")
}

#[input(authorize = anyone)]
#[derive(Debug, Deserialize, Validate)]
struct Anyone {
    #[allow(dead_code)]
    text: String,
}

#[input(authorize = authenticated)]
#[derive(Debug, Deserialize, Validate)]
struct Authenticated {
    #[allow(dead_code)]
    text: String,
}

#[input(authorize = can("ak.write"))]
#[derive(Debug, Deserialize, Validate)]
struct Permitted {
    #[allow(dead_code)]
    text: String,
}

async fn who(token: ApiToken) -> Json<Value> {
    token.skip("it says who it is");
    Json(json!({
        "id": token.id(),
        "name": token.name(),
        "owner": token.owner(),
        "role": token.role_name(),
        "kind": token.kind(),
        "tenant": token.tenant(),
        "resource": token.resource::<i64>().ok(),
        "workspace": token.resource::<Uuid>().ok(),
        "debug": format!("{token:?}"),
    }))
}

async fn maybe(token: Option<ApiToken>) -> Json<bool> {
    if let Some(token) = &token {
        token.skip("a public page");
    }
    Json(token.is_some())
}

/// The scope the app's queries run with, as Postgres sees it.
pub async fn seen_scope(token: ApiToken, db: ScopedDb) -> Result<Json<Value>, AppError> {
    token.skip("it only reads the scope");
    let scope = db.scope();
    Ok(Json(
        json!({ "tenant": scope.tenant_id(), "user": scope.user_id() }),
    ))
}

/// Asks what only a person does.
async fn gives(
    authz: Authz,
    db: ScopedDb,
    Path((id, what)): Path<(i64, String)>,
) -> Result<&'static str, AppError> {
    let project = authz.find::<Project>(&db, id, ProjectAction::View).await?;
    let someone = Uuid::from_u128(0xfe);
    match what.as_str() {
        "grant" => {
            authz
                .grant(&db, someone, &project, ProjectRole::Manager)
                .await?;
        }
        "revoke" => {
            authz
                .revoke(&db, someone, &project, ProjectRole::Manager)
                .await?;
        }
        "forget" => {
            authz.forget(&db, &project).await?;
        }
        "keys" => {
            authz.tokens(&db, &project, ProjectAction::View).await?;
        }
        _ => {
            authz.my_tokens(&db, &project).await?;
        }
    }
    Ok("given")
}

// --- the page that manages the keys --------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct Make {
    name: String,
    role: ProjectRole2,
    #[serde(default)]
    days: Option<u32>,
    #[serde(default)]
    personal: bool,
    /// Wait at the gate before asking.
    #[serde(default)]
    wait: bool,
    /// Wait at the gate after the token is made, with the request's transaction open.
    #[serde(default)]
    hold: bool,
    #[serde(default)]
    no_tenant: bool,
}

/// The role by its name.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
struct ProjectRole2(String);

fn made(new: Created) -> Json<Value> {
    Json(json!({
        "id": new.id,
        "value": new.secret.reveal(),
        "expires_at": new.expires_at,
    }))
}

async fn project_of(db: &ScopedDb, id: i64) -> Result<Project, AppError> {
    Project::load(db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Not found".into()))
}

async fn make(
    authz: Authz,
    db: ScopedDb,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(ask): Json<Make>,
) -> Result<Json<Value>, AppError> {
    let project = project_of(&db, id).await?;
    let role = ProjectRole::from_name(&ask.role.0)
        .ok_or_else(|| AppError::BadRequest("no such role".into()))?;
    let mut token = NewToken::new(ask.name, role);
    if let Some(days) = ask.days {
        token = token.days(days);
    }
    if ask.no_tenant {
        token = token.no_tenant();
    }
    let keys = if ask.personal {
        authz.my_tokens(&db, &project).await?
    } else {
        authz
            .tokens(&db, &project, ProjectAction::ManageKeys)
            .await?
    };
    if ask.wait {
        state.get::<Gate>()?.stop().await;
    }
    let new = keys.create(token).await?;
    if ask.hold {
        state.get::<Gate>()?.stop().await;
    }
    Ok(made(new))
}

async fn keys(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<Json<Value>, AppError> {
    let project = project_of(&db, id).await?;
    let keys = authz
        .tokens(&db, &project, ProjectAction::ManageKeys)
        .await?;
    let roles: Vec<_> = keys.roles().iter().map(|role| role.name()).collect();
    Ok(Json(
        json!({ "roles": roles, "tokens": keys.list().await? }),
    ))
}

async fn my_keys(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<Json<Value>, AppError> {
    let project = project_of(&db, id).await?;
    let keys = authz.my_tokens(&db, &project).await?;
    let roles: Vec<_> = keys.roles().iter().map(|role| role.name()).collect();
    Ok(Json(
        json!({ "roles": roles, "tokens": keys.list().await? }),
    ))
}

#[derive(Debug, Deserialize)]
struct Change {
    #[serde(default)]
    seen: String,
    #[serde(default)]
    overlap: Option<u32>,
    #[serde(default)]
    leaked: bool,
    #[serde(default)]
    personal: bool,
}

async fn change(
    authz: Authz,
    db: ScopedDb,
    Path((id, token, what)): Path<(i64, Uuid, String)>,
    Json(ask): Json<Change>,
) -> Result<Json<Value>, AppError> {
    let project = project_of(&db, id).await?;
    let keys = if ask.personal {
        authz.my_tokens(&db, &project).await?
    } else {
        authz
            .tokens(&db, &project, ProjectAction::ManageKeys)
            .await?
    };
    match what.as_str() {
        "rotate" => {
            let mut how = Rotate::seen(ask.seen);
            if let Some(hours) = ask.overlap {
                how = how.overlap(hours);
            }
            if ask.leaked {
                how = how.leaked();
            }
            Ok(made(keys.rotate(token, how).await?))
        }
        "revoke" => Ok(Json(json!(keys.revoke(token).await?))),
        _ => {
            keys.keep(token).await?;
            Ok(Json(json!("kept")))
        }
    }
}

async fn mine(
    State(state): State<AppState>,
    db: ScopedDb,
    user: CurrentUser,
) -> Result<Json<Value>, AppError> {
    let mine = api_tokens::mine(&state, &db, &user)?;
    Ok(Json(json!(mine.list().await?)))
}

async fn revoke_mine(
    State(state): State<AppState>,
    db: ScopedDb,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<bool>, AppError> {
    let mine = api_tokens::mine(&state, &db, &user)?;
    Ok(Json(mine.revoke(id).await?))
}

// --- the workspace, with the app's own rules -------------------------------------------------------------

pub fn workspace(id: Uuid) -> Target {
    Target::new("workspace", id)
}

/// Whether the owner still has the role: the app's table.
async fn owner_holds(check: OwnerCheck<'_>) -> Result<bool, AppError> {
    let workspace: Uuid = check.resource()?;
    let (user, role) = (check.user, check.role);
    Ok(sql!(
        "SELECT 1 AS holds FROM ak_members \
          WHERE workspace = {workspace} AND user_id = {user} AND role = {role}"
    )
    .optional(check.db)
    .await?
    .is_some())
}

async fn make_in_workspace(
    State(state): State<AppState>,
    db: ScopedDb,
    user: CurrentUser,
    Path((id, personal, role)): Path<(Uuid, bool, String)>,
) -> Result<Json<Value>, AppError> {
    let target = workspace(id);
    let token = NewToken::new("agent", role);
    let new = if personal {
        api_tokens::of_person(&state, &db, &user, &target)?
            .create(token)
            .await?
    } else {
        api_tokens::of_resource(&state, &db, &user, &target)?
            .create(token)
            .await?
    };
    Ok(made(new))
}

/// A handler that reads the token and applies the app's rule.
async fn in_workspace(token: ApiToken, Path(id): Path<Uuid>) -> Result<Json<Value>, AppError> {
    if token.kind() != "workspace" || token.resource::<Uuid>()? != id {
        return Err(AppError::NotFound("Not found".into()));
    }
    Ok(Json(
        json!({ "role": token.role_name(), "owner": token.owner() }),
    ))
}

/// The tools of an MCP server: each in a task of its own, with the token's database.
async fn tool(
    token: ApiToken,
    State(state): State<AppState>,
    Path(what): Path<String>,
) -> Result<Json<Value>, AppError> {
    token.skip("each tool checks its own");
    let worker = token.clone();
    let done = tokio::spawn(async move {
        worker
            .run(async |call| {
                let project = call
                    .authz()
                    .find::<Project>(call.db(), worker.resource()?, ProjectAction::Publish)
                    .await?;
                write_note(call.db(), &project, Some(worker.id()), "tool").await?;
                if what == "fails" {
                    return Err(AppError::public(StatusCode::CONFLICT, "tool_failed")
                        .message("The tool failed."));
                }
                if what == "waits" {
                    state.get::<Gate>()?.stop().await;
                }
                Ok(project.id)
            })
            .await
    });
    let id = done
        .await
        .map_err(|error| AppError::Internal(anyhow::anyhow!(error)))??;
    Ok(Json(json!({ "project": id })))
}

/// A tool in a request that already used its own database; `ended` ends that first.
async fn mixed(
    authz: Authz,
    token: ApiToken,
    db: ScopedDb,
    Path(what): Path<String>,
) -> Result<Json<i64>, AppError> {
    let id: i64 = token.resource()?;
    authz.find::<Project>(&db, id, ProjectAction::View).await?;
    if what == "ended" {
        db.commit().await?;
    }
    let found = token
        .run(async |call| {
            let project = call
                .authz()
                .find::<Project>(call.db(), id, ProjectAction::View)
                .await?;
            Ok(project.id)
        })
        .await?;
    Ok(Json(found))
}

/// A raw WebSocket of the app.
async fn raw_socket(authz: Authz, upgrade: axum::extract::WebSocketUpgrade) -> Response {
    authz.skip("anyone listens");
    upgrade.on_upgrade(|_| async {})
}

/// The framework's own, which close what they serve when a session ends and have none here.
async fn data(data: Data) -> Response {
    data.channels([ChannelName::unchecked("ak")])
        .no_recheck()
        .response()
}

async fn socket(socket: Socket) -> Response {
    socket
        .channels([ChannelName::unchecked("ak")])
        .no_recheck()
        .response()
}

/// A ticket for a file, and the end of its upload.
async fn upload(
    token: ApiToken,
    db: ScopedDb,
    State(state): State<AppState>,
    Json(request): Json<TicketRequest>,
) -> Result<Json<UploadTicket>, AppError> {
    token.skip("the ticket is its own");
    let upload = DirectUpload::new("notes", &request);
    Ok(Json(state.storage.direct_upload(db.scope(), upload).await?))
}

async fn uploaded(
    token: ApiToken,
    db: ScopedDb,
    State(state): State<AppState>,
    Json(ticket): Json<String>,
) -> Result<&'static str, AppError> {
    token.skip("the ticket is its own");
    // Dropped: nothing of the app keeps the file.
    let _ = state.storage.confirm(db.scope(), &ticket).await?;
    Ok("confirmed")
}

/// What the app was told to review.
pub type Told = Arc<Mutex<Vec<ApiTokensNeedReview>>>;

#[listener(name = "ak.review_tokens")]
async fn review_tokens(
    event: &ApiTokensNeedReview,
    ctx: &EventContext<'_>,
) -> Result<(), AppError> {
    let told = ctx.state().get::<Told>()?;
    told.lock().unwrap().push(event.clone());
    Ok(())
}

// --- the app -------------------------------------------------------------------------------------------

/// `x-test-user: <uuid>` signs the user in without a session.
async fn test_user(mut request: Request, next: Next) -> Response {
    let user = request
        .headers()
        .get("x-test-user")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uuid>().ok());
    if let Some(user) = user {
        let current = CurrentUser::new(user, "Test", "test@example.test");
        request.extensions_mut().insert(current);
    }
    next.run(request).await
}

pub struct Ak;

#[async_trait::async_trait]
impl Module for Ak {
    fn name(&self) -> &str {
        "ak"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612260301",
            "create_ak_tables",
            POSTGRES,
            SQLITE,
        )]
    }

    fn routes(&self) -> Router<AppState> {
        let marked = Router::new()
            .route(
                "/projects/{id}/{action}",
                get(on_project).delete(on_project).post(on_project),
            )
            .route("/versions/{id}/{action}", get(on_version))
            .route("/list/{action}", get(listed))
            .route("/pool-list", get(listed_on_the_pool))
            .route("/acted/{id}", get(acted))
            .route("/slow/{id}", post(slow))
            .route("/note/{id}", post(note))
            .route("/o/{org}/note/{id}", post(note_in))
            .route("/o/{org}/scope", get(seen_scope))
            .route("/scope", get(seen_scope))
            .route("/anyone", post(|_: Anyone| async { "ok" }))
            .route(
                "/anyone/said",
                post(|token: ApiToken, _: Anyone| async move {
                    token.skip("anyone may");
                    "ok"
                }),
            )
            .route("/authenticated", post(|_: Authenticated| async { "ok" }))
            .route("/permitted", post(|_: Permitted| async { "ok" }))
            .route("/who", get(who))
            .route("/maybe", get(maybe))
            .route("/person", get(|_: CurrentUser| async { "a person" }))
            .route("/forgets", get(|| async { "forgot" }))
            .route("/gives/{id}/{what}", post(gives))
            .route("/w/{id}", get(in_workspace))
            .route("/tool/{what}", post(tool))
            .route("/mixed/{what}", get(mixed))
            .route("/sketches/{id}", get(on_sketch))
            .route("/socket", get(raw_socket))
            .route("/live-data", get(data))
            .route("/live-socket", get(socket))
            .route("/upload", post(upload))
            .route("/uploaded", post(uploaded))
            .route(
                "/cookie",
                get(|token: ApiToken| async move {
                    token.skip("only a cookie");
                    ([("set-cookie", "left=1")], "ok")
                }),
            )
            .tokens();
        let both = Router::new()
            .route("/both/{id}/{action}", get(on_project))
            .tokens()
            .guests();
        let both = both.merge(
            Router::new()
                .route("/other/{id}/{action}", get(on_project))
                .guests()
                .tokens(),
        );
        let counted = Router::new()
            .route("/counted", get(who))
            .route_layer(limits::layer("ak.calls", By::User))
            .tokens();
        let plain = Router::new()
            .route("/plain/{id}/{action}", get(on_project).delete(on_project))
            .route("/plain-who", get(who))
            .route("/manage/{id}", get(keys).post(make))
            .route("/manage/{id}/{token}/{what}", post(change))
            .route("/my/{id}", get(my_keys))
            .route("/mine", get(mine))
            .route("/mine/{id}", post(revoke_mine))
            .route("/w/{id}/{personal}/{role}", post(make_in_workspace));
        marked
            .merge(both)
            .merge(counted)
            .merge(plain)
            .layer(axum::middleware::from_fn(test_user))
    }
}

/// The name the core looks for where `auth.email_confirmation` is on. mod-auth is not in these
/// tests.
struct Accounts;

impl Module for Accounts {
    fn name(&self) -> &str {
        "auth"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }
}

async fn note_in(
    db: ScopedDb,
    token: Option<ApiToken>,
    Path((_, id)): Path<(i64, i64)>,
    input: Note,
) -> Result<&'static str, AppError> {
    note(db, token, Path(id), input).await
}

pub fn declared(app: RwfwApp) -> RwfwApp {
    app.module(Box::new(Ak))
        .module(Box::new(Accounts))
        .resource::<Project>(Memberships::framework())
        .resource::<Version>(Memberships::root())
        .resource::<Sketch>(Memberships::root())
        .resource::<Org>(Memberships::framework())
        .api_tokens(Kind::new("workspace", &["agent", "reader"]).owner_holds(owner_holds))
        .api_tokens(Kind::new("machine", &["agent"]))
        .limits(|limits| {
            limits.rate("ak.calls", 2, Duration::from_secs(60));
        })
        .provide(Gate::default())
        .provide(Told::default())
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    declared(RwfwApp::new(config)).build().await
}

/// The same app with a tenant from the path.
async fn build_tenant(config: AppConfig) -> anyhow::Result<Router> {
    declared(RwfwApp::new(config))
        .scope(scope::from_path::<i64>("org").member::<Org>())
        .build()
        .await
}

pub async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Ak)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

pub fn builder() -> TestAppBuilder {
    TestApp::builder()
        .config("database.runtime_role", ROLE)
        .config("api_tokens.enabled", true)
        .config("api_tokens.prefix", "cs")
        .config("auth.guests", true)
}

pub async fn app() -> TestApp {
    app_of(builder()).await
}

pub async fn app_of(builder: TestAppBuilder) -> TestApp {
    let app = builder.boot(build, run_migrations).await;
    seed(&app, false).await;
    app
}

/// The projects have the organization 1 as their tenant, but for the project 3, of the 2.
pub async fn tenant_app() -> TestApp {
    let app = builder().boot(build_tenant, run_migrations).await;
    seed(&app, true).await;
    app
}

// --- the data --------------------------------------------------------------------------------------------

pub async fn run(app: &TestApp, query: Sql) {
    query.execute(app.db()).await.unwrap();
}

/// The projects 1 and 2, the archived 3, and the version `10 + n` of each.
pub async fn seed(app: &TestApp, tenants: bool) {
    for id in [1_i64, 2, 3] {
        let project = project(id, tenants);
        let (tenant, archived) = (project.tenant, project.archived);
        run(
            app,
            sql!("INSERT INTO ak_projects (id, tenant_id, archived) VALUES ({id}, {tenant}, {archived})"),
        )
        .await;
        let version = 10 + id;
        run(
            app,
            sql!("INSERT INTO ak_versions (id, project_id) VALUES ({version}, {id})"),
        )
        .await;
    }
    for id in [1_i64, 2] {
        run(app, sql!("INSERT INTO ak_orgs (id) VALUES ({id})")).await;
    }
}

pub fn project(id: i64, tenants: bool) -> Project {
    let tenant = if id == 3 { "2" } else { "1" };
    Project {
        id,
        tenant: tenants.then(|| tenant.to_string()),
        archived: id == 3,
        created_by: None,
    }
}

/// A live token of the project 1 straight in the table, with no rule asked nor `api_tokens` on.
pub async fn raw_token(app: &TestApp, id: Uuid, role: &str) {
    let now = Sql::now();
    let expires_at = Sql::time(app.clock().now() + chrono::Duration::days(30));
    let hash = format!("the hash of {id}");
    run(
        app,
        sql!(
            "INSERT INTO rwfw_api_tokens (id, resource_kind, resource_id, role, name, \
                    created_at, expires_at, token_hash, hint, secret_at) \
             VALUES ({id}, 'ak_project', '1', {role}, 'agent', {now}, {expires_at}, \
                     {hash}, 'cs_abcd', {now})"
        ),
    )
    .await;
}

/// How many tokens were not revoked.
pub async fn unrevoked(app: &TestApp) -> i64 {
    sql!("SELECT COUNT(*) AS n FROM rwfw_api_tokens WHERE revoked_at IS NULL")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "n")
        .unwrap()
}

/// The notes the app has, whoever wrote them.
pub async fn notes(app: &TestApp) -> i64 {
    sql!("SELECT (SELECT COUNT(*) FROM ak_notes) + (SELECT COUNT(*) FROM ak_org_notes) AS n")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "n")
        .unwrap()
}
