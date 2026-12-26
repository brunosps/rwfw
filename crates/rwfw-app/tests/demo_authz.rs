//! R33's dogfood: `/demo/projects`, roles on an organization, a project and its prototypes.
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.
//!
//! This binary registers a module of its own (`probe`), which builds the list of the page over a
//! connection that counts its statements.

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::routing::get;
use axum::{Json, Router};
use mod_demo::projects::{Project, ProjectAction, Prototype, PrototypeAction, board};
use rwfw_core::app::AppState;
use rwfw_core::authz::Authz;
use rwfw_core::authz::testing::assert_filter_matches;
use rwfw_core::error::AppError;
use rwfw_core::module::{Module, ModuleRegistration};
use rwfw_core::scope::ScopedDb;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, UserFactory};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, ExecResult, QueryResult, Statement};
use serde_json::{Value, json};
use uuid::Uuid;

/// Counts the statements that go through a connection.
struct Counting<'a> {
    db: &'a ScopedDb,
    statements: AtomicUsize,
}

impl Counting<'_> {
    fn count(&self) {
        self.statements.fetch_add(1, Ordering::Relaxed);
    }
}

#[async_trait::async_trait]
impl ConnectionTrait for Counting<'_> {
    fn get_database_backend(&self) -> DatabaseBackend {
        self.db.get_database_backend()
    }

    async fn execute(&self, stmt: Statement) -> Result<ExecResult, DbErr> {
        self.count();
        self.db.execute(stmt).await
    }

    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        self.count();
        self.db.execute_unprepared(sql).await
    }

    async fn query_one(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr> {
        self.count();
        self.db.query_one(stmt).await
    }

    async fn query_all(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr> {
        self.count();
        self.db.query_all(stmt).await
    }
}

async fn count(authz: Authz, db: ScopedDb) -> Result<Json<Value>, AppError> {
    let counting = Counting {
        db: &db,
        statements: AtomicUsize::new(0),
    };
    let rows = board(&authz, &counting).await?;
    let publish = rows.iter().filter(|row| row.access.can["publish"]).count();
    Ok(Json(json!({
        "statements": counting.statements.load(Ordering::Relaxed),
        "role_reads": authz.queries(),
        "rows": rows.len(),
        "publish": publish,
    })))
}

struct Probe;

#[async_trait::async_trait]
impl Module for Probe {
    fn name(&self) -> &str {
        "probe"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new().route("/count", get(count))
    }
}

inventory::submit! {
    ModuleRegistration::new("probe", || Box::new(Probe))
}

struct Team {
    /// Owner of the organization 1, with no role of their own on its project 1.
    owner: Uuid,
    /// Author of the project 2 through the group 1.
    author: Uuid,
    /// Developer of the project 2: no prototype.
    developer: Uuid,
    /// Viewer of the projects 2 and 3.
    viewer: Uuid,
    /// Manager of the projects 2 and 3, a mere member of the organization 2.
    manager: Uuid,
    outsider: Uuid,
}

impl Team {
    fn all(&self) -> [Uuid; 6] {
        [
            self.owner,
            self.author,
            self.developer,
            self.viewer,
            self.manager,
            self.outsider,
        ]
    }
}

async fn run(app: &TestApp, query: Sql) {
    query.execute(app.db()).await.unwrap();
}

async fn user(app: &TestApp) -> Uuid {
    UserFactory::new().create(app).await.id
}

async fn project(app: &TestApp, id: i64, org: i64, name: &str, archived: bool) {
    let name = name.to_string();
    run(
        app,
        sql!(
            "INSERT INTO demo_projects (id, org_id, name, archived) \
             VALUES ({id}, {org}, {name}, {archived})"
        ),
    )
    .await;
}

async fn member(app: &TestApp, project: i64, user: Uuid, role: &str) {
    let role = role.to_string();
    run(
        app,
        sql!(
            "INSERT INTO demo_project_members (project_id, user_id, role) \
             VALUES ({project}, {user}, {role})"
        ),
    )
    .await;
}

async fn org_member(app: &TestApp, org: i64, user: Uuid, role: &str) {
    let role = role.to_string();
    run(
        app,
        sql!("INSERT INTO demo_org_members (org_id, user_id, role) VALUES ({org}, {user}, {role})"),
    )
    .await;
}

async fn seed(app: &TestApp) -> Team {
    let team = Team {
        owner: user(app).await,
        author: user(app).await,
        developer: user(app).await,
        viewer: user(app).await,
        manager: user(app).await,
        outsider: user(app).await,
    };
    run(
        app,
        sql!("INSERT INTO demo_orgs (id, name) VALUES (1, 'One'), (2, 'Two')"),
    )
    .await;
    org_member(app, 1, team.owner, "owner").await;
    org_member(app, 2, team.manager, "member").await;
    project(app, 1, 1, "Inherited", false).await;
    project(app, 2, 2, "Live", false).await;
    project(app, 3, 2, "Old", true).await;

    run(
        app,
        sql!("INSERT INTO demo_groups (id, name) VALUES (1, 'Writers')"),
    )
    .await;
    let author = team.author;
    run(
        app,
        sql!("INSERT INTO demo_group_members (group_id, user_id) VALUES (1, {author})"),
    )
    .await;
    run(
        app,
        sql!(
            "INSERT INTO demo_project_members (project_id, group_id, role) VALUES (2, 1, 'author')"
        ),
    )
    .await;
    member(app, 2, team.developer, "developer").await;
    member(app, 2, team.viewer, "viewer").await;
    member(app, 3, team.viewer, "viewer").await;
    member(app, 2, team.manager, "manager").await;
    member(app, 3, team.manager, "manager").await;
    run(
        app,
        sql!(
            "INSERT INTO demo_prototypes (id, project_id, title) \
             VALUES (1, 2, 'Live sketch'), (2, 3, 'Old sketch'), (3, 1, 'Inherited sketch')"
        ),
    )
    .await;
    team
}

#[rwfw_macros::test]
async fn each_role_is_shown_on_the_project_and_on_its_prototype(app: TestApp) {
    let team = seed(&app).await;
    for (user, project, role) in [
        (team.owner, 1, "manager"),
        (team.author, 2, "author"),
        (team.developer, 2, "developer"),
        (team.viewer, 2, "viewer"),
        (team.manager, 2, "manager"),
    ] {
        app.sign_in(user).await;
        app.get(&format!("/demo/projects/{project}"))
            .await
            .assert_ok()
            .assert_select_text("#roles", role);
    }
    app.sign_in(team.viewer).await;
    app.get("/demo/prototypes/1")
        .await
        .assert_ok()
        .assert_select_text("#roles", "viewer")
        .assert_select_text("#revise-why", "You do not have permission for this.")
        .assert_dont_select("#revise");
}

#[rwfw_macros::test]
async fn what_one_may_not_see_is_404_and_what_one_may_not_do_is_403(app: TestApp) {
    let team = seed(&app).await;
    app.sign_in(team.outsider).await;
    app.get("/demo/projects/2").await.assert_not_found();
    app.get("/demo/projects/999").await.assert_not_found();
    app.post("/demo/projects/2/publish")
        .await
        .assert_not_found();
    app.post("/demo/prototypes/1/revise")
        .await
        .assert_not_found();

    app.sign_in(team.viewer).await;
    app.get("/demo/projects/2")
        .await
        .assert_ok()
        .assert_select("#prototype-1")
        .assert_select_text("#publish-why", "You do not have permission for this.")
        .assert_dont_select("#publish")
        .assert_dont_select("#archive");
    app.post("/demo/projects/2/publish")
        .await
        .assert_forbidden();
    app.post("/demo/prototypes/1/revise")
        .await
        .assert_forbidden();

    // The developer sees the project and not its drafts.
    app.sign_in(team.developer).await;
    app.get("/demo/projects/2")
        .await
        .assert_ok()
        .assert_dont_select("#prototype-1");
    app.get("/demo/prototypes/1").await.assert_not_found();
    app.post("/demo/prototypes/1/revise")
        .await
        .assert_not_found();

    app.sign_in(team.author).await;
    app.post("/demo/projects/2/publish")
        .await
        .assert_redirect("/demo/projects/2");
    app.post("/demo/prototypes/1/revise")
        .await
        .assert_redirect("/demo/prototypes/1");
    app.assert_database_has("demo_projects", json!({ "id": 2, "releases": 1 }))
        .await;
    app.assert_database_has("demo_prototypes", json!({ "id": 1, "revision": 1 }))
        .await;
}

#[rwfw_macros::test]
async fn an_archived_project_takes_no_action_and_says_why(app: TestApp) {
    let team = seed(&app).await;
    app.sign_in(team.manager).await;
    app.get("/demo/projects/3")
        .await
        .assert_ok()
        .assert_select_text("#publish-why", "The project is archived.")
        .assert_select_text("#archive-why", "The project is archived.")
        .assert_dont_select("#publish");
    app.post("/demo/projects/3/publish")
        .await
        .assert_status(409);
    app.post("/demo/prototypes/2/revise")
        .await
        .assert_status(409);

    // Archiving the live one does the same from then on.
    app.post("/demo/projects/2/archive")
        .await
        .assert_redirect("/demo/projects/2");
    app.post("/demo/projects/2/publish")
        .await
        .assert_status(409);
    app.assert_database_has("demo_projects", json!({ "id": 3, "releases": 0 }))
        .await;
}

#[rwfw_macros::test]
async fn the_list_has_what_each_one_may_see(app: TestApp) {
    let team = seed(&app).await;
    for (user, seen) in [
        (team.owner, &[1_i64][..]),
        (team.author, &[2]),
        (team.developer, &[2]),
        (team.viewer, &[2, 3]),
        (team.manager, &[2, 3]),
        (team.outsider, &[]),
    ] {
        app.sign_in(user).await;
        let mut page = app.get("/demo/projects").await.assert_ok();
        for id in 1..=3 {
            let selector = format!("#project-{id}");
            page = if seen.contains(&id) {
                page.assert_select(&selector)
            } else {
                page.assert_dont_select(&selector)
            };
        }
    }
}

#[rwfw_macros::test]
async fn the_filter_agrees_with_find(app: TestApp) {
    let team = seed(&app).await;
    let users = team.all();
    for action in [
        ProjectAction::View,
        ProjectAction::Comment,
        ProjectAction::Publish,
        ProjectAction::Manage,
        ProjectAction::Keys,
    ] {
        assert_filter_matches::<Project>(&app, &users, action).await;
    }
    for action in [PrototypeAction::View, PrototypeAction::Edit] {
        assert_filter_matches::<Prototype>(&app, &users, action).await;
    }
}

#[rwfw_macros::test]
async fn the_list_and_its_buttons_take_the_same_queries_for_5_or_50_projects(app: TestApp) {
    let team = seed(&app).await;
    app.sign_in(team.manager).await;
    let ask = async || -> Value { app.get("/probe/count").await.assert_ok().json() };
    let few = ask().await;
    assert_eq!(few["rows"], 2, "{few}");

    for id in 100_i64..148 {
        project(&app, id, 2, &format!("Project {id}"), false).await;
        member(&app, id, team.manager, "manager").await;
    }
    let many = ask().await;
    assert_eq!(many["rows"], 50, "{many}");
    // Every live one has the button; the archived one does not.
    assert_eq!(many["publish"], 49, "{many}");
    // The list, and the roles of every project in one go.
    for answer in [&few, &many] {
        assert_eq!(answer["statements"], 2, "{answer}");
        assert_eq!(answer["role_reads"], 1, "{answer}");
    }
}

#[rwfw_macros::test]
async fn the_sample_gives_a_role_of_each_kind_once(app: TestApp) {
    let user = user(&app).await;
    app.sign_in(user).await;
    for _ in 0..2 {
        app.post("/demo/projects/sample")
            .await
            .assert_redirect("/demo/projects");
    }
    app.assert_database_count("demo_projects", 6).await;
    app.get("/demo/projects")
        .await
        .assert_ok()
        .assert_see("Inherited from your organization")
        .assert_see("Author through a group")
        .assert_see("Developer here")
        .assert_see("Viewer here")
        .assert_see("Archived")
        .assert_dont_see("Not yours");
}

#[rwfw_macros::test]
async fn nobody_is_sent_to_the_sign_in(app: TestApp) {
    seed(&app).await;
    app.get("/demo/projects").await.assert_status(303);
    app.get("/demo/projects/2").await.assert_status(303);
}
