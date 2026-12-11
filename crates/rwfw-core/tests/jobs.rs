//! R19: the job queue on the test's database. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`. The real table, the real runner and the app's clock, through
//! `app.jobs()`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::jobs::{
    Enqueue, Enqueued, Failure, Job, JobContext, JobError, JobState, job,
};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{Scope, ScopedDb};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use serde::{Deserialize, Serialize};
use sea_orm::ConnectionTrait;
use serde_json::json;

struct Shop;

#[async_trait::async_trait]
impl Module for Shop {
    fn name(&self) -> &str {
        "shop"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612110201",
            "create_job_log",
            "CREATE TABLE job_log (id BIGSERIAL PRIMARY KEY, label TEXT NOT NULL, \
             tenant TEXT NOT NULL DEFAULT '')",
            "CREATE TABLE job_log (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL, \
             tenant TEXT NOT NULL DEFAULT '')",
        )]
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/record/{label}", post(record))
            .route("/record/{label}/fail", post(record_fail))
    }
}

async fn record(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(label): Path<String>,
) -> Result<StatusCode, AppError> {
    state.jobs.enqueue_in(&db, Record { label }).await?;
    Ok(StatusCode::CREATED)
}

async fn record_fail(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(label): Path<String>,
) -> Result<StatusCode, AppError> {
    state.jobs.enqueue_in(&db, Record { label }).await?;
    Err(AppError::BadRequest("no".into()))
}

async fn log(ctx: &JobContext, label: &str) -> Result<(), JobError> {
    sql!("INSERT INTO job_log (label) VALUES ({label})")
        .execute(ctx.db())
        .await?;
    Ok(())
}

/// Writes its label.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Record {
    label: String,
}

#[job(name = "test.record")]
impl Job for Record {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &self.label).await
    }
}

/// Fails until its attempt `succeed_on`.
#[derive(Debug, Serialize, Deserialize)]
struct Flaky {
    succeed_on: u32,
}

#[job(name = "test.flaky", attempts = 3, backoff = "10s", backoff_max = "1m")]
impl Job for Flaky {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        if ctx.attempt() < self.succeed_on {
            return Err(JobError::msg(format!("attempt {} failed", ctx.attempt())));
        }
        log(&ctx, "flaky").await
    }
}

/// Dies at once, and its `on_dead` writes a row.
#[derive(Debug, Serialize, Deserialize)]
struct Doomed {
    label: String,
}

#[job(name = "test.doomed")]
impl Job for Doomed {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!("never works")))
    }

    async fn on_dead(self, ctx: JobContext, failure: Failure) -> Result<(), JobError> {
        let label = format!("dead:{}:{}", self.label, failure.reason().as_str());
        log(&ctx, &label).await
    }
}

/// One waiting job per key.
#[derive(Debug, Serialize, Deserialize)]
struct Once {
    key: String,
    n: u32,
}

#[job(name = "test.once", unique = "pending", key = "{key}")]
impl Job for Once {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &format!("once:{}:{}", self.key, self.n)).await
    }
}

/// The last args win, after a quiet minute.
#[derive(Debug, Serialize, Deserialize)]
struct Settle {
    key: String,
    n: u32,
}

#[job(name = "test.settle", debounce = "1m", key = "{key}")]
impl Job for Settle {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &format!("settle:{}:{}", self.key, self.n)).await
    }
}

/// Snoozes once.
#[derive(Debug, Serialize, Deserialize)]
struct Later;

static LATER_RUNS: AtomicUsize = AtomicUsize::new(0);

#[job(name = "test.later")]
impl Job for Later {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        if LATER_RUNS.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(JobError::snooze(Duration::from_secs(30)));
        }
        log(&ctx, "later").await
    }
}

/// Writes the tenant it runs with.
#[derive(Debug, Serialize, Deserialize)]
struct WhoAmI;

#[job(name = "test.who_am_i")]
impl Job for WhoAmI {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let tenant = ctx.scope().tenant_id().unwrap_or("").to_string();
        let label = "who";
        sql!("INSERT INTO job_log (label, tenant) VALUES ({label}, {tenant})")
            .execute(ctx.db())
            .await?;
        Ok(())
    }
}

/// Uses a service the app provides.
#[derive(Debug, Serialize, Deserialize)]
struct Greet;

trait Greeter: Send + Sync {
    fn greet(&self) -> String;
}

struct Real;
impl Greeter for Real {
    fn greet(&self) -> String {
        "real".into()
    }
}

struct Fake;
impl Greeter for Fake {
    fn greet(&self) -> String {
        "fake".into()
    }
}

#[job(name = "test.greet")]
impl Job for Greet {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let greeter = ctx.get::<Arc<dyn Greeter>>()?;
        log(&ctx, &greeter.greet()).await
    }
}

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config)
        .module(Box::new(Shop))
        .provide::<Arc<dyn Greeter>>(Arc::new(Real))
        .build()
        .await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Shop)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    boot(TestApp::builder()).await
}

async fn boot(builder: TestAppBuilder) -> TestApp {
    builder.boot(build_router, run_migrations).await
}

async fn labels(app: &TestApp) -> Vec<String> {
    sql!("SELECT label FROM job_log ORDER BY id")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("", "label").unwrap())
        .collect()
}

#[rwfw_macros::test(app = app)]
async fn a_job_enqueued_by_a_request_runs(app: TestApp) {
    let jobs = app.jobs();
    app.post("/shop/record/hello").await.assert_status(201);
    jobs.assert_enqueued_where::<Record>(|job, _| job.label == "hello")
        .await;
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["hello"]);
    jobs.run_due().await.assert_ran(0);
}

#[rwfw_macros::test(app = app)]
async fn a_failed_request_leaves_no_job(app: TestApp) {
    let jobs = app.jobs();
    app.post("/shop/record/nope/fail").await.assert_status(400);
    if app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres {
        jobs.assert_nothing_enqueued().await;
    } else {
        // On SQLite the request's connection commits each command, and the job stays, as the
        // data does.
        jobs.assert_enqueued::<Record>().await;
    }
}

#[rwfw_macros::test(app = app)]
async fn a_failing_job_retries_after_its_backoff_then_completes(app: TestApp) {
    let jobs = app.jobs();
    jobs.handle().enqueue(Flaky { succeed_on: 2 }).await.unwrap();
    jobs.run_due().await.assert_ran(1);
    let waiting = jobs.waiting::<Flaky>().await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].info.state(), JobState::Scheduled);
    assert_eq!(waiting[0].info.last_error(), Some("attempt 1 failed"));
    jobs.run_due().await.assert_ran(0);
    app.travel(chrono::Duration::seconds(30));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["flaky"]);
}

#[rwfw_macros::test(app = app)]
async fn the_last_attempt_dies(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Flaky { succeed_on: 99 })
        .attempt(1)
        .await
        .assert_retrying();
    jobs.perform(Flaky { succeed_on: 99 })
        .attempt(3)
        .await
        .assert_dead_with("exhausted");
}

#[rwfw_macros::test(app = app)]
async fn a_fatal_job_dies_and_its_on_dead_runs(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Doomed { label: "x".into() })
        .await
        .assert_dead_with("fatal");
    // The hook runs as a job of its own.
    jobs.drain().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["dead:x:fatal"]);
}

#[rwfw_macros::test(app = app)]
async fn unique_pending_keeps_one_waiting_job(app: TestApp) {
    let jobs = app.jobs();
    let first = jobs
        .handle()
        .enqueue(Once { key: "a".into(), n: 1 })
        .await
        .unwrap();
    assert!(matches!(first, Enqueued::New(_)), "{first:?}");
    let second = jobs
        .handle()
        .enqueue(Once { key: "a".into(), n: 2 })
        .await
        .unwrap();
    assert_eq!(second, Enqueued::Duplicate(first.id().unwrap()));
    let other = jobs
        .handle()
        .enqueue(Once { key: "b".into(), n: 3 })
        .await
        .unwrap();
    assert!(matches!(other, Enqueued::New(_)), "{other:?}");
    jobs.assert_enqueued_times::<Once>(2).await;
    jobs.drain().await.assert_all_completed();
    let mut seen = labels(&app).await;
    seen.sort();
    assert_eq!(seen, ["once:a:1", "once:b:3"]);
}

#[rwfw_macros::test(app = app)]
async fn debounce_keeps_the_last_args(app: TestApp) {
    let jobs = app.jobs();
    for n in 1..=5 {
        jobs.handle()
            .enqueue(Settle { key: "k".into(), n })
            .await
            .unwrap();
    }
    jobs.assert_enqueued_times::<Settle>(1).await;
    jobs.run_due().await.assert_ran(0);
    app.travel(chrono::Duration::seconds(61));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["settle:k:5"]);
}

#[rwfw_macros::test(app = app)]
async fn a_snoozed_job_runs_later_without_spending_an_attempt(app: TestApp) {
    LATER_RUNS.store(0, Ordering::SeqCst);
    let jobs = app.jobs();
    jobs.perform(Later).await.assert_snoozed();
    jobs.run_due().await.assert_ran(0);
    app.travel(chrono::Duration::seconds(31));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["later"]);
}

#[rwfw_macros::test(app = app)]
async fn the_job_runs_with_the_tenant_it_was_enqueued_with(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Enqueue::new(WhoAmI).scope(Scope::new().tenant("acme")))
        .await
        .assert_completed();
    app.assert_database_has("job_log", json!({"label": "who", "tenant": "acme"}))
        .await;
}

#[rwfw_macros::test(app = app)]
async fn a_service_comes_from_the_app(app: TestApp) {
    app.jobs().perform(Greet).await.assert_completed();
    assert_eq!(labels(&app).await, ["real"]);
}

#[rwfw_macros::test]
async fn a_test_swaps_a_service_for_a_fake() {
    let app = boot(TestApp::builder().provide::<Arc<dyn Greeter>>(Arc::new(Fake))).await;
    app.jobs().perform(Greet).await.assert_completed();
    assert_eq!(labels(&app).await, ["fake"]);
}

#[rwfw_macros::test]
async fn a_fake_of_a_type_the_app_never_provided_fails_the_boot() {
    let error = TestApp::builder()
        .provide(String::from("nothing"))
        .try_boot(build_router, run_migrations)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("never provided"),
        "{error:#}"
    );
}

#[rwfw_macros::test(app = app)]
async fn a_worker_runs_the_jobs_in_the_background(app: TestApp) {
    let jobs = app.jobs();
    let _worker = jobs.start_worker().await;
    for label in ["a", "b", "c"] {
        app.post(&format!("/shop/record/{label}"))
            .await
            .assert_status(201);
    }
    jobs.wait_idle().await;
    let mut seen = labels(&app).await;
    seen.sort();
    assert_eq!(seen, ["a", "b", "c"]);
}

#[rwfw_macros::test(app = app)]
async fn the_maintenance_purges_finished_jobs_after_their_retention(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Record { label: "old".into() })
        .await
        .assert_completed();
    jobs.maintain().await;
    jobs.assert_enqueued::<Record>().await;
    app.travel(chrono::Duration::hours(25));
    jobs.maintain().await;
    jobs.assert_not_enqueued::<Record>().await;
}

#[rwfw_macros::test(app = app)]
async fn health_shows_the_role_and_the_worker(app: TestApp) {
    let response = app.get("/health").await.assert_ok();
    let body: serde_json::Value = response.json();
    assert_eq!(body["role"], "all");
    assert_eq!(body["jobs"]["worker"], "off");
}

#[rwfw_macros::test(app = app)]
async fn a_watch_round_runs(app: TestApp) {
    let jobs = app.jobs();
    jobs.handle()
        .enqueue(Record { label: "x".into() })
        .await
        .unwrap();
    jobs.watch_once().await;
    let stats = jobs.handle().stats().await.unwrap();
    assert!(!stats.is_empty());
}

// --- the jobs:* commands ---------------------------------------------------------------------

/// A sensitive job that always fails at once.
#[derive(Debug, Serialize, Deserialize)]
struct Secret {
    token: String,
}

#[job(name = "test.secret", sensitive, attempts = 1)]
impl Job for Secret {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::msg("no"))
    }
}

/// `<app> __rwfw <args>`, on the app's clock: what it printed, or the error with it.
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

#[rwfw_macros::test(app = app)]
async fn jobs_status_shows_each_queue(app: TestApp) {
    app.jobs()
        .handle()
        .enqueue(Record { label: "x".into() })
        .await
        .unwrap();
    let out = command(&app, &["jobs:status"]).await.unwrap();
    assert!(out.contains("QUEUE"), "{out}");
    let line = out.lines().find(|line| line.starts_with("default")).unwrap();
    assert!(line.contains(" 1 "), "{out}");
}

#[rwfw_macros::test(app = app)]
async fn jobs_list_and_show_hide_sensitive_args(app: TestApp) {
    let jobs = app.jobs();
    let performed = jobs
        .perform(Secret { token: "hunter2".into() })
        .await;
    performed.assert_dead();
    let id = performed.id().get().to_string();
    let list = command(&app, &["jobs:list", "--state", "dead"]).await.unwrap();
    assert!(list.contains("test.secret"), "{list}");
    assert!(!list.contains("hunter2"), "{list}");
    let show = command(&app, &["jobs:show", &id]).await.unwrap();
    assert!(show.contains("dead_reason"), "{show}");
    assert!(!show.contains("hunter2"), "{show}");
    // Its args left the row when it died, so it cannot come back.
    let refused = command(&app, &["jobs:retry", &id]).await.unwrap_err();
    assert!(refused.contains("is sensitive and its args are gone"), "{refused}");
}

#[rwfw_macros::test(app = app)]
async fn jobs_retry_brings_a_dead_job_back(app: TestApp) {
    let jobs = app.jobs();
    let dead = jobs
        .perform(Doomed { label: "back".into() })
        .await;
    dead.assert_dead();
    let id = dead.id().get().to_string();
    let refused = command(&app, &["jobs:retry", &id]).await.unwrap_err();
    assert!(refused.contains("has its on_dead pending"), "{refused}");
    jobs.drain().await.assert_all_completed();
    command(&app, &["jobs:retry", &id]).await.unwrap();
    let waiting = jobs.waiting::<Doomed>().await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].info.state(), JobState::Available);
    assert_eq!(waiting[0].info.attempt(), 0);
    assert_eq!(waiting[0].info.last_error(), None);
}

#[rwfw_macros::test(app = app)]
async fn jobs_retry_refuses_a_key_another_job_holds(app: TestApp) {
    let jobs = app.jobs();
    let first = jobs
        .handle()
        .enqueue(Once { key: "k".into(), n: 1 })
        .await
        .unwrap()
        .id()
        .unwrap();
    command(&app, &["jobs:cancel", &first.get().to_string()])
        .await
        .unwrap();
    let second = jobs
        .handle()
        .enqueue(Once { key: "k".into(), n: 2 })
        .await
        .unwrap()
        .id()
        .unwrap();
    let refused = command(&app, &["jobs:retry", &first.get().to_string()])
        .await
        .unwrap_err();
    assert!(
        refused.contains(&format!(
            "job #{} cannot be retried: job #{} with the same key",
            first.get(),
            second.get()
        )),
        "{refused}"
    );
}

#[rwfw_macros::test(app = app)]
async fn jobs_retry_dead_needs_a_limit_and_a_yes(app: TestApp) {
    let jobs = app.jobs();
    for label in ["a", "b", "c"] {
        jobs.perform(Doomed { label: label.into() })
            .await
            .assert_dead();
    }
    jobs.drain().await;
    let error = command(&app, &["jobs:retry", "--dead"]).await.unwrap_err();
    assert!(error.contains("needs --limit"), "{error}");
    let error = command(&app, &["jobs:retry", "--dead", "--limit", "2"])
        .await
        .unwrap_err();
    assert!(error.contains("3 dead jobs match; this retries 2"), "{error}");
    assert!(error.contains("--yes"), "{error}");
    command(&app, &["jobs:retry", "--dead", "--limit", "2", "--yes"])
        .await
        .unwrap();
    assert_eq!(jobs.waiting::<Doomed>().await.len(), 2);
}

#[rwfw_macros::test(app = app)]
async fn jobs_cancel_by_name_cancels_the_waiting_ones(app: TestApp) {
    let jobs = app.jobs();
    for label in ["a", "b"] {
        jobs.handle()
            .enqueue(Record { label: label.into() })
            .await
            .unwrap();
    }
    let out = command(&app, &["jobs:cancel", "--name", "test.record"])
        .await
        .unwrap();
    assert!(out.contains("Cancelled 2 waiting jobs"), "{out}");
    jobs.run_due().await.assert_ran(0);
}

#[rwfw_macros::test(app = app)]
async fn a_paused_queue_is_not_claimed_until_resumed(app: TestApp) {
    let jobs = app.jobs();
    command(&app, &["jobs:pause", "default", "--reason", "deploy"])
        .await
        .unwrap();
    jobs.handle()
        .enqueue(Record { label: "p".into() })
        .await
        .unwrap();
    jobs.run_due().await.assert_ran(0);
    app.travel(chrono::Duration::seconds(30));
    let status = command(&app, &["jobs:status"]).await.unwrap();
    assert!(status.contains("drained"), "{status}");
    assert!(status.contains("(deploy)"), "{status}");
    command(&app, &["jobs:resume", "default"]).await.unwrap();
    jobs.run_due().await.assert_ran(1).assert_all_completed();
}

#[rwfw_macros::test(app = app)]
async fn jobs_purge_deletes_old_finished_jobs_with_a_yes(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Record { label: "old".into() })
        .await
        .assert_completed();
    app.travel(chrono::Duration::hours(3));
    let error = command(
        &app,
        &["jobs:purge", "--state", "completed", "--before", "2h"],
    )
    .await
    .unwrap_err();
    assert!(error.contains("1 completed jobs finished more than"), "{error}");
    command(
        &app,
        &["jobs:purge", "--state", "completed", "--before", "2h", "--yes"],
    )
    .await
    .unwrap();
    jobs.assert_nothing_enqueued().await;
}

#[rwfw_macros::test(app = app)]
async fn an_unknown_flag_is_refused(app: TestApp) {
    let error = command(&app, &["jobs:list", "--sate", "dead"]).await.unwrap_err();
    assert!(error.contains("does not take `--sate`"), "{error}");
}
