//! The R14 harness on an app of its own: a database per test, the clock, the jar and CSRF,
//! and the asserts. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::{Migration, MigrationReport};
use rwfw_core::module::Module;
use rwfw_core::testing::TestApp;
use rwfw_core::view::RedirectExt;
use rwfw_core::view::turbo::{TurboAction, TurboStream};
use sea_orm::{ConnectionTrait, Statement};
use serde_json::json;
use validator::Validate;

#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
struct NewNote {
    #[validate(length(min = 1, message = "Title is required"))]
    title: String,
}

struct Notes;

#[async_trait::async_trait]
impl Module for Notes {
    fn name(&self) -> &str {
        "t"
    }

    fn routes(&self) -> Router<AppState> {
        use axum::routing::{get, post};
        Router::new()
            .route(
                "/now",
                get(|| async { rwfw_core::clock::now().to_rfc3339() }),
            )
            .route(
                "/env",
                get(|State(state): State<AppState>| async move { state.config.env() }),
            )
            .route("/page", get(page))
            .route("/notes", post(create_note))
            .route(
                "/stream",
                post(|| async {
                    TurboStream::new(
                        TurboAction::Append,
                        "notes",
                        r#"<li class="note" id="note-9">Streamed &amp; shown</li>"#,
                    )
                }),
            )
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612080001",
            "create_t_notes",
            "CREATE TABLE t_notes (id UUID PRIMARY KEY, title TEXT NOT NULL, \
             done BOOLEAN NOT NULL DEFAULT FALSE, note TEXT NULL)",
            "CREATE TABLE t_notes (id BLOB PRIMARY KEY, title TEXT NOT NULL, \
             done INTEGER NOT NULL DEFAULT 0, note TEXT NULL)",
        )]
    }
}

async fn page(State(state): State<AppState>) -> Result<Response, AppError> {
    let rows = state
        .db
        .query_all(Statement::from_string(
            state.db.get_database_backend(),
            "SELECT title FROM t_notes ORDER BY title".to_string(),
        ))
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    let items: String = rows
        .iter()
        .map(|row| {
            let title: String = row.try_get("", "title").unwrap_or_default();
            format!(r#"<li class="note">{title}</li>"#)
        })
        .collect();
    Ok(axum::response::Html(format!(
        "<!DOCTYPE html><html><head><title>Notes</title><script>var hidden = 1;</script>\
         </head><body><h1>Notes &amp; more</h1><ul id=\"notes\">{items}</ul></body></html>"
    ))
    .into_response())
}

async fn create_note(State(state): State<AppState>, input: NewNote) -> Result<Response, AppError> {
    let backend = state.db.get_database_backend();
    let id = uuid::Uuid::new_v4();
    state
        .db
        .execute(Statement::from_sql_and_values(
            backend,
            format!(
                "INSERT INTO t_notes (id, title) VALUES ({}, {})",
                rwfw_core::sql::placeholder(backend, 1),
                rwfw_core::sql::placeholder(backend, 2)
            ),
            [id.into(), input.title.into()],
        ))
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    Ok(Redirect::to(&format!("/t/page?id={id}")).with_success("Saved"))
}

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Notes)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Notes)];
    let report = rwfw_core::migration::run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::boot(build_router, run_migrations).await
}

// --- a database per test -----------------------------------------------------------------

/// Two tests write the same row at once; each sees only its own.
#[rwfw_macros::test(app = app)]
async fn each_test_has_its_own_database_a(app: TestApp) {
    write_and_count(&app).await;
}

#[rwfw_macros::test(app = app)]
async fn each_test_has_its_own_database_b(app: TestApp) {
    write_and_count(&app).await;
}

async fn write_and_count(app: &TestApp) {
    app.assert_database_count("t_notes", 0).await;
    app.post("/t/notes")
        .form(&[("title", "Same title")])
        .await
        .assert_status(303);
    tokio::task::yield_now().await;
    app.assert_database_count("t_notes", 1).await;
}

#[test]
fn the_database_goes_with_the_app_even_after_a_panic() {
    let url = Arc::new(Mutex::new(None::<String>));
    let seen = url.clone();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rwfw_core::testing::__private::run(false, app, async move |app: TestApp| {
            *seen.lock().unwrap() = Some(app.database_url().to_string());
            assert!(exists(app.database_url()).await, "the database exists");
            panic!("the test fails");
        })
    }));
    assert!(outcome.is_err());
    let url = url.lock().unwrap().clone().expect("the test ran");
    let gone = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async { !exists(&url).await });
    assert!(gone, "{url} is still there");
}

/// Whether the test database at `url` is still there.
async fn exists(url: &str) -> bool {
    if url.starts_with("sqlite:") {
        let path = url
            .trim_start_matches("sqlite://")
            .split('?')
            .next()
            .unwrap()
            .to_string();
        return std::path::Path::new(&path).exists();
    }
    let (server, name) = url.rsplit_once('/').unwrap();
    let name = name.split('?').next().unwrap().to_string();
    let base = std::env::var(rwfw_core::testing::TEST_DATABASE_URL).unwrap();
    let db = rwfw_core::db::connect_url(&base).await.unwrap();
    let row = db
        .query_one(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT 1 AS one FROM pg_database WHERE datname = $1",
            [name.into()],
        ))
        .await
        .unwrap();
    let _ = (db.close().await, server);
    row.is_some()
}

/// The migrations of this module change from one boot to the next, as when a developer edits
/// one between two runs.
static EVOLVING: Mutex<Vec<(&'static str, &'static str)>> = Mutex::new(Vec::new());

struct Evolving;

#[async_trait::async_trait]
impl Module for Evolving {
    fn name(&self) -> &str {
        "evolving"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn migrations(&self) -> Vec<Migration> {
        EVOLVING
            .lock()
            .unwrap()
            .iter()
            .map(|(version, sql)| Migration::new(version, "step", sql))
            .collect()
    }
}

async fn run_evolving_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Evolving)];
    let report = rwfw_core::migration::run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn evolving_app(migrations: Vec<(&'static str, &'static str)>) -> TestApp {
    *EVOLVING.lock().unwrap() = migrations;
    // As a new test process would: the template is checked again.
    rwfw_core::testing::__private::forget_template(&run_evolving_migrations);
    TestApp::boot(
        async |config: AppConfig| {
            RwfwApp::new(config)
                .module(Box::new(Evolving))
                .build()
                .await
        },
        run_evolving_migrations,
    )
    .await
}

async fn columns(app: &TestApp, table: &str) -> Vec<String> {
    let db = app.db();
    let backend = db.get_database_backend();
    let sql = match backend {
        sea_orm::DatabaseBackend::Postgres => format!(
            "SELECT column_name AS name FROM information_schema.columns \
             WHERE table_name = '{table}' ORDER BY ordinal_position"
        ),
        _ => format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid"),
    };
    db.query_all(Statement::from_string(backend, sql))
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("", "name").unwrap())
        .collect()
}

#[rwfw_macros::test]
async fn the_template_follows_the_migrations() {
    const FIRST: &str = "CREATE TABLE evolving_a (id INTEGER PRIMARY KEY)";
    const EDITED: &str = "CREATE TABLE evolving_a (id INTEGER PRIMARY KEY, extra TEXT)";
    const SECOND: &str = "CREATE TABLE evolving_b (id INTEGER PRIMARY KEY)";

    let app = evolving_app(vec![("1", FIRST)]).await;
    assert_eq!(columns(&app, "evolving_a").await, ["id"]);
    drop(app);

    // A new migration is applied to the template.
    let app = evolving_app(vec![("1", FIRST), ("2", SECOND)]).await;
    assert_eq!(columns(&app, "evolving_b").await, ["id"]);
    drop(app);

    // An edited migration (another checksum) rebuilds it.
    let app = evolving_app(vec![("1", EDITED), ("2", SECOND)]).await;
    assert_eq!(columns(&app, "evolving_a").await, ["id", "extra"]);
    drop(app);

    // A migration the code no longer has rebuilds it too.
    let app = evolving_app(vec![("1", EDITED)]).await;
    assert!(columns(&app, "evolving_b").await.is_empty());
    assert_eq!(columns(&app, "evolving_a").await, ["id", "extra"]);
}

/// The migrations of two checkouts of one app (git worktrees): one has a migration the other
/// does not have yet.
static CHECKOUT: Mutex<Vec<(&'static str, &'static str)>> = Mutex::new(Vec::new());

struct Checkout;

#[async_trait::async_trait]
impl Module for Checkout {
    fn name(&self) -> &str {
        "checkout"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn migrations(&self) -> Vec<Migration> {
        CHECKOUT
            .lock()
            .unwrap()
            .iter()
            .map(|(version, sql)| Migration::new(version, "step", sql))
            .collect()
    }
}

async fn run_checkout_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Checkout)];
    let report = rwfw_core::migration::run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

/// The app of the checkout in `folder`, with these migrations.
async fn checkout_app(folder: &str, migrations: Vec<(&'static str, &'static str)>) -> TestApp {
    *CHECKOUT.lock().unwrap() = migrations;
    TestApp::builder()
        .manifest_dir(std::env::temp_dir().join(folder))
        .boot(
            async |config: AppConfig| {
                RwfwApp::new(config)
                    .module(Box::new(Checkout))
                    .build()
                    .await
            },
            run_checkout_migrations,
        )
        .await
}

#[rwfw_macros::test]
async fn each_checkout_of_an_app_has_its_own_template() {
    const FIRST: &str = "CREATE TABLE checkout_a (id INTEGER PRIMARY KEY)";
    const NEW: &str = "CREATE TABLE checkout_b (id INTEGER PRIMARY KEY)";

    let ahead = checkout_app("rwfw-checkout-ahead", vec![("1", FIRST), ("2", NEW)]).await;
    assert_eq!(columns(&ahead, "checkout_b").await, ["id"]);

    // The checkout without the new migration does not get it, and does not take it away
    // from the other one.
    let behind = checkout_app("rwfw-checkout-behind", vec![("1", FIRST)]).await;
    assert!(columns(&behind, "checkout_b").await.is_empty());
    let again = checkout_app("rwfw-checkout-ahead", vec![("1", FIRST), ("2", NEW)]).await;
    assert_eq!(columns(&again, "checkout_b").await, ["id"]);
    drop((ahead, behind, again));
}

// --- environment, CSRF, jar ----------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_app_runs_in_the_test_environment(app: TestApp) {
    // `env: test`: no livereload watcher for each test app.
    assert_eq!(app.get("/t/env").await.assert_ok().text(), "test");
    assert!(!app.config().is_development());
}

#[rwfw_macros::test(app = app)]
async fn csrf_is_sent_unless_asked_not_to(app: TestApp) {
    let response = app
        .post("/t/notes")
        .form(&[("title", "With the token")])
        .await
        .assert_status(303);
    assert!(
        response
            .header("location")
            .unwrap()
            .starts_with("/t/page?id=")
    );
    assert!(
        app.cookie("rwfw_csrf").is_some(),
        "the token went in the jar"
    );
}

#[rwfw_macros::test(app = app)]
async fn without_csrf_a_form_post_is_refused(app: TestApp) {
    app.post("/t/notes")
        .without_csrf()
        .form(&[("title", "No token")])
        .await
        .assert_forbidden();
    app.assert_database_count("t_notes", 0).await;
}

// --- clock ---------------------------------------------------------------------------------

async fn app_now(app: &TestApp) -> chrono::DateTime<chrono::Utc> {
    let text = app.get("/t/now").await.assert_ok().text();
    chrono::DateTime::parse_from_rfc3339(&text)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

fn close(a: chrono::DateTime<chrono::Utc>, b: chrono::DateTime<chrono::Utc>) -> bool {
    (a - b).num_seconds().abs() < 5
}

#[rwfw_macros::test(app = app)]
async fn the_clock_of_one_app_is_not_the_clock_of_another(app: TestApp) {
    let other = self::app().await;
    app.travel(chrono::Duration::days(30));

    assert!(close(
        app_now(&app).await,
        chrono::Utc::now() + chrono::Duration::days(30)
    ));
    assert!(close(app_now(&other).await, chrono::Utc::now()));
    // The body of the test runs inside the app's clock.
    assert!(close(rwfw_core::clock::now(), app.now()));

    app.freeze();
    let frozen = app.now();
    app.travel(chrono::Duration::minutes(1));
    assert_eq!(app_now(&app).await, frozen + chrono::Duration::minutes(1));
    app.travel_back();
    assert!(close(app_now(&app).await, chrono::Utc::now()));
}

// --- asserts -------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn html_asserts(app: TestApp) {
    app.post("/t/notes").form(&[("title", "Beta")]).await;
    app.post("/t/notes").form(&[("title", "Alpha")]).await;

    let page = app
        .get("/t/page")
        .await
        .assert_ok()
        .assert_see("<h1>Notes &amp; more</h1>")
        .assert_see_text("Notes & more")
        .assert_dont_see_text("var hidden")
        .assert_see_in_order(&["Alpha", "Beta"])
        .assert_select("ul#notes")
        .assert_select_count("li.note", 2)
        .assert_select_text("li.note", "Beta")
        .assert_dont_select("li.missing");
    let notes = page.select("#notes li");
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0].text(), "Alpha");
    assert_eq!(notes[0].attr("class"), Some("note"));
    assert_eq!(notes[0].name(), "li");

    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        page.assert_select_count("li.note", 3);
    }))
    .unwrap_err();
    let message = failure
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(message.contains("tests/testing.rs:"), "{message}");
    assert!(message.contains("expected 3 element(s)"), "{message}");
    assert!(message.contains("GET /t/page -> 200 OK"), "{message}");
}

#[rwfw_macros::test(app = app)]
async fn turbo_stream_asserts(app: TestApp) {
    let response = app
        .post("/t/stream")
        .accept_turbo_stream()
        .await
        .assert_ok()
        .assert_turbo_stream("append", "notes");
    let template = response.turbo_stream("append", "notes");
    let items = template.select("li#note-9");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].text(), "Streamed & shown");

    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        response.turbo_stream("replace", "notes");
    }))
    .unwrap_err();
    let message = failure
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(message.contains(r#"found ["append notes"]"#), "{message}");
}

#[rwfw_macros::test(app = app)]
async fn errors_and_flash_asserts(app: TestApp) {
    // A form posted from its page goes back with the errors (R12).
    app.post("/t/notes")
        .from("/t/page")
        .form(&[("title", "")])
        .await
        .assert_redirect("/t/page")
        .assert_errors(&["title"]);

    // An API gets them as 422 JSON.
    app.post("/t/notes")
        .json(&json!({ "title": "" }))
        .await
        .assert_unprocessable()
        .assert_errors(&["title"])
        .assert_json("/errors/title/0", "Title is required");

    let saved = app
        .post("/t/notes")
        .form(&[("title", "Kept")])
        .await
        .assert_no_errors()
        .assert_flash("success", "Saved");
    // Read, not taken: the row is still there for the next page.
    assert!(saved.carried().unwrap().flash.is_some());
    let db = app.db();
    let row = db
        .query_one(Statement::from_string(
            db.get_database_backend(),
            "SELECT COUNT(*) AS n FROM rwfw_flash WHERE data LIKE '%Saved%'".to_string(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get::<i64>("", "n").unwrap(), 1);
}

#[rwfw_macros::test(app = app)]
async fn database_asserts_compare_uuids_booleans_and_null(app: TestApp) {
    let response = app
        .post("/t/notes")
        .form(&[("title", "Typed")])
        .await
        .assert_status(303);
    let id = response
        .header("location")
        .unwrap()
        .trim_start_matches("/t/page?id=")
        .to_string();

    app.assert_database_has(
        "t_notes",
        json!({ "id": id, "title": "Typed", "done": false, "note": null }),
    )
    .await;
    app.assert_database_has("t_notes", json!({ "id": id.to_uppercase() }))
        .await;
    app.assert_database_missing("t_notes", json!({ "title": "Typed", "done": true }))
        .await;
    app.assert_database_missing("t_notes", json!({ "id": uuid::Uuid::new_v4().to_string() }))
        .await;
    app.assert_database_count("t_notes", 1).await;
}

#[rwfw_macros::test(app = app)]
async fn serve_runs_the_same_app_over_tcp(app: TestApp) {
    app.travel(chrono::Duration::days(2));
    let url = app.serve().await;
    let text = reqwest::get(format!("{url}/t/now"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let served = chrono::DateTime::parse_from_rfc3339(&text).unwrap();
    // Requests over TCP run inside the app's clock too.
    assert!(close(served.with_timezone(&chrono::Utc), app.now()));
}

#[rwfw_macros::test(flavor = "multi_thread")]
async fn a_test_without_the_app_is_a_plain_tokio_test() -> Result<(), String> {
    let handle = tokio::spawn(async { 2 + 2 });
    assert_eq!(handle.await.map_err(|error| error.to_string())?, 4);
    Ok(())
}
