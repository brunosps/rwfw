//! R31: the features on the test's database. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.

use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::jobs::{Job, JobContext, JobError};
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::TestApp;
use sea_orm::ConnectionTrait;

rwfw_core::feature! {
    /// The new checkout,
    /// with the address on the same page.
    pub NEW_CHECKOUT = "new-checkout", default: false;
    /// The search.
    SEARCH = "search", default: true;
}

const TEMPLATES: &[(&str, &str)] = &[
    (
        "flip.html.j2",
        "{{ before }} {{ after }} {% if feature('new-checkout') %}on{% else %}off{% endif %}",
    ),
    ("unknown.html.j2", "{% if feature('nope') %}on{% endif %}"),
];

struct Shop;

#[async_trait::async_trait]
impl Module for Shop {
    fn name(&self) -> &str {
        "shop"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/flags", get(flags))
            .route("/flip", post(flip))
            .route("/unknown", get(unknown))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        TEMPLATES
    }
}

fn word(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

async fn flags(State(state): State<AppState>) -> String {
    format!(
        "{} {}",
        word(state.features.on(NEW_CHECKOUT)),
        word(state.features.on(SEARCH))
    )
}

fn page(state: &AppState, name: &str, ctx: minijinja::Value) -> Response {
    match state.view.render_to_string(name, ctx) {
        Ok(html) => Html(html).into_response(),
        Err(error) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("{error:#}"),
        )
            .into_response(),
    }
}

/// Reads the feature, changes it, and reads it again, here and in the template.
async fn flip(State(state): State<AppState>) -> Response {
    let before = state.features.on(NEW_CHECKOUT);
    state
        .features
        .set(NEW_CHECKOUT, !before, None)
        .await
        .unwrap();
    let after = state.features.on(NEW_CHECKOUT);
    page(
        &state,
        "shop/flip.html.j2",
        minijinja::context! { before => word(before), after => word(after) },
    )
}

async fn unknown(State(state): State<AppState>) -> Response {
    page(&state, "shop/unknown.html.j2", minijinja::context! {})
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Shop)).build().await
}

/// Reads the feature, changes it, and reads it again, in one attempt.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Flip;

static FLIPPED: std::sync::Mutex<Vec<(bool, bool)>> = std::sync::Mutex::new(Vec::new());

#[rwfw_macros::job(name = "test.flip")]
impl Job for Flip {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let features = &ctx.state().features;
        let before = features.on(NEW_CHECKOUT);
        features
            .set(NEW_CHECKOUT, !before, None)
            .await
            .map_err(JobError::fatal)?;
        let after = features.on(NEW_CHECKOUT);
        FLIPPED.lock().unwrap().push((before, after));
        Ok(())
    }
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Shop)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn without_the_table(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let report = run_migrations(config).await?;
    let db = rwfw_core::db::connect(config).await?;
    db.execute_unprepared("DROP TABLE rwfw_features").await?;
    let _ = db.close().await;
    Ok(report)
}

async fn with_a_broken_table(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let report = without_the_table(config).await?;
    let db = rwfw_core::db::connect(config).await?;
    db.execute_unprepared("CREATE TABLE rwfw_features (name TEXT)")
        .await?;
    let _ = db.close().await;
    Ok(report)
}

async fn boot() -> TestApp {
    TestApp::boot(build, run_migrations).await
}

async fn read(app: &TestApp) -> String {
    app.get("/shop/flags").await.assert_ok().text()
}

/// Wait for the task that follows the changes, well under its 30 s.
async fn eventually(app: &TestApp, expected: &str) {
    for _ in 0..100 {
        if read(app).await == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(read(app).await, expected);
}

/// A row written behind the app's back, as another process or an old version left it.
async fn insert(app: &TestApp, name: &str, enabled: bool) {
    let at = Sql::now();
    sql!("INSERT INTO rwfw_features (name, enabled, changed_at) VALUES ({name}, {enabled}, {at})")
        .execute(app.db())
        .await
        .unwrap();
}

async fn rows(app: &TestApp) -> Vec<String> {
    sql!("SELECT name FROM rwfw_features ORDER BY name")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("", "name").unwrap())
        .collect()
}

/// `<app> __rwfw <args>`: what it printed, or the error with it.
async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let config = app.config().clone();
    let mut out = Vec::new();
    let result = app
        .clock()
        .scope(rwfw_core::command::run_with(
            &args,
            &config,
            run_migrations,
            Vec::new,
            &mut out,
        ))
        .await;
    let text = String::from_utf8(out).unwrap();
    match result {
        Ok(()) => Ok(text),
        Err(error) => Err(format!("{text}{error:#}")),
    }
}

#[rwfw_macros::test(app = boot)]
async fn the_code_counts_until_a_change_and_again_after_a_reset(app: TestApp) {
    assert_eq!(read(&app).await, "off on");
    let features = &app.state().features;
    features
        .set(NEW_CHECKOUT, true, Some("approved"))
        .await
        .unwrap();
    features.set(SEARCH, false, None).await.unwrap();
    assert_eq!(read(&app).await, "on off");
    features.reset(NEW_CHECKOUT).await.unwrap();
    features.reset(SEARCH).await.unwrap();
    assert_eq!(read(&app).await, "off on");
    assert!(rows(&app).await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn a_request_keeps_the_value_it_started_with(app: TestApp) {
    app.post("/shop/flip")
        .await
        .assert_ok()
        .assert_see("off off off");
    app.post("/shop/flip")
        .await
        .assert_ok()
        .assert_see("on on on");
}

/// The only test that runs `Flip`: `FLIPPED` is the process's.
#[rwfw_macros::test(app = boot)]
async fn an_attempt_of_a_job_keeps_the_value_it_started_with(app: TestApp) {
    for _ in 0..2 {
        app.state().jobs.enqueue_in(app.db(), Flip).await.unwrap();
        app.jobs().drain().await.assert_all_completed();
    }
    assert_eq!(*FLIPPED.lock().unwrap(), [(false, false), (true, true)]);
}

#[rwfw_macros::test(app = boot)]
async fn reading_a_feature_asks_the_database_nothing(app: TestApp) {
    app.set_feature(NEW_CHECKOUT, true).await;
    app.get("/shop/flags")
        .await
        .assert_ok()
        .assert_see("on on")
        .assert_queries_at_most(0);
}

#[rwfw_macros::test(app = boot)]
async fn a_name_nobody_declared_fails_the_page(app: TestApp) {
    app.get("/shop/unknown")
        .await
        .assert_status(500)
        .assert_see("nope")
        .assert_see("new-checkout, search");
}

#[rwfw_macros::test(app = boot)]
async fn the_commands_change_and_list(app: TestApp) {
    let list = command(&app, &["features:list"]).await.unwrap();
    assert!(list.contains("new-checkout  off    code"), "{list}");
    assert!(
        list.contains("The new checkout, with the address on the same page."),
        "{list}"
    );

    let on = command(
        &app,
        &[
            "features:on",
            "new-checkout",
            "search",
            "--reason",
            "approved",
        ],
    )
    .await
    .unwrap();
    assert!(on.contains("new-checkout: off -> on"), "{on}");
    assert!(on.contains("search: on -> on"), "{on}");
    let list = command(&app, &["features:list"]).await.unwrap();
    assert!(list.contains("new-checkout  on     command"), "{list}");
    assert!(list.contains("approved"), "{list}");

    let off = command(&app, &["features:off", "search"]).await.unwrap();
    assert!(off.contains("search: on -> off"), "{off}");
    let reset = command(&app, &["features:reset", "search"]).await.unwrap();
    assert!(reset.contains("search: off -> on"), "{reset}");
    assert_eq!(rows(&app).await, ["new-checkout"]);
}

#[rwfw_macros::test(app = boot)]
async fn the_commands_refuse_a_name_nobody_declared_and_a_bad_reason(app: TestApp) {
    for what in ["features:on", "features:off"] {
        let error = command(&app, &[what, "new-checkout", "nope"])
            .await
            .unwrap_err();
        assert!(error.contains("`nope`"), "{error}");
        assert!(error.contains("new-checkout, search"), "{error}");
    }
    let error = command(&app, &["features:reset", "nope"])
        .await
        .unwrap_err();
    assert!(error.contains("`nope`"), "{error}");
    for reason in ["x".repeat(501), "two\nlines".to_string()] {
        let error = command(&app, &["features:on", "search", "--reason", &reason])
            .await
            .unwrap_err();
        assert!(error.contains("the reason"), "{error}");
    }
    assert!(rows(&app).await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn a_row_left_behind_is_listed_and_reset(app: TestApp) {
    insert(&app, "old-thing", true).await;
    let list = command(&app, &["features:list"]).await.unwrap();
    let line = list
        .lines()
        .find(|line| line.starts_with("old-thing"))
        .unwrap_or_else(|| panic!("{list}"));
    assert!(line.ends_with("not declared"), "{line}");
    assert_eq!(read(&app).await, "off on");
    command(&app, &["features:reset", "old-thing"])
        .await
        .unwrap();
    assert!(rows(&app).await.is_empty());
}

/// The notice was lost, or came from another process: the next reading brings the value. A gap
/// asks for that reading at once, as the 30 s would.
#[rwfw_macros::test(app = boot)]
async fn a_reading_brings_what_no_notice_told(app: TestApp) {
    let bus = app.bus().await;
    insert(&app, "new-checkout", true).await;
    assert_eq!(read(&app).await, "off on");
    bus.gap().await;
    eventually(&app, "on on").await;
}

#[rwfw_macros::test(app = boot)]
async fn on_postgres_a_change_reaches_the_other_instance(app: TestApp) {
    if app.db().get_database_backend() != sea_orm::DatabaseBackend::Postgres {
        return;
    }
    let other = app.another_instance(build).await;
    assert_eq!(read(&other).await, "off on");
    command(&app, &["features:on", "new-checkout"])
        .await
        .unwrap();
    eventually(&other, "on on").await;
    app.state().features.set(SEARCH, false, None).await.unwrap();
    eventually(&other, "on off").await;
}

#[rwfw_macros::test]
async fn without_the_table_the_code_counts() {
    let app = TestApp::boot(build, without_the_table).await;
    assert_eq!(read(&app).await, "off on");
    let error = app
        .state()
        .features
        .set(NEW_CHECKOUT, true, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("`migrate`"), "{error}");
    let error = command(&app, &["features:list"]).await.unwrap_err();
    assert!(error.contains("`migrate`"), "{error}");
}

#[rwfw_macros::test]
async fn a_reading_that_fails_at_the_boot_stops_it() {
    let error = TestApp::builder()
        .try_boot(build, with_a_broken_table)
        .await
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("could not read the features"), "{error}");
}

/// The database fails after the boot: the last values stay.
#[rwfw_macros::test(app = boot)]
async fn a_reading_that_fails_later_keeps_the_values(app: TestApp) {
    let bus = app.bus().await;
    app.set_feature(NEW_CHECKOUT, true).await;
    app.db()
        .execute_unprepared("DROP TABLE rwfw_features")
        .await
        .unwrap();
    bus.gap().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(read(&app).await, "on on");
}

/// Turning a feature off in a hurry does not depend on the bus.
#[rwfw_macros::test(app = boot)]
async fn on_postgres_the_command_works_without_the_bus(app: TestApp) {
    if app.db().get_database_backend() != sea_orm::DatabaseBackend::Postgres {
        return;
    }
    let config = app
        .config()
        .clone()
        .with_override("bus.listen_url", "postgres://nobody:x@127.0.0.1:1/nothing")
        .unwrap();
    let args = ["features:off", "search"].map(str::to_string);
    let mut out = Vec::new();
    rwfw_core::command::run_with(&args, &config, run_migrations, Vec::new, &mut out)
        .await
        .unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("The bus does not answer"), "{out}");
    assert!(out.contains("search: on -> off"), "{out}");
    assert_eq!(rows(&app).await, ["search"]);
}
