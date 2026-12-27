//! R35's dogfood: the API keys of a project of `/demo/projects`, the JSON API and the MCP server
//! that take them, and the bell that asks a manager to review one. SQLite by default; Postgres
//! with `RWFW_TEST_DATABASE_URL`.
//!
//! This binary registers a module of its own (`probe`), with a marked route that asks for an
//! action no key gets.

use axum::Router;
use axum::extract::Path;
use axum::routing::get;
use mod_auth::accounts;
use mod_demo::projects::{Project, ProjectAction, ProjectRole};
use rwfw_core::api_tokens::{Tokens, notify_review};
use rwfw_core::app::AppState;
use rwfw_core::auth::mark_credentials_changed;
use rwfw_core::authz::Authz;
use rwfw_core::error::AppError;
use rwfw_core::module::{Module, ModuleRegistration};
use rwfw_core::scope::ScopedDb;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestResponse, UserFactory};
use sea_orm::TransactionTrait;
use serde_json::{Value, json};
use uuid::Uuid;

const KEYS: &str = "/demo/projects/1/keys";
const API: &str = "/demo/api/projects/1";
const PUBLISH: &str = "/demo/api/projects/1/publish";
const MCP: &str = "/demo/mcp";
const MINE: &str = "/demo/keys";
const EMAIL: &str = "ana@example.com";
const NEW_EMAIL: &str = "ana.new@example.org";
const PASSWORD: &str = "supersecret123";
const NEW_PASSWORD: &str = "a-brand-new-one-42";
const IP: &str = "198.51.100.4";

async fn manage(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<(), AppError> {
    authz
        .find::<Project>(&db, id, ProjectAction::Manage)
        .await?;
    Ok(())
}

struct Probe;

#[async_trait::async_trait]
impl Module for Probe {
    fn name(&self) -> &str {
        "probe"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/projects/{id}/manage", get(manage))
            .tokens()
    }
}

inventory::submit! {
    ModuleRegistration::new("probe", || Box::new(Probe))
}

async fn with_keys() -> TestApp {
    TestApp::builder()
        .config("api_tokens.enabled", true)
        .config("api_tokens.prefix", "demo")
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

/// The keys, with the two ways a person changes their credentials.
async fn with_keys_and_credentials() -> TestApp {
    TestApp::builder()
        .config("api_tokens.enabled", true)
        .config("api_tokens.prefix", "demo")
        .config("auth.password_reset", true)
        .config("auth.email_change", true)
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

async fn user(app: &TestApp) -> Uuid {
    UserFactory::new().create(app).await.id
}

async fn member(app: &TestApp, user: Uuid, role: &str) {
    let role = role.to_string();
    sql!("INSERT INTO demo_project_members (project_id, user_id, role) VALUES (1, {user}, {role})")
        .execute(app.db())
        .await
        .unwrap();
}

/// The project 1 and its manager.
async fn seed(app: &TestApp) -> Uuid {
    let manager = user(app).await;
    sql!("INSERT INTO demo_orgs (id, name) VALUES (1, 'One')")
        .execute(app.db())
        .await
        .unwrap();
    sql!("INSERT INTO demo_projects (id, org_id, name) VALUES (1, 1, 'Live')")
        .execute(app.db())
        .await
        .unwrap();
    member(app, manager, "manager").await;
    manager
}

fn project() -> Project {
    Project {
        id: 1,
        name: "Live".into(),
        archived: false,
        releases: 0,
    }
}

fn value_of(response: &TestResponse) -> String {
    response.select("#key-value")[0]
        .attr("value")
        .expect("the value in the field")
        .to_string()
}

/// Create a key through the page, as whoever is signed in, and give its value.
async fn create(app: &TestApp, name: &str, role: &str, personal: bool) -> String {
    create_at(app, KEYS, name, role, personal).await
}

/// [`create`] on the page of another project.
async fn create_at(app: &TestApp, page: &str, name: &str, role: &str, personal: bool) -> String {
    let mut fields = vec![("name", name), ("role", role), ("days", "30")];
    if personal {
        fields.push(("personal", "on"));
    }
    let response = app
        .post(page)
        .form(&fields)
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store");
    value_of(&response)
}

async fn id_of(app: &TestApp, name: &str) -> Uuid {
    let name = name.to_string();
    sql!("SELECT id FROM rwfw_api_tokens WHERE name = {name}")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "id")
        .unwrap()
}

async fn releases(app: &TestApp) -> i64 {
    sql!("SELECT releases FROM demo_projects WHERE id = 1")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "releases")
        .unwrap()
}

async fn rpc(app: &TestApp, key: &str, method: &str, params: Value) -> TestResponse {
    app.post(MCP)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        .bearer(key)
        .await
}

#[rwfw_macros::test(app = with_keys)]
async fn a_key_is_created_publishes_and_is_revoked(app: TestApp) {
    let manager = seed(&app).await;
    app.sign_in(manager).await;
    app.get("/demo/projects/1").await.assert_select("#keys");

    let key = create(&app, "site-agent", "author", false).await;
    assert!(key.starts_with("demo_"), "{key}");
    // Only once: the list has its start alone.
    app.get(KEYS)
        .await
        .assert_ok()
        .assert_see("site-agent")
        .assert_dont_see(&key);

    let id = id_of(&app, "site-agent").await;
    app.get(API)
        .bearer(&key)
        .await
        .assert_ok()
        .assert_json("/project/name", "Live")
        .assert_json("/token", id);
    app.post(PUBLISH)
        .bearer(&key)
        .await
        .assert_ok()
        .assert_json("/releases", 1)
        .assert_json("/token", id);
    // The role allows `manage`, and the type frees it to no key.
    let strong = create(&app, "manager-key", "manager", false).await;
    app.get("/probe/projects/1/manage")
        .bearer(&strong)
        .await
        .assert_forbidden()
        .assert_json("/code", "insufficient_scope");

    let viewer = create(&app, "reader", "viewer", false).await;
    app.post(PUBLISH)
        .bearer(&viewer)
        .await
        .assert_forbidden()
        .assert_json("/code", "insufficient_scope");

    app.post(&format!("{KEYS}/{id}/revoke"))
        .await
        .assert_redirect(KEYS);
    app.post(PUBLISH).bearer(&key).await.assert_status(401);
    assert_eq!(releases(&app).await, 1);
}

#[rwfw_macros::test(app = with_keys)]
async fn a_rotation_gives_a_new_value(app: TestApp) {
    let manager = seed(&app).await;
    app.sign_in(manager).await;
    let first = create(&app, "site-agent", "author", false).await;
    let id = id_of(&app, "site-agent").await;
    let rotate = format!("{KEYS}/{id}/rotate");
    let seen = |value: &str| value[..9].to_string();

    let response = app
        .post(&rotate)
        .form(&[("seen", seen(&first).as_str()), ("overlap", "1")])
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store");
    let second = value_of(&response);
    assert_ne!(first, second);
    app.get(API).bearer(&first).await.assert_ok();
    app.get(API).bearer(&second).await.assert_ok();

    let response = app
        .post(&rotate)
        .form(&[
            ("seen", seen(&second).as_str()),
            ("overlap", "0"),
            ("leaked", "on"),
        ])
        .await
        .assert_ok();
    let third = value_of(&response);
    app.get(API).bearer(&first).await.assert_status(401);
    app.get(API).bearer(&second).await.assert_status(401);
    app.get(API).bearer(&third).await.assert_ok();

    // The page that showed the value before is stale.
    app.post(&rotate)
        .form(&[("seen", seen(&second).as_str()), ("overlap", "0")])
        .await
        .assert_status(409);
}

#[rwfw_macros::test(app = with_keys)]
async fn who_does_not_manage_sees_only_their_keys(app: TestApp) {
    let manager = seed(&app).await;
    let author = user(&app).await;
    member(&app, author, "author").await;

    app.sign_in(manager).await;
    create(&app, "shared-bot", "author", false).await;
    let shared = id_of(&app, "shared-bot").await;

    app.sign_in(author).await;
    create(&app, "author-laptop", "author", true).await;
    app.get(KEYS)
        .await
        .assert_ok()
        .assert_see("author-laptop")
        .assert_dont_see("shared-bot");
    app.post(&format!("{KEYS}/{shared}/revoke"))
        .await
        .assert_not_found();
    app.post(KEYS)
        .form(&[("name", "another"), ("role", "author"), ("days", "30")])
        .await
        .assert_forbidden();
    app.post(KEYS)
        .from(KEYS)
        .form(&[
            ("name", "stronger"),
            ("role", "manager"),
            ("days", "30"),
            ("personal", "on"),
        ])
        .await
        .assert_redirect(KEYS)
        .assert_errors(&["role"]);

    app.sign_in(manager).await;
    app.get(KEYS)
        .await
        .assert_ok()
        .assert_see("shared-bot")
        .assert_see("author-laptop");
}

#[rwfw_macros::test(app = with_keys)]
async fn the_mcp_server_works_on_the_project_of_the_key(app: TestApp) {
    let manager = seed(&app).await;
    let token = app.token(&project(), ProjectRole::Author).await;
    let key = token.value;

    rpc(
        &app,
        &key,
        "initialize",
        json!({ "protocolVersion": "2025-11-25" }),
    )
    .await
    .assert_ok()
    .assert_json("/result/protocolVersion", "2025-11-25")
    .assert_json("/result/capabilities/tools", json!({}));
    rpc(
        &app,
        &key,
        "initialize",
        json!({ "protocolVersion": "1999-01-01" }),
    )
    .await
    .assert_json("/result/protocolVersion", "2025-06-18");
    app.post(MCP)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .bearer(&key)
        .await
        .assert_status(202);
    rpc(&app, &key, "ping", json!({}))
        .await
        .assert_json("/result", json!({}));
    rpc(&app, &key, "tools/list", json!({}))
        .await
        .assert_ok()
        .assert_json("/result/tools/0/name", "read_project")
        .assert_json("/result/tools/1/name", "publish_release");

    rpc(&app, &key, "tools/call", json!({ "name": "read_project" }))
        .await
        .assert_ok()
        .assert_json("/result/isError", false)
        .assert_see("Live");
    rpc(
        &app,
        &key,
        "tools/call",
        json!({ "name": "publish_release" }),
    )
    .await
    .assert_ok()
    .assert_json("/result/isError", false);
    assert_eq!(releases(&app).await, 1);

    rpc(&app, &key, "nope", json!({}))
        .await
        .assert_json("/error/code", -32601);
    app.post(MCP)
        .body("{", "application/json")
        .bearer(&key)
        .await
        .assert_json("/error/code", -32700);
    app.get(MCP).bearer(&key).await.assert_status(405);
    app.delete(MCP).bearer(&key).await.assert_status(405);

    let archived = true;
    sql!("UPDATE demo_projects SET archived = {archived} WHERE id = 1")
        .execute(app.db())
        .await
        .unwrap();
    rpc(
        &app,
        &key,
        "tools/call",
        json!({ "name": "publish_release" }),
    )
    .await
    .assert_ok()
    .assert_json("/result/isError", true);
    assert_eq!(releases(&app).await, 1);

    // Whoever manages the keys still revokes one of an archived project.
    app.sign_in(manager).await;
    let id = token.id;
    app.post(&format!("{KEYS}/{id}/revoke"))
        .await
        .assert_redirect(KEYS);
    rpc(&app, &key, "tools/list", json!({}))
        .await
        .assert_status(401);
}

#[rwfw_macros::test(app = with_keys)]
async fn a_key_to_review_reaches_the_other_managers(app: TestApp) {
    let manager = seed(&app).await;
    let other = user(&app).await;
    member(&app, other, "manager").await;
    app.sign_in(manager).await;
    let key = create(&app, "site-agent", "author", false).await;

    app.clock()
        .scope(async {
            mark_credentials_changed(app.db(), manager).await.unwrap();
            notify_review(app.state(), app.db(), manager).await;
        })
        .await;
    app.jobs().drain().await.assert_all_completed();

    let rows = app.notifications().stored(other).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].url.as_deref(), Some(KEYS));
    assert!(app.notifications().stored(manager).await.is_empty());
    // The key goes on until someone who manages looks at it.
    app.get(API).bearer(&key).await.assert_ok();

    app.sign_in(other).await;
    let id = id_of(&app, "site-agent").await;
    app.get(KEYS).await.assert_ok().assert_select(".keep-key");
    app.post(&format!("{KEYS}/{id}/keep"))
        .await
        .assert_redirect(KEYS);
    app.get(KEYS)
        .await
        .assert_ok()
        .assert_dont_select(".keep-key");
}

#[rwfw_macros::test(app = with_keys)]
async fn the_account_page_lists_every_key_and_revokes_the_personal_ones(app: TestApp) {
    let manager = seed(&app).await;
    sql!("INSERT INTO demo_projects (id, org_id, name) VALUES (2, 1, 'Second')")
        .execute(app.db())
        .await
        .unwrap();
    let role = "manager".to_string();
    sql!(
        "INSERT INTO demo_project_members (project_id, user_id, role) VALUES (2, {manager}, {role})"
    )
    .execute(app.db())
    .await
    .unwrap();
    let other = user(&app).await;
    member(&app, other, "author").await;
    let theirs = app.my_token(other, &project(), ProjectRole::Author).await;

    app.sign_in(manager).await;
    let personal = create(&app, "my-laptop", "manager", true).await;
    let shared = create_at(&app, "/demo/projects/2/keys", "site-bot", "author", false).await;
    let personal_id = id_of(&app, "my-laptop").await;
    let shared_id = id_of(&app, "site-bot").await;

    app.get(KEYS)
        .await
        .assert_ok()
        .assert_select(r#"a[href="/demo/keys"]"#);
    app.get(MINE)
        .await
        .assert_ok()
        .assert_see("my-laptop")
        .assert_see("site-bot")
        .assert_select(&format!(
            r#"#key-{personal_id} a[href="/demo/projects/1/keys"]"#
        ))
        .assert_select(&format!(
            r#"#key-{shared_id} a[href="/demo/projects/2/keys"]"#
        ))
        .assert_select(&format!("#key-{personal_id} .revoke-key"))
        .assert_dont_select(&format!("#key-{shared_id} .revoke-key"))
        .assert_dont_select(&format!("#key-{}", theirs.id));

    for id in [shared_id, theirs.id] {
        app.post(&format!("{MINE}/{id}/revoke"))
            .await
            .assert_not_found();
    }
    app.get("/demo/api/projects/2")
        .bearer(&shared)
        .await
        .assert_ok();
    app.get(API).bearer(&theirs.value).await.assert_ok();

    app.get(API).bearer(&personal).await.assert_ok();
    app.post(&format!("{MINE}/{personal_id}/revoke"))
        .await
        .assert_redirect(MINE);
    app.get(API).bearer(&personal).await.assert_status(401);
    app.get(MINE)
        .await
        .assert_ok()
        .assert_dont_select(&format!("#key-{personal_id} .revoke-key"));
}

/// A person who manages the project 1 next to its first manager, signed in, with a personal key
/// and a key of the project that they created.
struct Ana {
    id: Uuid,
    other: Uuid,
    personal: String,
    shared: String,
}

async fn ana_with_keys(app: &TestApp) -> Ana {
    let other = seed(app).await;
    let id = UserFactory::new()
        .name("Ana")
        .email(EMAIL)
        .password(PASSWORD)
        .create(app)
        .await
        .id;
    member(app, id, "manager").await;
    app.sign_in(id).await;
    let personal = create(app, "ana-laptop", "manager", true).await;
    let shared = create(app, "site-agent", "author", false).await;
    app.get(API).bearer(&personal).await.assert_ok();
    Ana {
        id,
        other,
        personal,
        shared,
    }
}

fn link_in(app: &TestApp, email: &str, fragment: &str) -> String {
    let link = app
        .mail()
        .last_to(email)
        .link_containing(fragment)
        .unwrap_or_else(|| panic!("no link with {fragment} in the mail to {email}"));
    link.strip_prefix("http://localhost")
        .unwrap_or(&link)
        .to_string()
}

/// After a change of credentials: the personal key ended its service, the project's goes on in
/// review, and the other manager was told.
async fn assert_the_project_key_is_in_review(app: &TestApp, ana: &Ana) {
    app.get(API).bearer(&ana.personal).await.assert_status(401);
    app.get(API).bearer(&ana.shared).await.assert_ok();

    let rows = app.notifications().stored(ana.other).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].url.as_deref(), Some(KEYS));
    assert!(app.notifications().stored(ana.id).await.is_empty());

    app.sign_in(ana.other).await;
    let shared = id_of(app, "site-agent").await;
    app.get(KEYS)
        .await
        .assert_ok()
        .assert_select(&format!("#key-{shared} .keep-key"));
}

#[rwfw_macros::test(app = with_keys_and_credentials)]
async fn a_password_reset_stops_the_personal_key_and_asks_for_a_review(app: TestApp) {
    let ana = ana_with_keys(&app).await;
    app.post("/auth/password/forgot")
        .from_ip(IP)
        .from("/auth/password/forgot")
        .form(&[("email", EMAIL)])
        .await;
    app.jobs().drain().await.assert_all_completed();
    let path = link_in(&app, EMAIL, "/auth/password/reset/");
    app.post(&path)
        .from_ip(IP)
        .form(&[
            ("_back", path.as_str()),
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/auth/login");
    app.jobs().drain().await.assert_all_completed();

    assert_the_project_key_is_in_review(&app, &ana).await;
}

#[rwfw_macros::test(app = with_keys_and_credentials)]
async fn a_change_of_email_stops_the_personal_key_and_asks_for_a_review(app: TestApp) {
    let ana = ana_with_keys(&app).await;
    app.post("/auth/email/change")
        .from_ip(IP)
        .from("/auth/email/change")
        .form(&[("email", NEW_EMAIL), ("password", PASSWORD)])
        .await
        .assert_redirect("/auth/email/change");
    app.jobs().drain().await.assert_all_completed();
    let path = link_in(&app, NEW_EMAIL, "/auth/email/change/");
    app.post(&path).await.assert_redirect("/home");
    app.jobs().drain().await.assert_all_completed();

    assert_the_project_key_is_in_review(&app, &ana).await;
}

#[rwfw_macros::test]
async fn with_the_keys_off_there_is_no_page(app: TestApp) {
    let manager = seed(&app).await;
    app.sign_in(manager).await;
    app.get(KEYS).await.assert_not_found();
    app.get(MINE).await.assert_not_found();
    app.get("/demo/projects/1")
        .await
        .assert_ok()
        .assert_dont_select("#keys");
}

/// R40: the personal keys of a blocked person stop, and do not come back with the person. A key of
/// the project is the project's.
#[rwfw_macros::test(app = with_keys)]
async fn a_block_stops_the_personal_keys(app: TestApp) {
    let manager = seed(&app).await;
    app.sign_in(manager).await;
    let personal = create(&app, "laptop", "manager", true).await;
    let of_the_project = create(&app, "site-agent", "author", false).await;
    let answers = async || {
        let personal = app.get(API).bearer(&personal).await.status();
        let of_the_project = app.get(API).bearer(&of_the_project).await.status();
        (personal.as_u16(), of_the_project.as_u16())
    };
    assert_eq!(answers().await, (200, 200));

    let txn = app.db().begin().await.unwrap();
    let block = accounts::Block::by("bruno", "a disputed charge");
    accounts::block(app.state(), &txn, manager, block)
        .await
        .unwrap();
    txn.commit().await.unwrap();
    assert_eq!(answers().await, (401, 200));

    accounts::unblock(app.db(), manager, "bruno").await.unwrap();
    assert_eq!(answers().await, (401, 200));
}
