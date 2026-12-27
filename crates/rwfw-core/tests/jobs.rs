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
    Enqueue, Enqueued, Failure, Job, JobContext, JobError, JobState, QueueError, job,
};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{Scope, ScopedDb};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};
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

/// Writes its label, then fails for good.
#[derive(Debug, Serialize, Deserialize)]
struct Spill;

#[job(name = "test.spill")]
impl Job for Spill {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, "spilled").await?;
        Err(JobError::fatal(anyhow::anyhow!("after the write")))
    }
}

/// Reads the tenant of its scope in the database, as a row-level security policy does.
#[derive(Debug, Serialize, Deserialize)]
struct TenantSetting;

#[job(name = "test.tenant_setting")]
impl Job for TenantSetting {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let setting = rwfw_core::scope::TENANT_SETTING;
        let row = sql!("SELECT current_setting({setting}, true) AS tenant")
            .one(ctx.db())
            .await?;
        let tenant: Option<String> = row.try_get("", "tenant")?;
        log(&ctx, &format!("tenant:{}", tenant.unwrap_or_default())).await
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
    jobs.handle()
        .enqueue(Flaky { succeed_on: 2 })
        .await
        .unwrap();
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
        .enqueue(Once {
            key: "a".into(),
            n: 1,
        })
        .await
        .unwrap();
    assert!(matches!(first, Enqueued::New(_)), "{first:?}");
    let second = jobs
        .handle()
        .enqueue(Once {
            key: "a".into(),
            n: 2,
        })
        .await
        .unwrap();
    assert_eq!(second, Enqueued::Duplicate(first.id().unwrap()));
    let other = jobs
        .handle()
        .enqueue(Once {
            key: "b".into(),
            n: 3,
        })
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
    assert!(format!("{error:#}").contains("never provided"), "{error:#}");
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
    jobs.perform(Record {
        label: "old".into(),
    })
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
    let line = out
        .lines()
        .find(|line| line.starts_with("default"))
        .unwrap();
    assert!(line.contains(" 1 "), "{out}");
}

#[rwfw_macros::test(app = app)]
async fn jobs_list_and_show_hide_sensitive_args(app: TestApp) {
    let jobs = app.jobs();
    let performed = jobs
        .perform(Secret {
            token: "hunter2".into(),
        })
        .await;
    performed.assert_dead();
    let id = performed.id().get().to_string();
    let list = command(&app, &["jobs:list", "--state", "dead"])
        .await
        .unwrap();
    assert!(list.contains("test.secret"), "{list}");
    assert!(!list.contains("hunter2"), "{list}");
    let show = command(&app, &["jobs:show", &id]).await.unwrap();
    assert!(show.contains("dead_reason"), "{show}");
    assert!(!show.contains("hunter2"), "{show}");
    // Its args left the row when it died, so it cannot come back.
    let refused = command(&app, &["jobs:retry", &id]).await.unwrap_err();
    assert!(
        refused.contains("is sensitive and its args are gone"),
        "{refused}"
    );
}

#[rwfw_macros::test(app = app)]
async fn jobs_retry_brings_a_dead_job_back(app: TestApp) {
    let jobs = app.jobs();
    let dead = jobs
        .perform(Doomed {
            label: "back".into(),
        })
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
        .enqueue(Once {
            key: "k".into(),
            n: 1,
        })
        .await
        .unwrap()
        .id()
        .unwrap();
    command(&app, &["jobs:cancel", &first.get().to_string()])
        .await
        .unwrap();
    let second = jobs
        .handle()
        .enqueue(Once {
            key: "k".into(),
            n: 2,
        })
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
        jobs.perform(Doomed {
            label: label.into(),
        })
        .await
        .assert_dead();
    }
    jobs.drain().await;
    let error = command(&app, &["jobs:retry", "--dead"]).await.unwrap_err();
    assert!(error.contains("needs --limit"), "{error}");
    let error = command(&app, &["jobs:retry", "--dead", "--limit", "2"])
        .await
        .unwrap_err();
    assert!(
        error.contains("3 dead jobs match; this retries 2"),
        "{error}"
    );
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
            .enqueue(Record {
                label: label.into(),
            })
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
    jobs.perform(Record {
        label: "old".into(),
    })
    .await
    .assert_completed();
    app.travel(chrono::Duration::hours(3));
    let error = command(
        &app,
        &["jobs:purge", "--state", "completed", "--before", "2h"],
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("1 completed jobs finished more than"),
        "{error}"
    );
    command(
        &app,
        &[
            "jobs:purge",
            "--state",
            "completed",
            "--before",
            "2h",
            "--yes",
        ],
    )
    .await
    .unwrap();
    jobs.assert_nothing_enqueued().await;
}

#[rwfw_macros::test(app = app)]
async fn an_unknown_flag_is_refused(app: TestApp) {
    let error = command(&app, &["jobs:list", "--sate", "dead"])
        .await
        .unwrap_err();
    assert!(error.contains("does not take `--sate`"), "{error}");
}

// --- the rules of a key, by the state of the first job ---------------------------------------

/// Run once with `n = 1`, it enqueues `again` under its own key, in its own transaction, and
/// logs what came back; with `n > 1`, it logs that it ran.
async fn reenter<J: Job>(ctx: &JobContext, rule: &str, n: u32, again: J) -> Result<(), JobError> {
    if n > 1 {
        return log(ctx, &format!("{rule}:{n}")).await;
    }
    let result = ctx.state().jobs.enqueue_in(ctx.db(), again).await?;
    let kind = match result {
        Enqueued::New(_) => "new",
        Enqueued::Duplicate(_) => "duplicate",
        Enqueued::Merged(_) => "merged",
        _ => "other",
    };
    log(ctx, &format!("{rule}:{n}:{kind}")).await
}

#[derive(Debug, Serialize, Deserialize)]
struct PendingProbe {
    id: u32,
    n: u32,
}

#[job(name = "test.pending_probe", unique = "pending", key = "{id}")]
impl Job for PendingProbe {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        reenter(
            &ctx,
            "pending",
            self.n,
            PendingProbe {
                id: 1,
                n: self.n + 1,
            },
        )
        .await
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ActiveProbe {
    id: u32,
    n: u32,
}

#[job(name = "test.active_probe", unique = "active", key = "{id}")]
impl Job for ActiveProbe {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        reenter(
            &ctx,
            "active",
            self.n,
            ActiveProbe {
                id: 1,
                n: self.n + 1,
            },
        )
        .await
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct DebounceProbe {
    id: u32,
    n: u32,
}

#[job(name = "test.debounce_probe", debounce = "1m", key = "{id}")]
impl Job for DebounceProbe {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        reenter(
            &ctx,
            "debounce",
            self.n,
            DebounceProbe {
                id: 1,
                n: self.n + 1,
            },
        )
        .await
    }
}

#[rwfw_macros::test(app = app)]
async fn while_one_runs_pending_takes_another_and_active_does_not(app: TestApp) {
    let jobs = app.jobs();
    jobs.handle()
        .enqueue(PendingProbe { id: 1, n: 1 })
        .await
        .unwrap();
    jobs.handle()
        .enqueue(ActiveProbe { id: 1, n: 1 })
        .await
        .unwrap();
    jobs.run_due().await.assert_ran(2).assert_all_completed();
    jobs.drain().await.assert_all_completed();
    let mut seen = labels(&app).await;
    seen.sort();
    assert_eq!(seen, ["active:1:duplicate", "pending:1:new", "pending:2"]);
}

#[rwfw_macros::test(app = app)]
async fn a_debounce_call_during_a_run_makes_a_new_job(app: TestApp) {
    let jobs = app.jobs();
    jobs.handle()
        .enqueue(DebounceProbe { id: 1, n: 1 })
        .await
        .unwrap();
    app.travel(chrono::Duration::seconds(61));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["debounce:1:new"]);
    jobs.run_due().await.assert_ran(0);
    app.travel(chrono::Duration::seconds(61));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["debounce:1:new", "debounce:2"]);
}

/// Freeze the app's clock on a whole second, so times read back from either database match.
fn freeze_on_a_second(app: &TestApp) -> chrono::DateTime<chrono::Utc> {
    use chrono::Timelike;
    app.freeze();
    let start = app.now().with_nanosecond(0).unwrap() + chrono::Duration::seconds(1);
    app.travel_to(start);
    start
}

#[rwfw_macros::test(app = app)]
async fn debounce_runs_at_most_max_wait_after_the_first_call(app: TestApp) {
    let jobs = app.jobs();
    let first = freeze_on_a_second(&app);
    // One call every 50 s: each would push the run a minute away, but max_wait (10 × 1m)
    // holds it at 10 minutes after the first call, where it runs with the args of that call.
    for n in 0..=12 {
        app.travel_to(first + chrono::Duration::seconds(50 * i64::from(n)));
        let result = jobs
            .handle()
            .enqueue(Settle { key: "k".into(), n })
            .await
            .unwrap();
        assert_eq!(result.is_new(), n == 0, "call {n}: {result:?}");
        let waiting = jobs.waiting::<Settle>().await;
        let run_at = waiting[0].info.run_at();
        let expected = (first + chrono::Duration::seconds(50 * i64::from(n) + 60))
            .min(first + chrono::Duration::minutes(10));
        assert_eq!(run_at, expected, "call {n}");
        let ran = jobs.run_due().await;
        assert_eq!(ran.len(), usize::from(n == 12), "call {n}");
    }
    assert_eq!(labels(&app).await, ["settle:k:12"]);
}

#[rwfw_macros::test(app = app)]
async fn the_tenant_is_part_of_the_key(app: TestApp) {
    let jobs = app.jobs();
    let in_tenant = |tenant: &str, n: u32| {
        Enqueue::new(Once {
            key: "same".into(),
            n,
        })
        .scope(Scope::new().tenant(tenant))
    };
    let a = jobs.handle().enqueue(in_tenant("a", 1)).await.unwrap();
    let b = jobs.handle().enqueue(in_tenant("b", 2)).await.unwrap();
    let again = jobs.handle().enqueue(in_tenant("a", 3)).await.unwrap();
    assert!(a.is_new() && b.is_new(), "{a:?} {b:?}");
    assert_eq!(again, Enqueued::Duplicate(a.id().unwrap()));
}

// --- throttle ---------------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct Spaced {
    id: u32,
    n: u32,
}

#[job(name = "test.spaced", throttle = "1m", key = "{id}")]
impl Job for Spaced {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &format!("spaced:{}", self.n)).await
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Dropped {
    id: u32,
    n: u32,
}

#[job(name = "test.dropped", throttle = "1m", throttle_drop, key = "{id}")]
impl Job for Dropped {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &format!("dropped:{}", self.n)).await
    }
}

/// The spike of the spec: calls at 0, 59.9, 60.1, 90, 119 and 120.5 s, with a worker that
/// runs what is due at each.
const SPIKE: [i64; 6] = [0, 59_900, 60_100, 90_000, 119_000, 120_500];

#[rwfw_macros::test(app = app)]
async fn throttle_merges_the_calls_of_a_window_into_the_next_slot(app: TestApp) {
    let jobs = app.jobs();
    let start = freeze_on_a_second(&app);
    let mut results = Vec::new();
    for (n, at) in SPIKE.iter().enumerate() {
        app.travel_to(start + chrono::Duration::milliseconds(*at));
        let result = jobs
            .handle()
            .enqueue(Spaced { id: 1, n: n as u32 })
            .await
            .unwrap();
        results.push(match result {
            Enqueued::New(_) => "new",
            Enqueued::Merged(_) => "merged",
            other => panic!("call {n}: {other:?}"),
        });
        jobs.run_due().await.assert_all_completed();
    }
    // 0 runs at once; 59.9 takes the slot at 60; 60.1 merges into it, and it runs; 90 takes
    // the slot at 120; 119 and 120.5 merge into it, and it runs at 120.5 with the last args.
    assert_eq!(results, ["new", "new", "merged", "new", "merged", "merged"]);
    assert_eq!(labels(&app).await, ["spaced:0", "spaced:2", "spaced:5"]);
    // The next call takes the slot after the last one's: 180.
    app.travel_to(start + chrono::Duration::seconds(121));
    assert!(
        jobs.handle()
            .enqueue(Spaced { id: 1, n: 6 })
            .await
            .unwrap()
            .is_new()
    );
    let waiting = jobs.waiting::<Spaced>().await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(
        waiting[0].info.run_at(),
        start + chrono::Duration::seconds(180)
    );
}

#[rwfw_macros::test(app = app)]
async fn throttle_drop_lets_one_call_in_per_window(app: TestApp) {
    let jobs = app.jobs();
    let start = freeze_on_a_second(&app);
    let mut results = Vec::new();
    for (n, at) in SPIKE.iter().enumerate() {
        app.travel_to(start + chrono::Duration::milliseconds(*at));
        let result = jobs
            .handle()
            .enqueue(Dropped { id: 1, n: n as u32 })
            .await
            .unwrap();
        results.push(match result {
            Enqueued::New(_) => "new".to_string(),
            Enqueued::Throttled { until } => {
                format!("throttled until {}", (until - start).num_milliseconds())
            }
            other => panic!("call {n}: {other:?}"),
        });
        jobs.run_due().await.assert_all_completed();
    }
    assert_eq!(results[0], "new");
    assert_eq!(results[1], "throttled until 60000");
    assert_eq!(results[2], "new");
    assert!(results[3].starts_with("throttled"), "{results:?}");
    assert!(results[4].starts_with("throttled"), "{results:?}");
    assert_eq!(
        labels(&app).await.first().map(String::as_str),
        Some("dropped:0")
    );
    assert!(labels(&app).await.contains(&"dropped:2".to_string()));
}

#[rwfw_macros::test(app = app)]
async fn throttle_drop_with_one_still_waiting_is_a_duplicate(app: TestApp) {
    let jobs = app.jobs();
    let first = jobs
        .handle()
        .enqueue(Dropped { id: 1, n: 1 })
        .await
        .unwrap();
    app.travel(chrono::Duration::seconds(61));
    let second = jobs
        .handle()
        .enqueue(Dropped { id: 1, n: 2 })
        .await
        .unwrap();
    assert_eq!(second, Enqueued::Duplicate(first.id().unwrap()));
    jobs.assert_enqueued_times::<Dropped>(1).await;
}

// --- after_dead -------------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct Guarded {
    key: String,
}

#[job(
    name = "test.guarded",
    unique = "pending",
    after_dead = "1h",
    key = "{key}"
)]
impl Job for Guarded {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!("broken account")))
    }
}

#[rwfw_macros::test(app = app)]
async fn after_dead_holds_the_key_for_its_window(app: TestApp) {
    let jobs = app.jobs();
    let dead = jobs.perform(Guarded { key: "7".into() }).await;
    dead.assert_dead_with("fatal");
    let held = jobs
        .handle()
        .enqueue(Guarded { key: "7".into() })
        .await
        .unwrap();
    let Enqueued::HeldByDead {
        dead: holder,
        until,
    } = held
    else {
        panic!("not held: {held:?}");
    };
    assert_eq!(holder, dead.id());
    assert!(until > app.now() + chrono::Duration::minutes(59), "{until}");
    // Another key is free.
    assert!(
        jobs.handle()
            .enqueue(Guarded { key: "8".into() })
            .await
            .unwrap()
            .is_new()
    );
    app.travel(chrono::Duration::minutes(61));
    assert!(
        jobs.handle()
            .enqueue(Guarded { key: "7".into() })
            .await
            .unwrap()
            .is_new()
    );
}

// --- what an enqueue refuses ------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn an_enqueue_refuses_a_long_key_and_a_queue_nothing_serves(app: TestApp) {
    let jobs = app.jobs();
    let error = jobs
        .handle()
        .enqueue(Once {
            key: "k".repeat(201),
            n: 1,
        })
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::KeyTooLong), "{error}");
    assert!(
        jobs.handle()
            .enqueue(Once {
                key: "k".repeat(200),
                n: 1
            })
            .await
            .unwrap()
            .is_new()
    );
    let error = jobs
        .handle()
        .enqueue(Enqueue::new(Record { label: "x".into() }).queue("nowhere"))
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::UnknownQueue(_)), "{error}");
}

/// Runs without a scope.
#[derive(Debug, Serialize, Deserialize)]
struct Sweep;

#[job(name = "test.sweep", unscoped = "test: every tenant")]
impl Job for Sweep {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &format!("sweep:{}", ctx.scope().is_unscoped())).await
    }
}

#[rwfw_macros::test(app = app)]
async fn an_unscoped_source_is_refused_and_an_unscoped_job_runs_without_a_scope(app: TestApp) {
    let jobs = app.jobs();
    let tx = Scope::unscoped("test: the admin")
        .begin(app.db())
        .await
        .unwrap();
    let error = jobs
        .handle()
        .enqueue_in(&tx, Record { label: "x".into() })
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::Unscoped(_)), "{error}");
    tx.rollback().await.unwrap();

    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    jobs.handle().enqueue_in(&tx, Sweep).await.unwrap();
    tx.commit().await.unwrap();
    jobs.assert_enqueued_where::<Sweep>(|_, info| info.tenant().is_none_or(str::is_empty))
        .await;
    jobs.run_due().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["sweep:true"]);
}

// --- transactions -----------------------------------------------------------------------------

/// The passes run a job as the worker does. On Postgres it runs in its transaction, so what a job
/// that fails wrote goes back with it; on SQLite each command commits, in the worker as here.
#[rwfw_macros::test(app = app)]
async fn a_job_that_fails_takes_its_writes_back_on_postgres(app: TestApp) {
    let jobs = app.jobs();
    jobs.handle().enqueue(Spill).await.unwrap();
    let ran = jobs.run_due().await;
    assert_eq!(ran.dead(), 1, "{:?}", ran.names());
    if app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres {
        assert!(labels(&app).await.is_empty());
    } else {
        assert_eq!(labels(&app).await, ["spilled"]);
    }
}

/// On Postgres the job's transaction carries the scope's settings, which row-level security
/// reads. SQLite has no settings.
#[rwfw_macros::test(app = app)]
async fn a_job_has_its_tenant_in_the_database_on_postgres(app: TestApp) {
    if app.db().get_database_backend() != sea_orm::DatabaseBackend::Postgres {
        return;
    }
    let jobs = app.jobs();
    let tx = Scope::new()
        .tenant("acme")
        .user("u1")
        .begin(app.db())
        .await
        .unwrap();
    jobs.handle().enqueue_in(&tx, TenantSetting).await.unwrap();
    tx.commit().await.unwrap();
    jobs.run_due().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["tenant:acme"]);
}

#[rwfw_macros::test(app = app)]
async fn a_scope_transaction_carries_its_tenant_and_a_rollback_leaves_no_job(app: TestApp) {
    let jobs = app.jobs();
    let tx = Scope::new()
        .tenant("acme")
        .user("u1")
        .begin(app.db())
        .await
        .unwrap();
    jobs.handle()
        .enqueue_in(
            &tx,
            Record {
                label: "gone".into(),
            },
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    jobs.assert_nothing_enqueued().await;

    let tx = Scope::new()
        .tenant("acme")
        .user("u1")
        .begin(app.db())
        .await
        .unwrap();
    jobs.handle().enqueue_in(&tx, WhoAmI).await.unwrap();
    tx.commit().await.unwrap();
    jobs.assert_enqueued_where::<WhoAmI>(|_, info| {
        info.tenant() == Some("acme") && info.user() == Some("u1")
    })
    .await;
    jobs.run_due().await.assert_all_completed();
    app.assert_database_has("job_log", json!({"label": "who", "tenant": "acme"}))
        .await;
}

#[rwfw_macros::test(app = app)]
async fn a_savepoint_rollback_drops_its_job(app: TestApp) {
    use sea_orm::TransactionTrait;
    let jobs = app.jobs();
    let tx = app.db().begin().await.unwrap();
    jobs.handle()
        .enqueue_in(
            &tx,
            Record {
                label: "kept".into(),
            },
        )
        .await
        .unwrap();
    let savepoint = tx.begin().await.unwrap();
    jobs.handle()
        .enqueue_in(
            &savepoint,
            Record {
                label: "dropped".into(),
            },
        )
        .await
        .unwrap();
    savepoint.rollback().await.unwrap();
    tx.commit().await.unwrap();
    jobs.drain().await.assert_ran(1);
    assert_eq!(labels(&app).await, ["kept"]);
}

#[rwfw_macros::test(app = app)]
async fn enqueue_many_joins_the_jobs_of_a_key(app: TestApp) {
    let jobs = app.jobs();
    let tx = Scope::new().begin(app.db()).await.unwrap();
    let results = jobs
        .handle()
        .enqueue_many_in(
            &tx,
            [
                Settle {
                    key: "k".into(),
                    n: 1,
                },
                Settle {
                    key: "j".into(),
                    n: 2,
                },
                Settle {
                    key: "k".into(),
                    n: 3,
                },
            ],
        )
        .await
        .unwrap();
    let onces = jobs
        .handle()
        .enqueue_many_in(
            &tx,
            [
                Once {
                    key: "o".into(),
                    n: 1,
                },
                Once {
                    key: "o".into(),
                    n: 2,
                },
            ],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(results[0].is_new() && results[1].is_new(), "{results:?}");
    assert_eq!(results[2], Enqueued::Merged(results[0].id().unwrap()));
    assert!(onces[0].is_new(), "{onces:?}");
    assert_eq!(onces[1], Enqueued::Duplicate(onces[0].id().unwrap()));
    app.travel(chrono::Duration::seconds(61));
    jobs.drain().await.assert_all_completed();
    let mut seen = labels(&app).await;
    seen.sort();
    assert_eq!(seen, ["once:o:1", "settle:j:2", "settle:k:3"]);
}

#[rwfw_macros::test(app = app)]
async fn status_and_cancel_reach_only_the_callers_tenant(app: TestApp) {
    let jobs = app.jobs();
    let id = jobs
        .handle()
        .enqueue(Enqueue::new(Record { label: "x".into() }).scope(Scope::new().tenant("a")))
        .await
        .unwrap()
        .id()
        .unwrap();
    let other = Scope::new().tenant("b").begin(app.db()).await.unwrap();
    assert!(jobs.handle().status_in(&other, id).await.unwrap().is_none());
    assert!(!jobs.handle().cancel_in(&other, id).await.unwrap());
    other.commit().await.unwrap();
    let none = Scope::new().begin(app.db()).await.unwrap();
    assert!(jobs.handle().status_in(&none, id).await.unwrap().is_none());
    none.commit().await.unwrap();

    let owner = Scope::new().tenant("a").begin(app.db()).await.unwrap();
    let info = jobs.handle().status_in(&owner, id).await.unwrap().unwrap();
    assert_eq!(info.state(), JobState::Available);
    assert!(jobs.handle().cancel_in(&owner, id).await.unwrap());
    owner.commit().await.unwrap();
    let admin = Scope::unscoped("test: the admin")
        .begin(app.db())
        .await
        .unwrap();
    let info = jobs.handle().status_in(&admin, id).await.unwrap().unwrap();
    assert_eq!(info.state(), JobState::Cancelled);
    admin.commit().await.unwrap();
    jobs.run_due().await.assert_ran(0);
}

// --- results ----------------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct Slow;

#[job(name = "test.slow", timeout = "100ms", attempts = 1)]
impl Job for Slow {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        tokio::time::sleep(Duration::from_secs(10)).await;
        log(&ctx, "slow").await
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Panics;

#[job(name = "test.panics", attempts = 2)]
impl Job for Panics {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        panic!("boom");
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Quits;

#[job(name = "test.quits")]
impl Job for Quits {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::cancel("not needed any more"))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Sleepy;

#[job(name = "test.sleepy", max_snoozes = 2, attempts = 1)]
impl Job for Sleepy {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::snooze(Duration::from_secs(1)))
    }
}

#[rwfw_macros::test(app = app)]
async fn a_timeout_drops_the_future(app: TestApp) {
    let jobs = app.jobs();
    let started = std::time::Instant::now();
    let performed = jobs.perform(Slow).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    performed.assert_dead_with("exhausted");
    assert_eq!(
        performed.info().unwrap().last_error(),
        Some("timed out after 100ms")
    );
    assert!(labels(&app).await.is_empty());
}

#[rwfw_macros::test(app = app)]
async fn a_panic_is_an_error_and_retries(app: TestApp) {
    let jobs = app.jobs();
    let performed = jobs.perform(Panics).await;
    performed.assert_retrying();
    let error = performed.info().unwrap().last_error().unwrap();
    assert!(error.starts_with("panicked: boom"), "{error}");
}

#[rwfw_macros::test(app = app)]
async fn a_job_cancels_itself(app: TestApp) {
    let performed = app.jobs().perform(Quits).await;
    performed.assert_cancelled();
}

#[rwfw_macros::test(app = app)]
async fn snoozes_past_max_snoozes_count_as_failures(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Sleepy).await.assert_snoozed();
    app.travel(chrono::Duration::seconds(2));
    jobs.run_due().await.assert_ran(1);
    app.travel(chrono::Duration::seconds(2));
    let ran = jobs.run_due().await;
    assert_eq!(ran.dead(), 1, "{ran:?}");
    let dead = jobs.waiting::<Sleepy>().await;
    assert!(dead.is_empty());
}

// --- expiry, names and args nobody knows ------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn expiry_counts_from_the_run_at(app: TestApp) {
    let jobs = app.jobs();
    jobs.handle()
        .enqueue(
            Enqueue::new(Record {
                label: "late".into(),
            })
            .delay(Duration::from_secs(2 * 3600))
            .expire_after(Duration::from_secs(3600)),
        )
        .await
        .unwrap();
    // Past the hour of expiry, but before the run_at: alive.
    app.travel(chrono::Duration::minutes(90));
    jobs.maintain().await;
    jobs.assert_enqueued_where::<Record>(|_, info| info.state() == JobState::Scheduled)
        .await;
    // An hour after the run_at, with no worker: dead.
    app.travel(chrono::Duration::minutes(91));
    jobs.maintain().await;
    jobs.assert_enqueued_where::<Record>(|_, info| {
        info.state() == JobState::Dead && info.dead_reason() == Some("expired")
    })
    .await;
}

async fn rename(app: &TestApp, from: &str, to: &str) {
    sql!("UPDATE rwfw_jobs SET name = {to} WHERE name = {from}")
        .execute(app.db())
        .await
        .unwrap();
}

#[rwfw_macros::test(app = app)]
async fn a_name_no_binary_knows_waits_then_dies_without_a_hook(app: TestApp) {
    let jobs = app.jobs();
    jobs.handle()
        .enqueue(Record { label: "x".into() })
        .await
        .unwrap();
    rename(&app, "test.record", "gone.job").await;
    jobs.run_due().await.assert_ran(0);
    app.travel(chrono::Duration::hours(25));
    jobs.maintain().await;
    let row = sql!("SELECT state, dead_reason FROM rwfw_jobs WHERE name = 'gone.job'")
        .one(app.db())
        .await
        .unwrap();
    assert_eq!(row.try_get::<String>("", "state").unwrap(), "dead");
    assert_eq!(
        row.try_get::<String>("", "dead_reason").unwrap(),
        "unknown_kind"
    );
    let hooks = sql!("SELECT COUNT(*) AS n FROM rwfw_jobs WHERE name = 'rwfw.dead_hook'")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(hooks, 0);
}

#[rwfw_macros::test(app = app)]
async fn args_that_do_not_decode_wait_then_die(app: TestApp) {
    let jobs = app.jobs();
    jobs.handle()
        .enqueue(Record { label: "x".into() })
        .await
        .unwrap();
    let args = r#"{"labl":"x"}"#;
    let update = if app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres {
        sql!("UPDATE rwfw_jobs SET args = CAST({args} AS jsonb)")
    } else {
        sql!("UPDATE rwfw_jobs SET args = {args}")
    };
    update.execute(app.db()).await.unwrap();
    for _ in 0..10 {
        jobs.run_due().await.assert_ran(1);
        app.travel(chrono::Duration::seconds(61));
    }
    let row = sql!("SELECT state, dead_reason, attempt FROM rwfw_jobs")
        .one(app.db())
        .await
        .unwrap();
    assert_eq!(row.try_get::<String>("", "state").unwrap(), "dead");
    assert_eq!(
        row.try_get::<String>("", "dead_reason").unwrap(),
        "undecodable"
    );
    jobs.run_due().await.assert_ran(0);
}

/// serde quotes the value it cannot read, and that value is the secret.
#[rwfw_macros::test(app = app)]
async fn a_sensitive_job_that_does_not_decode_keeps_its_data_out_of_the_error(app: TestApp) {
    let jobs = app.jobs();
    let shown = async |name: &str| {
        // A string where every job here wants an object.
        let args = r#""hunter2""#;
        let update = if app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres {
            sql!("UPDATE rwfw_jobs SET args = CAST({args} AS jsonb) WHERE name = {name}")
        } else {
            sql!("UPDATE rwfw_jobs SET args = {args} WHERE name = {name}")
        };
        update.execute(app.db()).await.unwrap();
        jobs.run_due().await.assert_ran(1);
        let row = sql!("SELECT last_error FROM rwfw_jobs WHERE name = {name}")
            .one(app.db())
            .await
            .unwrap();
        row.try_get::<String>("", "last_error").unwrap()
    };
    let label = "x".to_string();
    jobs.handle().enqueue(Record { label }).await.unwrap();
    let error = shown("test.record").await;
    assert!(error.contains("hunter2"), "{error}");
    let token = "x".to_string();
    jobs.handle().enqueue(Secret { token }).await.unwrap();
    let error = shown("test.secret").await;
    assert!(error.contains("do not decode"), "{error}");
    assert!(!error.contains("hunter2"), "{error}");
}

// --- a type written by hand -------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct Hand {
    label: String,
}

impl Job for Hand {
    const NAME: &'static str = "test.hand";

    fn options() -> rwfw_core::jobs::JobOptions {
        rwfw_core::jobs::JobOptions::default().attempts(1)
    }

    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::msg("no"))
    }

    async fn on_dead(self, ctx: JobContext, failure: Failure) -> Result<(), JobError> {
        log(
            &ctx,
            &format!("hand:{}:{}", self.label, failure.reason().as_str()),
        )
        .await
    }
}

rwfw_core::jobs::register!(Hand);

#[rwfw_macros::test(app = app)]
async fn a_type_written_by_hand_gets_its_hook(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Hand { label: "h".into() })
        .await
        .assert_dead_with("exhausted");
    jobs.drain().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["hand:h:exhausted"]);
}

#[rwfw_macros::test(app = app)]
async fn a_macro_type_without_on_dead_enqueues_no_hook(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Guarded { key: "1".into() })
        .await
        .assert_dead_with("fatal");
    jobs.drain().await.assert_ran(0);
}

// --- the brake --------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn the_brake_refuses_an_enqueue_past_max_backlog_but_not_a_hook() {
    let app = boot(TestApp::builder().config("jobs.max_backlog", 3)).await;
    let jobs = app.jobs();
    for n in 0..4 {
        jobs.handle()
            .enqueue(Record {
                label: format!("r{n}"),
            })
            .await
            .unwrap();
    }
    jobs.handle()
        .enqueue(Doomed { label: "d".into() })
        .await
        .unwrap();
    jobs.watch_once().await;
    let error = jobs
        .handle()
        .enqueue(Record {
            label: "more".into(),
        })
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::Backlog { .. }), "{error}");
    // The dead of a job in the full queue still writes its hook.
    jobs.drain().await;
    assert!(labels(&app).await.contains(&"dead:d:fatal".to_string()));
}

// --- two workers ------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn two_instances_run_each_job_once(app: TestApp) {
    let other = app.another_instance(build_router).await;
    let count: u32 = if app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres {
        2000
    } else {
        300
    };
    let jobs = app.jobs();
    let tx = Scope::new().begin(app.db()).await.unwrap();
    jobs.handle()
        .enqueue_many_in(
            &tx,
            (0..count).map(|n| Record {
                label: format!("{n}"),
            }),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let theirs = other.jobs();
    let _a = jobs.start_worker().await;
    let _b = theirs.start_worker().await;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let done = sql!("SELECT COUNT(*) AS n FROM rwfw_jobs WHERE state = 'completed'")
            .one(app.db())
            .await
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap();
        if done == i64::from(count) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{done} of {count} done"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    jobs.wait_idle().await;
    theirs.wait_idle().await;
    let row = sql!("SELECT COUNT(*) AS n, COUNT(DISTINCT label) AS d FROM job_log")
        .one(app.db())
        .await
        .unwrap();
    assert_eq!(row.try_get::<i64>("", "n").unwrap(), i64::from(count));
    assert_eq!(row.try_get::<i64>("", "d").unwrap(), i64::from(count));
    let max = sql!("SELECT MAX(attempt) AS m FROM rwfw_jobs")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i32>("", "m")
        .unwrap();
    assert_eq!(max, 1);
}

// --- Postgres only ----------------------------------------------------------------------------

fn on_postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres
}

#[rwfw_macros::test(app = app)]
async fn the_notice_goes_out_at_the_commit(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let tx = Scope::new().begin(app.db()).await.unwrap();
    app.jobs()
        .handle()
        .enqueue_in(&tx, Record { label: "x".into() })
        .await
        .unwrap();
    bus.settle().await;
    bus.assert_not_delivered("rwfw.jobs");
    tx.commit().await.unwrap();
    bus.wait_for("rwfw.jobs").await;
}

#[rwfw_macros::test(app = app)]
async fn concurrent_enqueues_of_one_key_leave_one_job(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let jobs = app.jobs().handle().clone();
    let mut set = tokio::task::JoinSet::new();
    for n in 0..20 {
        let jobs = jobs.clone();
        set.spawn(async move {
            jobs.enqueue(Once {
                key: "same".into(),
                n,
            })
            .await
        });
    }
    let mut new = 0;
    while let Some(result) = set.join_next().await {
        if result.unwrap().unwrap().is_new() {
            new += 1;
        }
    }
    assert_eq!(new, 1);
    app.jobs().assert_enqueued_times::<Once>(1).await;
}

// --- the shutdown -----------------------------------------------------------------------------

static STUBBORN_STARTED: AtomicUsize = AtomicUsize::new(0);
static POLITE_STARTED: AtomicUsize = AtomicUsize::new(0);

/// Ignores the shutdown: it is aborted at the deadline.
#[derive(Debug, Serialize, Deserialize)]
struct Stubborn;

#[job(name = "test.stubborn", attempts = 1)]
impl Job for Stubborn {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        STUBBORN_STARTED.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(())
    }
}

/// Stops when told, with an error.
#[derive(Debug, Serialize, Deserialize)]
struct Polite;

#[job(name = "test.polite", attempts = 1)]
impl Job for Polite {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        POLITE_STARTED.fetch_add(1, Ordering::SeqCst);
        ctx.cancelled().await;
        Err(JobError::msg("stopped halfway"))
    }
}

async fn until_started(counter: &AtomicUsize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while counter.load(Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the job never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn row_of(app: &TestApp, name: &str) -> (String, i64, i64) {
    let row = sql!("SELECT state, attempt, releases FROM rwfw_jobs WHERE name = {name}")
        .one(app.db())
        .await
        .unwrap();
    (
        row.try_get::<String>("", "state").unwrap(),
        i64::from(row.try_get::<i32>("", "attempt").unwrap()),
        i64::from(row.try_get::<i32>("", "releases").unwrap()),
    )
}

#[rwfw_macros::test(app = app)]
async fn a_shutdown_gives_running_jobs_back_without_spending_an_attempt(app: TestApp) {
    STUBBORN_STARTED.store(0, Ordering::SeqCst);
    POLITE_STARTED.store(0, Ordering::SeqCst);
    let jobs = app.jobs();
    jobs.handle().enqueue(Stubborn).await.unwrap();
    jobs.handle().enqueue(Polite).await.unwrap();
    let worker = jobs.start_worker().await;
    until_started(&STUBBORN_STARTED).await;
    until_started(&POLITE_STARTED).await;
    let started = std::time::Instant::now();
    let released = worker.shutdown(Duration::from_millis(300)).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(released.len(), 2, "{released:?}");
    // Both had one attempt: a spent one would make them dead.
    assert_eq!(
        row_of(&app, "test.stubborn").await,
        ("available".into(), 0, 1)
    );
    assert_eq!(
        row_of(&app, "test.polite").await,
        ("available".into(), 0, 1)
    );
}
