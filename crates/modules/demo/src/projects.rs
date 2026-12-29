//! `/demo/projects`, the dogfood of R33's authorization by resource (`docs/AUTH.md`): the roles
//! on an organization, a project and its prototypes.
//!
//! - A project's members are people and groups; the organization's owner is its manager.
//! - A developer of a project does not see its prototypes, the drafts: a 404.
//! - An archived project takes no action but `view`, nor do its prototypes take an edit.
//! - The list comes from `filter`, and each button and reason from `access`.
//!
//! The routes are under `.verify_authorized()`. "Create sample data" gives whoever asks a role
//! of each kind.
//!
//! With `auth.guests` on, a manager invites an email as a viewer of one project (R34). The project
//! and its guests are under `.guests()`: a guest sees the page without the manager's buttons.

use axum::Router;
use axum::extract::{Path, State};
use axum::response::{Redirect, Response};
use axum::routing::{get, post};
use mod_auth::config::AuthConfig;
use mod_auth::guests::{self, GuestInvite};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::{Confirmed, CurrentUser};
use rwfw_core::authz::{
    self, Access, Authz, Change, Denied, Guests, Load, Memberships, Named, Parent, Policy,
    Resource, VerifyAuthorized, Who,
};
use rwfw_core::error::AppError;
use rwfw_core::i18n;
use rwfw_core::routes::declare;
use rwfw_core::scope::ScopedDb;
use rwfw_core::sql::{Sql, get_bool, sql};
use rwfw_core::view::View;
use rwfw_macros::route;
use sea_orm::{ConnectionTrait, QueryResult, TransactionTrait};
use serde::Serialize;
use uuid::Uuid;
use validator::Validate;

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
pub enum OrgRole {
    Owner,
    Member,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum OrgAction {
    View,
    /// The sign-in of its people (`/demo/orgs`).
    Manage,
}

/// An organization: its owner's role is inherited by its projects.
pub struct Org {
    pub id: i64,
}

impl Resource for Org {
    const KIND: &'static str = "demo_org";
    const TABLE: &'static str = "demo_orgs";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
}

impl Policy for Org {
    type Root = Self;
    type Role = OrgRole;
    type Action = OrgAction;
    const VIEW: OrgAction = OrgAction::View;
    fn allows(role: OrgRole, action: OrgAction) -> bool {
        action == OrgAction::View || role == OrgRole::Owner
    }
}

impl Load for Org {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Org>, AppError> {
        let row = sql!("SELECT id FROM demo_orgs WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|_| Org { id }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
pub enum ProjectRole {
    Manager,
    Author,
    Developer,
    Viewer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum ProjectAction {
    View,
    Comment,
    Publish,
    Manage,
    /// The API keys. Apart from `Manage`, which an archived project refuses: a key of one still
    /// has to be revoked.
    Keys,
}

#[derive(Debug, Serialize)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub archived: bool,
    pub releases: i64,
}

impl Project {
    fn read(row: &QueryResult) -> Result<Self, sea_orm::DbErr> {
        Ok(Project {
            id: row.try_get("", "id")?,
            name: row.try_get("", "name")?,
            archived: get_bool(row, "archived")?,
            releases: row.try_get("", "releases")?,
        })
    }
}

impl Resource for Project {
    const KIND: &'static str = "demo_project";
    const TABLE: &'static str = "demo_projects";
    type Id = i64;
    fn id(&self) -> i64 {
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
            Manage | Keys => role == Manager,
        }
    }

    /// An API token never manages: who gets in (guests, the tokens themselves) and the archive
    /// stay with a person signed in.
    fn token_passes(action: ProjectAction) -> bool {
        use ProjectAction::*;
        matches!(action, View | Comment | Publish)
    }

    fn refine(&self, _: &Who<ProjectRole>, action: ProjectAction) -> Result<(), Denied> {
        if self.archived && !matches!(action, ProjectAction::View | ProjectAction::Keys) {
            return Err(archived());
        }
        Ok(())
    }

    fn refine_sql(_: &Who<ProjectRole>, action: ProjectAction, alias: &'static str) -> Option<Sql> {
        (!matches!(action, ProjectAction::View | ProjectAction::Keys))
            .then(|| sql!("NOT {alias:raw}.archived"))
    }
}

impl Load for Project {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Project>, AppError> {
        let row = sql!("SELECT id, name, archived, releases FROM demo_projects WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|row| Project::read(&row)).transpose()?)
    }
}

fn archived() -> Denied {
    let key = i18n::key!("demo.projects.is_archived");
    // A `refine` runs in jobs, commands and socket calls too, where nobody chose a language.
    let text = i18n::current().map_or_else(|| "The project is archived.".into(), |l| l.t(key));
    Denied::conflict("project_archived", text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum PrototypeAction {
    View,
    Edit,
}

/// A draft of a project: its roles are the project's, with a matrix of its own.
#[derive(Debug, Serialize)]
pub struct Prototype {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub revision: i64,
    /// Whether its project is archived, which `refine` cannot read by itself.
    pub archived: bool,
}

impl Prototype {
    fn read(row: &QueryResult) -> Result<Self, sea_orm::DbErr> {
        Ok(Prototype {
            id: row.try_get("", "id")?,
            project_id: row.try_get("", "project_id")?,
            title: row.try_get("", "title")?,
            revision: row.try_get("", "revision")?,
            archived: get_bool(row, "archived")?,
        })
    }
}

impl Resource for Prototype {
    const KIND: &'static str = "demo_prototype";
    const TABLE: &'static str = "demo_prototypes";
    type Id = i64;
    fn id(&self) -> i64 {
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

    fn token_passes(action: PrototypeAction) -> bool {
        action == PrototypeAction::View
    }

    fn refine(&self, _: &Who<ProjectRole>, action: PrototypeAction) -> Result<(), Denied> {
        if self.archived && action == PrototypeAction::Edit {
            return Err(archived());
        }
        Ok(())
    }

    fn refine_sql(
        _: &Who<ProjectRole>,
        action: PrototypeAction,
        alias: &'static str,
    ) -> Option<Sql> {
        (action == PrototypeAction::Edit).then(|| {
            sql!("{alias:raw}.project_id IN (SELECT id FROM demo_projects WHERE NOT archived)")
        })
    }
}

impl Load for Prototype {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Prototype>, AppError> {
        let row = sql!(
            "SELECT d.id, d.project_id, d.title, d.revision, p.archived FROM demo_prototypes d \
             JOIN demo_projects p ON p.id = d.project_id WHERE d.id = {id}"
        )
        .optional(db)
        .await?;
        Ok(row.map(|row| Prototype::read(&row)).transpose()?)
    }
}

/// The declarations, for the app's `build_app`: a module cannot register them by itself.
pub fn resources(app: RwfwApp) -> RwfwApp {
    app.resource::<Org>(
        Memberships::table("demo_org_members")
            .resource("org_id")
            .user("user_id")
            .role("role"),
    )
    .resource::<Project>(
        Memberships::table("demo_project_members")
            .resource("project_id")
            .user("user_id")
            .role("role")
            .groups(
                "group_id",
                Memberships::groups("demo_group_members", "group_id", "user_id"),
            )
            .inherit::<Org, _>("org_id", |role| {
                matches!(role, OrgRole::Owner).then_some(ProjectRole::Manager)
            }),
    )
    .resource::<Prototype>(Memberships::root())
}

/// The pages, mounted at `/demo`, each of which has to check something.
pub fn page_routes() -> Router<AppState> {
    // What a guest may reach: each handler checks the project.
    let shared = Router::new()
        .route(declare("/projects/{id}"), get(show))
        .route(
            declare("/projects/{id}/guests"),
            get(guest_list).post(invite),
        )
        .route(
            declare("/projects/{id}/guests/{grant}/revoke"),
            post(revoke_guest),
        )
        .guests()
        .verify_authorized();
    Router::new()
        .route(declare("/projects"), get(index))
        .route(declare("/projects/sample"), post(sample))
        .route(declare("/projects/{id}/publish"), post(publish))
        .route(declare("/projects/{id}/archive"), post(archive))
        .route(declare("/prototypes/{id}"), get(prototype))
        .route(declare("/prototypes/{id}/revise"), post(revise))
        .verify_authorized()
        .merge(shared)
}

/// A project of the list, with what its buttons show.
#[derive(Debug, Serialize)]
pub struct Listed {
    pub project: Project,
    pub access: Access,
}

/// The projects whoever asks may see, in two queries whatever their number: the list, filtered
/// in SQL, and the roles of all of them.
pub async fn board(authz: &Authz, db: &impl ConnectionTrait) -> Result<Vec<Listed>, AppError> {
    let visible = authz.filter::<Project>("p", ProjectAction::View);
    let rows = sql!(
        "SELECT p.id, p.name, p.archived, p.releases FROM demo_projects p \
         WHERE {visible} ORDER BY p.name, p.id"
    )
    .all(db)
    .await?;
    let projects = rows
        .iter()
        .map(Project::read)
        .collect::<Result<Vec<_>, _>>()?;
    let mut access = authz.access_many(db, &projects).await?;
    Ok(projects
        .into_iter()
        .map(|project| Listed {
            access: access.remove(&project.id).unwrap_or_default(),
            project,
        })
        .collect())
}

/// `GET /demo/projects`. A signed-in user: the filter of nobody lists nothing.
async fn index(
    _user: CurrentUser,
    authz: Authz,
    db: ScopedDb,
    v: View,
) -> Result<Response, AppError> {
    let rows = board(&authz, &db).await?;
    Ok(v.render("demo/projects/index", serde_json::json!({ "rows": rows })))
}

/// `GET /demo/projects/{id}`: absent and forbidden are the same 404.
async fn show(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
    v: View,
) -> Result<Response, AppError> {
    let project = authz.find::<Project>(&db, id, ProjectAction::View).await?;
    let access = authz.access(&db, &project).await?;
    let visible = authz.filter::<Prototype>("d", PrototypeAction::View);
    let prototypes = sql!(
        "SELECT d.id, d.project_id, d.title, d.revision, p.archived FROM demo_prototypes d \
         JOIN demo_projects p ON p.id = d.project_id \
         WHERE d.project_id = {id} AND {visible} ORDER BY d.id"
    )
    .all(&db)
    .await?
    .iter()
    .map(Prototype::read)
    .collect::<Result<Vec<_>, _>>()?;
    Ok(v.render(
        "demo/projects/show",
        serde_json::json!({
            "project": project,
            "access": access,
            "prototypes": prototypes,
            "guests_on": AuthConfig::from_state(&state).guests,
            "keys_on": crate::keys::enabled(&state),
        }),
    ))
}

fn guests_on(state: &AppState) -> Result<(), AppError> {
    if AuthConfig::from_state(state).guests {
        Ok(())
    } else {
        Err(AppError::NotFound("Not found".into()))
    }
}

/// `GET /demo/projects/{id}/guests`: who was invited, for the manager.
async fn guest_list(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
    v: View,
) -> Result<Response, AppError> {
    guests_on(&state)?;
    let project = authz
        .find::<Project>(&db, id, ProjectAction::Manage)
        .await?;
    let invited: Vec<_> = guests::list(&db, &project)
        .await?
        .into_iter()
        .map(|grant| serde_json::json!({ "id": grant.id, "email": grant.email }))
        .collect();
    Ok(v.render(
        "demo/projects/guests",
        serde_json::json!({ "project": project, "guests": invited }),
    ))
}

#[rwfw_macros::input(authorize = can_on(ProjectAction::Manage, Project, "id"))]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct InviteGuest {
    #[validate(email)]
    pub email: String,
}

/// `POST /demo/projects/{id}/guests`: a viewer of this project, for 30 days.
async fn invite(
    State(state): State<AppState>,
    user: CurrentUser,
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
    input: InviteGuest,
) -> Result<Redirect, AppError> {
    guests_on(&state)?;
    let project = authz
        .find::<Project>(&db, id, ProjectAction::Manage)
        .await?;
    let invite = GuestInvite::new(&project, ProjectRole::Viewer, input.email)
        .title(project.name.clone())
        .opens(route!("/demo/projects/{id}", id = id))
        .expires_at(rwfw_core::clock::now() + chrono::Days::new(30))
        .invited_by(user.id);
    let tx = db.begin().await?;
    guests::invite(&state, &tx, invite).await?;
    tx.commit().await?;
    Ok(Redirect::to(&route!("/demo/projects/{id}/guests", id = id)))
}

async fn revoke_guest(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path((id, grant)): Path<(i64, Uuid)>,
) -> Result<Redirect, AppError> {
    guests_on(&state)?;
    let project = authz
        .find::<Project>(&db, id, ProjectAction::Manage)
        .await?;
    let tx = db.begin().await?;
    // The grant in the URL has to be one of this project.
    if !guests::list(&tx, &project)
        .await?
        .iter()
        .any(|listed| listed.id == grant)
    {
        return Err(AppError::NotFound("Not found".into()));
    }
    guests::revoke(&tx, grant).await?;
    tx.commit().await?;
    Ok(Redirect::to(&route!("/demo/projects/{id}/guests", id = id)))
}

async fn publish(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<Redirect, AppError> {
    authz
        .find::<Project>(&db, id, ProjectAction::Publish)
        .await?;
    publish_release(&db, id).await?;
    Ok(Redirect::to(&route!("/demo/projects/{id}", id = id)))
}

/// One release more, for whoever was already checked: the count after it.
pub(crate) async fn publish_release(db: &impl ConnectionTrait, id: i64) -> Result<i64, AppError> {
    let row =
        sql!("UPDATE demo_projects SET releases = releases + 1 WHERE id = {id} RETURNING releases")
            .one(db)
            .await?;
    Ok(row.try_get("", "releases")?)
}

async fn archive(
    _: Confirmed,
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<Redirect, AppError> {
    authz
        .find::<Project>(&db, id, ProjectAction::Manage)
        .await?;
    let archived = true;
    sql!("UPDATE demo_projects SET archived = {archived} WHERE id = {id}")
        .execute(&db)
        .await?;
    Ok(Redirect::to(&route!("/demo/projects/{id}", id = id)))
}

/// `GET /demo/prototypes/{id}`: checked on the prototype, which climbs to its own project.
async fn prototype(
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
    v: View,
) -> Result<Response, AppError> {
    let prototype = authz
        .find::<Prototype>(&db, id, PrototypeAction::View)
        .await?;
    let access = authz.access(&db, &prototype).await?;
    Ok(v.render(
        "demo/projects/prototype",
        serde_json::json!({ "prototype": prototype, "access": access }),
    ))
}

async fn revise(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<Redirect, AppError> {
    authz
        .find::<Prototype>(&db, id, PrototypeAction::Edit)
        .await?;
    sql!("UPDATE demo_prototypes SET revision = revision + 1 WHERE id = {id}")
        .execute(&db)
        .await?;
    Ok(Redirect::to(&route!("/demo/prototypes/{id}", id = id)))
}

/// `POST /demo/projects/sample`: organizations and projects where the user has a role of each
/// kind, once for each user.
async fn sample(user: CurrentUser, authz: Authz, db: ScopedDb) -> Result<Redirect, AppError> {
    authz.skip("it writes the sample of whoever asks, and nothing of anybody else");
    let id = user.id;
    let tx = db.begin().await?;
    let has_one = sql!("SELECT 1 AS one FROM demo_org_members WHERE user_id = {id} LIMIT 1")
        .optional(&tx)
        .await?
        .is_some();
    if !has_one {
        write_sample(&tx, id).await?;
        // The app wrote its own tables: the open pages of the user check again.
        authz.changed(&tx, Change::User(id)).await?;
    }
    tx.commit().await?;
    Ok(Redirect::to(&route!("/demo/projects")))
}

async fn write_sample(db: &impl ConnectionTrait, user: Uuid) -> Result<(), AppError> {
    let owned = insert_org(db, "Your organization", user, OrgRole::Owner).await?;
    let other = insert_org(db, "Another organization", user, OrgRole::Member).await?;
    let name = "Writers";
    let group: i64 = sql!("INSERT INTO demo_groups (name) VALUES ({name}) RETURNING id")
        .one(db)
        .await?
        .try_get("", "id")?;
    sql!("INSERT INTO demo_group_members (group_id, user_id) VALUES ({group}, {user})")
        .execute(db)
        .await?;

    insert_project(db, owned, "Inherited from your organization", false).await?;
    let written = insert_project(db, other, "Author through a group", false).await?;
    let role = ProjectRole::Author.name();
    sql!(
        "INSERT INTO demo_project_members (project_id, group_id, role) \
         VALUES ({written}, {group}, {role})"
    )
    .execute(db)
    .await?;
    for (name, role, archived) in [
        ("Developer here", ProjectRole::Developer, false),
        ("Viewer here", ProjectRole::Viewer, false),
        ("Archived", ProjectRole::Manager, true),
    ] {
        let project = insert_project(db, other, name, archived).await?;
        let role = role.name();
        sql!(
            "INSERT INTO demo_project_members (project_id, user_id, role) \
             VALUES ({project}, {user}, {role})"
        )
        .execute(db)
        .await?;
    }
    // Not in the list: opening it by its URL is a 404.
    insert_project(db, other, "Not yours", false).await?;
    Ok(())
}

async fn insert_org(
    db: &impl ConnectionTrait,
    name: &str,
    user: Uuid,
    role: OrgRole,
) -> Result<i64, AppError> {
    let name = name.to_string();
    let org: i64 = sql!("INSERT INTO demo_orgs (name) VALUES ({name}) RETURNING id")
        .one(db)
        .await?
        .try_get("", "id")?;
    let role = role.name();
    sql!("INSERT INTO demo_org_members (org_id, user_id, role) VALUES ({org}, {user}, {role})")
        .execute(db)
        .await?;
    Ok(org)
}

/// A project with one prototype.
async fn insert_project(
    db: &impl ConnectionTrait,
    org: i64,
    name: &str,
    archived: bool,
) -> Result<i64, AppError> {
    let name = name.to_string();
    let project: i64 = sql!(
        "INSERT INTO demo_projects (org_id, name, archived) \
         VALUES ({org}, {name}, {archived}) RETURNING id"
    )
    .one(db)
    .await?
    .try_get("", "id")?;
    let title = "First sketch";
    sql!("INSERT INTO demo_prototypes (project_id, title) VALUES ({project}, {title})")
        .execute(db)
        .await?;
    Ok(project)
}
