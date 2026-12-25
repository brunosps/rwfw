//! `database.statement_timeout_ms`: Postgres's `statement_timeout` on the pools where the app's
//! code works, and on no other. Postgres only (`RWFW_TEST_DATABASE_URL`); on SQLite the tests
//! check that the setting is ignored.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::jobs::{Job, JobContext, JobError, job};
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::ScopedDb;
use rwfw_core::testing::TestApp;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde::{Deserialize, Serialize};

/// What `SHOW statement_timeout` said inside each job.
static SEEN_BY_JOBS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Probe;

impl Module for Probe {
    fn name(&self) -> &str {
        "probe"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/state", get(show_state))
            .route("/scoped", get(show_scoped))
            .route("/sleep", get(sleep))
            .route("/enqueue", post(enqueue))
    }
}

async fn show(db: &impl ConnectionTrait) -> Result<String, sea_orm::DbErr> {
    let row = db
        .query_one(Statement::from_string(
            DatabaseBackend::Postgres,
            "SHOW statement_timeout",
        ))
        .await?
        .expect("SHOW answers a row");
    row.try_get("", "statement_timeout")
}

async fn show_state(State(state): State<AppState>) -> Result<Json<String>, AppError> {
    Ok(Json(show(&state.db).await?))
}

async fn show_scoped(db: ScopedDb) -> Result<Json<String>, AppError> {
    Ok(Json(show(&db).await?))
}

async fn sleep(db: ScopedDb) -> Result<&'static str, AppError> {
    db.execute_unprepared("SELECT pg_sleep(2)").await?;
    Ok("slept")
}

async fn enqueue(State(state): State<AppState>, db: ScopedDb) -> Result<&'static str, AppError> {
    state.jobs.enqueue_in(&db, ShowLimit).await?;
    Ok("queued")
}

#[derive(Debug, Serialize, Deserialize)]
struct ShowLimit;

#[job(name = "test.show_limit")]
impl Job for ShowLimit {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let seen = show(ctx.db()).await?;
        SEEN_BY_JOBS.lock().unwrap().push(seen);
        Ok(())
    }
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Probe)).build().await
}

async fn migrate(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Probe)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn boot(limit: Option<u64>) -> TestApp {
    let mut builder = TestApp::builder();
    if let Some(ms) = limit {
        builder = builder.config("database.statement_timeout_ms", ms as i64);
    }
    builder.boot(build, migrate).await
}

fn postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == DatabaseBackend::Postgres
}

#[rwfw_macros::test]
async fn the_limit_is_on_the_runtime_pool_and_on_the_requests_transactions() {
    let app = boot(Some(250)).await;
    if !postgres(&app) {
        return;
    }
    assert_eq!(show(&app.state().db).await.unwrap(), "250ms");
    let scoped: String = app.get("/probe/scoped").send().await.assert_ok().json();
    assert_eq!(scoped, "250ms");
    let state: String = app.get("/probe/state").send().await.assert_ok().json();
    assert_eq!(state, "250ms");
}

#[rwfw_macros::test]
async fn the_migrations_and_the_commands_keep_no_limit() {
    let app = boot(Some(250)).await;
    if !postgres(&app) {
        return;
    }
    let login = rwfw_core::db::connect(app.config()).await.unwrap();
    assert_eq!(show(&login).await.unwrap(), "0");
    let _ = login.close().await;
}

#[rwfw_macros::test]
async fn without_the_setting_there_is_no_limit() {
    let app = boot(None).await;
    if !postgres(&app) {
        return;
    }
    assert_eq!(show(&app.state().db).await.unwrap(), "0");
    let scoped: String = app.get("/probe/scoped").send().await.assert_ok().json();
    assert_eq!(scoped, "0");
}

#[rwfw_macros::test]
async fn a_cancelled_statement_answers_503_and_logs_it() {
    let app = boot(Some(200)).await;
    if !postgres(&app) {
        return;
    }
    let logs = Logs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let response = app.get("/probe/sleep").send().await;
    response.assert_status(503);
    let text = logs.text();
    let line = text
        .lines()
        .find(|line| line.contains("rwfw::db") && line.contains("57014"))
        .unwrap_or_else(|| panic!("no log line for the cancelled statement:\n{text}"));
    assert!(line.contains("ERROR"), "{line}");
    assert!(line.contains("database.statement_timeout_ms"), "{line}");
}

#[rwfw_macros::test]
async fn a_job_gets_the_limit_on_its_db() {
    let app = boot(Some(250)).await;
    if !postgres(&app) {
        return;
    }
    SEEN_BY_JOBS.lock().unwrap().clear();
    let jobs = app.jobs();
    let _worker = jobs.start_worker().await;
    app.post("/probe/enqueue").await.assert_ok();
    jobs.wait_idle().await;
    assert_eq!(*SEEN_BY_JOBS.lock().unwrap(), ["250ms"]);
}

#[rwfw_macros::test]
async fn sqlite_ignores_the_limit() {
    let app = boot(Some(250)).await;
    if postgres(&app) {
        return;
    }
    app.get("/health").send().await.assert_ok();
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}
