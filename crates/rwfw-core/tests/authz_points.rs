//! R33, stage B: the points where a resource is checked: `#[input]` with `can_on`, the channel's
//! `rules::can_on`, the job's `ctx.authz()`, `access`, the tenant's `member::<R>()` and
//! `verify_authorized`. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.
//!
//! What asks the database about roles is stage A's (`find`, `require_id`, `roles`, `can_many`),
//! on the core of stage A.

use std::sync::Mutex;
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, Request};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, post, put};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::CurrentUser;
use rwfw_core::authz::{
    self, Authz, Denied, Load, Memberships, Policy, Resource, VerifyAuthorized, Who,
};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::jobs::{Enqueue, Job, JobContext, JobError, job};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{self, Scope, ScopedDb};
use rwfw_core::sql::sql;
use rwfw_core::streams::{Channels, rules};
use rwfw_core::testing::{TestApp, UserFactory};
use rwfw_macros::input;
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use validator::Validate;

const ANA: Uuid = Uuid::from_u128(0xa1);
const BIA: Uuid = Uuid::from_u128(0xb1);
const CAIO: Uuid = Uuid::from_u128(0xc1);

// --- the resource ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
enum DocRole {
    Owner,
    Reader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
enum DocAction {
    View,
    Edit,
}

#[derive(Debug, Clone, serde::Serialize)]
struct Doc {
    id: i32,
    archived: bool,
}

impl Resource for Doc {
    const KIND: &'static str = "doc";
    const TABLE: &'static str = "az_docs";
    type Id = i32;

    fn id(&self) -> i32 {
        self.id
    }
}

impl Policy for Doc {
    type Root = Self;
    type Role = DocRole;
    type Action = DocAction;
    const VIEW: DocAction = DocAction::View;

    fn allows(role: DocRole, action: DocAction) -> bool {
        match action {
            DocAction::View => true,
            DocAction::Edit => role == DocRole::Owner,
        }
    }

    fn refine(&self, _: &Who<DocRole>, action: DocAction) -> Result<(), Denied> {
        if self.archived && action != DocAction::View {
            return Err(Denied::conflict(
                "doc_archived",
                "The document is archived.",
            ));
        }
        Ok(())
    }
}

impl Load for Doc {
    async fn load(db: &impl ConnectionTrait, id: i32) -> Result<Option<Doc>, AppError> {
        let row = sql!("SELECT id, archived FROM az_docs WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|row| Doc {
            id: row.try_get("", "id").expect("az_docs.id"),
            archived: row.try_get("", "archived").expect("az_docs.archived"),
        }))
    }
}

// --- the inputs ------------------------------------------------------------------------------

#[input(authorize = can_on(DocAction::Edit, Doc, "id"))]
#[derive(Debug, Deserialize, Validate)]
struct EditDoc {
    #[allow(dead_code)]
    title: String,
}

/// The route has no parameter `nope`.
#[input(authorize = can_on(DocAction::Edit, Doc, "nope"))]
#[derive(Debug, Deserialize, Validate)]
struct EditNowhere {
    #[allow(dead_code)]
    title: String,
}

#[input(authorize = anyone)]
#[derive(Debug, Deserialize, Validate)]
struct Anyone {
    #[allow(dead_code)]
    title: String,
}

#[input(authorize = can("az.write"))]
#[derive(Debug, Deserialize, Validate)]
struct Permitted {
    #[allow(dead_code)]
    title: String,
}

#[input(authorize = authenticated)]
#[derive(Debug, Deserialize, Validate)]
struct Authed {
    #[allow(dead_code)]
    title: String,
}

// --- the app -----------------------------------------------------------------------------------

const POSTGRES: &str = "
CREATE TABLE auth_users (id UUID PRIMARY KEY, name VARCHAR(255) NOT NULL,
    email VARCHAR(255) NOT NULL UNIQUE, password_hash VARCHAR(255),
    created_at TIMESTAMPTZ NOT NULL, updated_at TIMESTAMPTZ NOT NULL,
    email_verified_at TIMESTAMPTZ, second_factor_at TIMESTAMPTZ, blocked_at TIMESTAMPTZ, blocked_by TEXT, blocked_reason TEXT);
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
CREATE TABLE az_docs (id INTEGER PRIMARY KEY, archived BOOLEAN NOT NULL DEFAULT FALSE);
CREATE TABLE az_doc_members (doc_id INTEGER NOT NULL, user_id UUID NOT NULL, role TEXT NOT NULL);
CREATE INDEX az_doc_members_user ON az_doc_members (user_id);
CREATE INDEX az_doc_members_doc ON az_doc_members (doc_id);
";

const SQLITE: &str = "
CREATE TABLE auth_users (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL,
    email TEXT NOT NULL UNIQUE, password_hash TEXT, created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL, email_verified_at TEXT,
    second_factor_at TEXT, blocked_at TEXT, blocked_by TEXT, blocked_reason TEXT);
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
CREATE TABLE az_docs (id INTEGER PRIMARY KEY, archived BOOLEAN NOT NULL DEFAULT 0);
CREATE TABLE az_doc_members (doc_id INTEGER NOT NULL, user_id TEXT NOT NULL, role TEXT NOT NULL);
CREATE INDEX az_doc_members_user ON az_doc_members (user_id);
CREATE INDEX az_doc_members_doc ON az_doc_members (doc_id);
";

struct Az;

#[async_trait::async_trait]
impl Module for Az {
    fn name(&self) -> &str {
        "az"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612240101",
            "create_az_tables",
            POSTGRES,
            SQLITE,
        )]
    }

    fn routes(&self) -> Router<AppState> {
        // What is checked, inside `verify_authorized`.
        let verified = Router::new()
            .route("/forgets", get(|| async { "forgot" }))
            .route("/refuses", get(refuses))
            .route("/anyone", post(|_: Anyone| async { "ok" }))
            .route("/permitted", post(|_: Permitted| async { "ok" }))
            .route("/authed", post(|_: Authed| async { "ok" }))
            .route("/docs/{id}", put(|_: EditDoc| async { "edited" }))
            .route(
                "/docs/{id}/nowhere",
                post(|_: EditNowhere| async { "edited" }),
            )
            .route("/skips", get(skips))
            .route("/finds/{id}", get(finds))
            .route("/reads-access/{id}", get(reads_access))
            .verify_authorized();
        // What is not: the pages that only show.
        let open = Router::new()
            .route("/docs/{id}/access", get(access_of))
            .route("/docs/access", get(access_of_all))
            .route("/t/{doc}/ping", get(ping));
        verified
            .merge(open)
            .layer(axum::middleware::from_fn(test_user))
    }

    fn channels(&self, c: &mut Channels) {
        c.channel("az.docs.{id}", rules::can_on::<Doc>(DocAction::View, "id"));
        c.channel("az.edit.{id}", rules::can_on::<Doc>(DocAction::Edit, "id"));
    }
}

async fn refuses() -> Result<&'static str, AppError> {
    Err(AppError::NotFound("no such thing".into()))
}

async fn skips(authz: Authz) -> &'static str {
    authz.skip("a public page");
    "public"
}

async fn finds(authz: Authz, db: ScopedDb, Path(id): Path<i32>) -> Result<String, AppError> {
    let doc = authz.find::<Doc>(&db, id, DocAction::View).await?;
    Ok(format!("doc {}", doc.id))
}

/// `access` does not mark the request: this route forgets, as far as `verify_authorized` knows.
async fn reads_access(
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i32>,
) -> Result<axum::Json<authz::Access>, AppError> {
    let doc = Doc::load(&db, id).await?.ok_or_else(not_found)?;
    Ok(axum::Json(authz.access(&db, &doc).await?))
}

async fn access_of(
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i32>,
) -> Result<axum::Json<authz::Access>, AppError> {
    let doc = Doc::load(&db, id).await?.ok_or_else(not_found)?;
    Ok(axum::Json(authz.access(&db, &doc).await?))
}

/// The buttons of the table: documents 1 to 3, in one go.
async fn access_of_all(
    authz: Authz,
    db: ScopedDb,
) -> Result<axum::Json<serde_json::Value>, AppError> {
    let mut docs = Vec::new();
    for id in 1..=3 {
        docs.extend(Doc::load(&db, id).await?);
    }
    let access = authz.access_many(&db, &docs).await?;
    Ok(axum::Json(serde_json::json!(
        access
            .into_iter()
            .map(|(id, access)| (id.to_string(), access))
            .collect::<std::collections::BTreeMap<_, _>>()
    )))
}

async fn ping(_db: ScopedDb) -> &'static str {
    "pong"
}

fn not_found() -> AppError {
    AppError::NotFound("no such document".into())
}

/// `x-test-user: <uuid>[;perm,perm]` signs that user in for the request.
async fn test_user(mut request: Request, next: Next) -> Response {
    let header = request
        .headers()
        .get("x-test-user")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    if let Some(header) = header {
        let (id, permissions) = header.split_once(';').unwrap_or((&header, ""));
        if let Ok(id) = id.parse::<Uuid>() {
            let permissions = permissions.split(',').filter(|name| !name.is_empty());
            request
                .extensions_mut()
                .insert(CurrentUser::new(id, "Test", "test@example.test").permissions(permissions));
        }
    }
    next.run(request).await
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config)
        .module(Box::new(Az))
        .resource::<Doc>(
            Memberships::table("az_doc_members")
                .resource("doc_id")
                .user("user_id")
                .role("role"),
        )
        .scope(scope::from_path::<i32>("doc").member::<Doc>())
        .build()
        .await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Az)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::boot(build, run_migrations).await
}

// --- the data ----------------------------------------------------------------------------------

async fn add_doc(app: &TestApp, id: i32, archived: bool) {
    sql!("INSERT INTO az_docs (id, archived) VALUES ({id}, {archived})")
        .execute(app.db())
        .await
        .unwrap();
}

/// `user` has `role` on document `doc`, as the app's own table says.
async fn add_member(app: &TestApp, doc: i32, user: Uuid, role: &str) {
    let db = app.db();
    // The id is bound as a `Uuid` on both: SQLite then keeps the 16 bytes, which is what the
    // checks bind, so a text written by hand would never match.
    sql!("INSERT INTO az_doc_members (doc_id, user_id, role) VALUES ({doc}, {user}, {role})")
        .execute(db)
        .await
        .unwrap();
}

async fn remove_members(app: &TestApp, doc: i32) {
    sql!("DELETE FROM az_doc_members WHERE doc_id = {doc}")
        .execute(app.db())
        .await
        .unwrap();
}

fn who(user: Uuid) -> String {
    user.to_string()
}

fn signed(user: Uuid, permissions: &str) -> String {
    format!("{user};{permissions}")
}

// --- verify_authorized ---------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_route_that_forgets_to_check_is_a_500_that_names_it(app: TestApp) {
    let response = app.get("/az/forgets").await.assert_status(500);
    assert_eq!(
        response.text(),
        "rwfw: GET /az/forgets answered without authorizing (verify_authorized)"
    );
}

#[rwfw_macros::test(app = app)]
async fn anyone_marks_the_request(app: TestApp) {
    app.post("/az/anyone")
        .form(&[("title", "x")])
        .await
        .assert_ok();
}

#[rwfw_macros::test(app = app)]
async fn can_x_marks_the_request_whether_or_not_the_user_has_it(app: TestApp) {
    app.post("/az/permitted")
        .header("x-test-user", &signed(ANA, "az.write"))
        .form(&[("title", "x")])
        .await
        .assert_ok();
    // Refused with a 403: a refusal, not a route that forgot.
    app.post("/az/permitted")
        .header("x-test-user", &signed(ANA, ""))
        .form(&[("title", "x")])
        .await
        .assert_forbidden();
}

#[rwfw_macros::test(app = app)]
async fn authenticated_alone_does_not_mark_the_request(app: TestApp) {
    let response = app
        .post("/az/authed")
        .header("x-test-user", &who(ANA))
        .form(&[("title", "x")])
        .await
        .assert_status(500);
    assert_eq!(
        response.text(),
        "rwfw: POST /az/authed answered without authorizing (verify_authorized)"
    );
}

#[rwfw_macros::test(app = app)]
async fn a_live_validation_did_not_forget(app: TestApp) {
    // It answers before the handler, where the check may be.
    app.post("/az/authed")
        .header("x-test-user", &who(ANA))
        .header("precognition", "true")
        .form(&[("title", "x")])
        .await
        .assert_status(204);
}

#[rwfw_macros::test(app = app)]
async fn the_anonymous_sent_to_the_login_did_not_forget(app: TestApp) {
    let response = app
        .post("/az/authed")
        .form(&[("title", "x")])
        .await
        .assert_status(303);
    assert!(
        response
            .header("location")
            .is_some_and(|location| location.starts_with("/auth/login")),
        "{:?}",
        response.header("location")
    );
}

#[rwfw_macros::test(app = app)]
async fn a_4xx_is_not_a_forgetting(app: TestApp) {
    app.get("/az/refuses").await.assert_not_found();
    app.get("/az/missing-route").await.assert_not_found();
}

#[rwfw_macros::test(app = app)]
async fn head_is_not_a_forgetting(app: TestApp) {
    app.request(Method::HEAD, "/az/forgets").await.assert_ok();
}

#[rwfw_macros::test(app = app)]
async fn skip_marks_the_request(app: TestApp) {
    app.get("/az/skips").await.assert_ok().assert_see("public");
}

#[rwfw_macros::test(app = app)]
async fn find_marks_the_request(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, ANA, "reader").await;
    app.get("/az/finds/1")
        .header("x-test-user", &who(ANA))
        .await
        .assert_ok()
        .assert_see("doc 1");
}

#[rwfw_macros::test(app = app)]
async fn can_on_marks_the_request(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, ANA, "owner").await;
    app.put("/az/docs/1")
        .header("x-test-user", &who(ANA))
        .form(&[("title", "x")])
        .await
        .assert_ok();
}

#[rwfw_macros::test(app = app)]
async fn access_does_not_mark_the_request(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, ANA, "owner").await;
    app.get("/az/reads-access/1")
        .header("x-test-user", &who(ANA))
        .await
        .assert_status(500);
}

// --- #[input] with can_on ----------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn can_on_gives_the_anonymous_the_login(app: TestApp) {
    add_doc(&app, 1, false).await;
    let response = app
        .put("/az/docs/1")
        .form(&[("title", "x")])
        .await
        .assert_status(303);
    assert!(
        response
            .header("location")
            .is_some_and(|location| location.starts_with("/auth/login"))
    );
    // For an API, a 401.
    app.put("/az/docs/1")
        .accept_json()
        .form(&[("title", "x")])
        .await
        .assert_status(401);
}

#[rwfw_macros::test(app = app)]
async fn can_on_gives_404_to_a_param_the_route_lacks_or_the_id_cannot_read(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, ANA, "owner").await;
    // The route has no `nope`.
    app.post("/az/docs/1/nowhere")
        .header("x-test-user", &who(ANA))
        .form(&[("title", "x")])
        .await
        .assert_not_found();
    // `abc` is not an `i32`.
    app.put("/az/docs/abc")
        .header("x-test-user", &who(ANA))
        .form(&[("title", "x")])
        .await
        .assert_not_found();
}

#[rwfw_macros::test(app = app)]
async fn can_on_lets_through_who_has_the_role(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, ANA, "owner").await;
    app.put("/az/docs/1")
        .header("x-test-user", &who(ANA))
        .form(&[("title", "x")])
        .await
        .assert_ok()
        .assert_see("edited");
}

#[rwfw_macros::test(app = app)]
async fn can_on_gives_404_to_an_id_that_does_not_exist_and_to_who_cannot_view(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, ANA, "owner").await;
    // No such document.
    app.put("/az/docs/99")
        .header("x-test-user", &who(ANA))
        .form(&[("title", "x")])
        .await
        .assert_not_found();
    // A document Bia is no member of: the same answer as the missing one.
    let missing = app
        .put("/az/docs/99")
        .header("x-test-user", &who(BIA))
        .form(&[("title", "x")])
        .await
        .assert_not_found();
    let hidden = app
        .put("/az/docs/1")
        .header("x-test-user", &who(BIA))
        .form(&[("title", "x")])
        .await
        .assert_not_found();
    assert_eq!(hidden.text(), missing.text());
}

#[rwfw_macros::test(app = app)]
async fn can_on_gives_403_to_a_role_that_sees_but_cannot_act(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, CAIO, "reader").await;
    app.put("/az/docs/1")
        .header("x-test-user", &who(CAIO))
        .form(&[("title", "x")])
        .await
        .assert_forbidden();
}

#[rwfw_macros::test(app = app)]
async fn can_on_passes_the_denial_of_the_refine_as_it_is(app: TestApp) {
    add_doc(&app, 2, true).await;
    add_member(&app, 2, ANA, "owner").await;
    let response = app
        .put("/az/docs/2")
        .header("x-test-user", &who(ANA))
        .accept_json()
        .form(&[("title", "x")])
        .await
        .assert_status(409);
    let body = response.json_value();
    assert_eq!(body["code"], "doc_archived");
    assert_eq!(body["error"], "The document is archived.");
}

// --- the channel -----------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_channel_lets_a_member_listen_and_stops_who_is_not(app: TestApp) {
    add_doc(&app, 1, false).await;
    let ana = UserFactory::new().create(&app).await;
    let bia = UserFactory::new().create(&app).await;
    add_member(&app, 1, ana.id, "reader").await;

    app.sign_in(ana.id).await;
    let token = app.channel_token("az.docs.{id}", &[("id", "1")], Some(ana.id));
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;
    stream.assert_quiet(Duration::from_millis(500)).await;

    app.sign_in(bia.id).await;
    let token = app.channel_token("az.docs.{id}", &[("id", "1")], Some(bia.id));
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("denied")
        .await;

    // `Edit` is the owner's.
    app.sign_in(ana.id).await;
    let token = app.channel_token("az.edit.{id}", &[("id", "1")], Some(ana.id));
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("denied")
        .await;
}

#[rwfw_macros::test(app = app)]
async fn a_revoke_with_no_connection_open_counts_at_the_next_opening(app: TestApp) {
    add_doc(&app, 1, false).await;
    let ana = UserFactory::new().create(&app).await;
    add_member(&app, 1, ana.id, "reader").await;
    app.sign_in(ana.id).await;
    let token = app.channel_token("az.docs.{id}", &[("id", "1")], Some(ana.id));

    let mut open = app.stream(&[&token]).open().await;
    open.wait_for("rwfw-open").await;
    open.assert_quiet(Duration::from_millis(300)).await;
    drop(open);

    // Nobody listens now. The revoke, and the page opens again within the 30 s a module's own
    // rule would keep its answer.
    remove_members(&app, 1).await;
    app.stream(&[&token])
        .retry()
        .open()
        .await
        .assert_stopped("denied")
        .await;
}

#[rwfw_macros::test(app = app)]
async fn a_query_that_fails_denies_the_channel(app: TestApp) {
    add_doc(&app, 1, false).await;
    let ana = UserFactory::new().create(&app).await;
    add_member(&app, 1, ana.id, "reader").await;
    app.sign_in(ana.id).await;
    let token = app.channel_token("az.docs.{id}", &[("id", "1")], Some(ana.id));

    sql!("ALTER TABLE az_doc_members RENAME TO az_doc_members_off")
        .execute(app.db())
        .await
        .unwrap();
    // Not "unknown, ask again": a no.
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("denied")
        .await;
}

// --- the job ------------------------------------------------------------------------------------

/// What `ctx.authz()` saw, by the tag of the job.
static SEEN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn seen(tag: &str) -> String {
    SEEN.lock()
        .unwrap()
        .iter()
        .find(|(of, _)| of == tag)
        .map(|(_, principal)| principal.clone())
        .unwrap_or_else(|| panic!("the job {tag} did not run"))
}

/// Writes the principal `ctx.authz()` gives.
#[derive(Debug, Serialize, Deserialize)]
struct WhoRuns {
    tag: String,
}

#[job(name = "az.who")]
impl Job for WhoRuns {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let authz = ctx.authz().await?;
        SEEN.lock()
            .unwrap()
            .push((self.tag, format!("{:?}", authz.principal())));
        Ok(())
    }
}

/// Asks for `ctx.authz()` and is refused, as a check of its does.
#[derive(Debug, Serialize, Deserialize)]
struct Refused;

#[job(name = "az.refused", attempts = 5)]
impl Job for Refused {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let _ = ctx.authz().await?;
        Err(AppError::NotFound("no such document".into()).into())
    }
}

/// The same error, from a job that never asked for `ctx.authz()`: it retries.
#[derive(Debug, Serialize, Deserialize)]
struct NotRefused;

#[job(name = "az.not_refused", attempts = 5)]
impl Job for NotRefused {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(AppError::NotFound("no such row".into()).into())
    }
}

/// Edits document `doc` as the user of its scope, with the roles of the time it runs.
#[derive(Debug, Serialize, Deserialize)]
struct EditsDoc {
    doc: i32,
}

#[job(name = "az.edits", attempts = 5)]
impl Job for EditsDoc {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let authz = ctx.authz().await?;
        authz
            .require_id::<Doc>(ctx.db(), self.doc, DocAction::Edit)
            .await?;
        Ok(())
    }
}

/// Writes what `access.why` says of editing document `doc`, in a job that chose no language.
#[derive(Debug, Serialize, Deserialize)]
struct SaysWhyNot {
    doc: i32,
}

#[job(name = "az.why")]
impl Job for SaysWhyNot {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let authz = ctx.authz().await?;
        let doc = Doc::load(ctx.db(), self.doc).await?.ok_or_else(not_found)?;
        let access = authz.access(ctx.db(), &doc).await?;
        let why = access.why["edit"].clone();
        SEEN.lock().unwrap().push(("why".into(), why));
        Ok(())
    }
}

fn scoped_to(user: impl std::fmt::Display) -> Scope {
    Scope::new().user(user)
}

#[rwfw_macros::test(app = app)]
async fn the_job_checks_as_the_user_of_its_scope_as_they_are_now(app: TestApp) {
    let ana = UserFactory::new().create(&app).await;
    app.jobs()
        .perform(Enqueue::new(WhoRuns { tag: "ana".into() }).scope(scoped_to(ana.id)))
        .await
        .assert_completed();
    assert_eq!(
        seen("ana"),
        format!("User {{ id: {}, admin: false }}", ana.id)
    );
}

async fn app_in_portuguese() -> TestApp {
    TestApp::builder()
        .config("app.locale", "pt-BR")
        .boot(build, run_migrations)
        .await
}

#[rwfw_macros::test(app = app_in_portuguese)]
async fn outside_a_request_the_why_not_comes_in_the_locale_of_the_app(app: TestApp) {
    add_doc(&app, 1, false).await;
    let ana = UserFactory::new().create(&app).await;
    add_member(&app, 1, ana.id, "reader").await;
    app.jobs()
        .perform(Enqueue::new(SaysWhyNot { doc: 1 }).scope(scoped_to(ana.id)))
        .await
        .assert_completed();
    assert_eq!(seen("why"), "Você não tem permissão para isto.");
}

#[rwfw_macros::test(app = app)]
async fn a_user_that_is_gone_or_not_a_uuid_or_missing_is_the_anonymous(app: TestApp) {
    let gone = Uuid::new_v4();
    for (tag, scope) in [
        ("gone", scoped_to(gone)),
        ("text", scoped_to("not-a-uuid")),
        ("nobody", Scope::new()),
    ] {
        app.jobs()
            .perform(Enqueue::new(WhoRuns { tag: tag.into() }).scope(scope))
            .await
            .assert_completed();
        assert_eq!(seen(tag), "Anonymous", "{tag}");
    }
}

#[rwfw_macros::test(app = app)]
async fn a_refusal_in_a_job_that_asked_for_authz_is_dead_at_once(app: TestApp) {
    let ana = UserFactory::new().create(&app).await;
    app.jobs()
        .perform(Enqueue::new(Refused).scope(scoped_to(ana.id)))
        .await
        .assert_dead_with("fatal");
    // The same error without `ctx.authz()` is a failure like any other.
    app.jobs()
        .perform(Enqueue::new(NotRefused).scope(scoped_to(ana.id)))
        .await
        .assert_retrying();
}

#[rwfw_macros::test(app = app)]
async fn the_job_has_the_roles_of_the_time_it_runs(app: TestApp) {
    add_doc(&app, 1, false).await;
    let ana = UserFactory::new().create(&app).await;
    add_member(&app, 1, ana.id, "reader").await;

    // Enqueued when Ana could not edit; by the time it runs she is the owner.
    app.state()
        .jobs
        .enqueue_in(
            app.db(),
            Enqueue::new(EditsDoc { doc: 1 }).scope(scoped_to(ana.id)),
        )
        .await
        .unwrap();
    remove_members(&app, 1).await;
    add_member(&app, 1, ana.id, "owner").await;
    app.jobs().drain().await.assert_all_completed();
}

#[rwfw_macros::test(app = app)]
async fn a_job_whose_user_lost_the_role_is_refused_for_good(app: TestApp) {
    add_doc(&app, 1, false).await;
    let ana = UserFactory::new().create(&app).await;
    add_member(&app, 1, ana.id, "reader").await;
    app.jobs()
        .perform(Enqueue::new(EditsDoc { doc: 1 }).scope(scoped_to(ana.id)))
        .await
        .assert_dead_with("fatal");
}

#[rwfw_macros::test(app = app)]
async fn a_job_of_a_deleted_user_is_refused_for_good(app: TestApp) {
    add_doc(&app, 1, false).await;
    app.jobs()
        .perform(Enqueue::new(EditsDoc { doc: 1 }).scope(scoped_to(Uuid::new_v4())))
        .await
        .assert_dead_with("fatal");
}

// --- the tenant -----------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_member_of_the_tenant_goes_in_and_who_is_not_or_was_removed_gets_404(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, ANA, "reader").await;

    app.get("/az/t/1/ping")
        .header("x-test-user", &who(ANA))
        .await
        .assert_ok();
    // Never a member.
    app.get("/az/t/1/ping")
        .header("x-test-user", &who(BIA))
        .await
        .assert_not_found();
    // Nobody.
    app.get("/az/t/1/ping").await.assert_not_found();
    // A tenant that is not a document.
    app.get("/az/t/77/ping")
        .header("x-test-user", &who(ANA))
        .await
        .assert_not_found();
    // Removed.
    remove_members(&app, 1).await;
    app.get("/az/t/1/ping")
        .header("x-test-user", &who(ANA))
        .await
        .assert_not_found();
}

// --- access ----------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn access_says_what_the_role_allows_and_why_not(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_member(&app, 1, CAIO, "reader").await;
    let body = app
        .get("/az/docs/1/access")
        .header("x-test-user", &who(CAIO))
        .await
        .assert_ok()
        .json_value();
    assert_eq!(body["roles"], serde_json::json!(["reader"]));
    assert_eq!(body["can"]["view"], true);
    assert_eq!(body["can"]["edit"], false);
    assert_eq!(body["why"]["edit"], "You do not have permission for this.");
    assert!(body["why"].get("view").is_none());
}

#[rwfw_macros::test(app = app)]
async fn access_runs_the_refine_and_gives_its_sentence(app: TestApp) {
    add_doc(&app, 2, true).await;
    add_member(&app, 2, ANA, "owner").await;
    let body = app
        .get("/az/docs/2/access")
        .header("x-test-user", &who(ANA))
        .await
        .assert_ok()
        .json_value();
    assert_eq!(body["can"]["view"], true);
    assert_eq!(body["can"]["edit"], false);
    assert_eq!(body["why"]["edit"], "The document is archived.");
}

#[rwfw_macros::test(app = app)]
async fn access_many_answers_each_row(app: TestApp) {
    add_doc(&app, 1, false).await;
    add_doc(&app, 2, true).await;
    add_doc(&app, 3, false).await;
    add_member(&app, 1, ANA, "owner").await;
    add_member(&app, 2, ANA, "owner").await;
    add_member(&app, 3, ANA, "reader").await;
    let body = app
        .get("/az/docs/access")
        .header("x-test-user", &who(ANA))
        .await
        .assert_ok()
        .json_value();
    assert_eq!(body["1"]["can"]["edit"], true);
    assert_eq!(body["2"]["can"]["edit"], false);
    assert_eq!(body["2"]["why"]["edit"], "The document is archived.");
    assert_eq!(body["3"]["can"]["edit"], false);
    assert_eq!(
        body["3"]["why"]["edit"],
        "You do not have permission for this."
    );
}
