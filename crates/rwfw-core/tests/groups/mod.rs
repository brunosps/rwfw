//! What `jobs_chains.rs` and `jobs_batches.rs` share: the app, its job log and the jobs they
//! chain and batch.
#![allow(dead_code)]

use axum::Router;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::jobs::{Job, JobContext, JobError, job};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};

pub struct Shop;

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
    }
}

pub async fn log(ctx: &JobContext, label: &str) -> Result<(), JobError> {
    let tenant = ctx.scope().tenant_id().unwrap_or("").to_string();
    sql!("INSERT INTO job_log (label, tenant) VALUES ({label}, {tenant})")
        .execute(ctx.db())
        .await?;
    Ok(())
}

/// Writes its label.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Record {
    pub label: String,
}

#[job(name = "test.record")]
impl Job for Record {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &self.label).await
    }
}

/// A step: logs where it stands in its chain.
#[derive(Debug, Serialize, Deserialize)]
pub struct Step {
    pub label: String,
}

#[job(name = "test.step", attempts = 1)]
impl Job for Step {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let place = match ctx.chain() {
            Some(chain) => format!("{}/{}", chain.step, chain.remaining),
            None => "-".into(),
        };
        let batch = ctx.batch_id().is_some();
        log(&ctx, &format!("{}@{place}:{batch}", self.label)).await
    }
}

/// Dies at once.
#[derive(Debug, Serialize, Deserialize)]
pub struct Fail {
    pub label: String,
}

#[job(name = "test.fail", attempts = 1)]
impl Job for Fail {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!("broken {}", self.label)))
    }
}

/// Cancels itself and still answers `Ok`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Stubborn {
    pub label: String,
}

#[job(name = "test.stubborn", attempts = 1)]
impl Job for Stubborn {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        ctx.state()
            .jobs
            .cancel_in(ctx.db(), ctx.id())
            .await
            .map_err(JobError::fatal)?;
        log(&ctx, &format!("stubborn:{}", self.label)).await
    }
}

/// Runs without a scope.
#[derive(Debug, Serialize, Deserialize)]
pub struct Sweep;

#[job(name = "test.sweep", unscoped = "test: every tenant")]
impl Job for Sweep {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &format!("sweep:{}", ctx.scope().is_unscoped())).await
    }
}

/// Its args must not outlive it.
#[derive(Debug, Serialize, Deserialize)]
pub struct Secret {
    pub token: String,
}

#[job(name = "test.secret", sensitive, attempts = 1)]
impl Job for Secret {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, "secret").await
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Once {
    pub key: String,
}

#[job(name = "test.once", unique = "active", key = "{key}")]
impl Job for Once {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &format!("once:{}", self.key)).await
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Pending {
    pub key: String,
}

#[job(name = "test.pending", unique = "pending", key = "{key}")]
impl Job for Pending {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, "pending").await
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Settle {
    pub key: String,
}

#[job(name = "test.settle", debounce = "1m", key = "{key}")]
impl Job for Settle {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, "settle").await
    }
}

pub async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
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

/// Dies at once, and its `on_dead` writes a row.
#[derive(Debug, Serialize, Deserialize)]
pub struct Hooked;

#[job(name = "test.hooked", attempts = 1)]
impl Job for Hooked {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!("hooked")))
    }

    async fn on_dead(
        self,
        ctx: JobContext,
        _failure: rwfw_core::jobs::Failure,
    ) -> Result<(), JobError> {
        log(&ctx, "hooked-dead").await
    }
}

/// Answers that it is not needed.
#[derive(Debug, Serialize, Deserialize)]
pub struct Quit;

#[job(name = "test.quit", attempts = 1)]
impl Job for Quit {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::cancel("not needed"))
    }
}

/// Makes a chain and a batch in its own transaction, then fails: on Postgres they go back with it.
#[derive(Debug, Serialize, Deserialize)]
pub struct Spawner;

#[job(name = "test.spawner", attempts = 1)]
impl Job for Spawner {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        use rwfw_core::jobs::{Batch, Chain};
        let jobs = &ctx.state().jobs;
        jobs.chain_in(
            ctx.db(),
            Chain::new().then(note("child")).then(note("child2")),
        )
        .await
        .map_err(JobError::fatal)?;
        jobs.batch_in(
            ctx.db(),
            Batch::new("spawned").add(note("kid")).then(note("then")),
        )
        .await
        .map_err(JobError::fatal)?;
        Err(JobError::fatal(anyhow::anyhow!("after spawning")))
    }
}

pub async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Shop)).build().await
}

pub async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Shop)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

pub async fn app() -> TestApp {
    boot(TestApp::builder()).await
}

pub async fn boot(builder: TestAppBuilder) -> TestApp {
    builder.boot(build_router, run_migrations).await
}

pub fn postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres
}

pub async fn labels(app: &TestApp) -> Vec<String> {
    sql!("SELECT label FROM job_log ORDER BY id")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("", "label").unwrap())
        .collect()
}

/// How many rows of `rwfw_jobs` match `condition` (SQL, written for both databases).
pub async fn count(app: &TestApp, condition: &str) -> i64 {
    let text = format!("SELECT COUNT(*) AS n FROM rwfw_jobs WHERE {condition}");
    let statement = sea_orm::Statement::from_string(app.db().get_database_backend(), text);
    app.db()
        .query_one(statement)
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap()
}

/// The counters of a batch row, read straight from the table.
#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub total: i64,
    pub pending: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub finished: bool,
    pub cancel_asked: bool,
    pub caught: bool,
}

pub async fn batch_row(app: &TestApp, id: &str) -> Option<Row> {
    let row = sql!(
        "SELECT total, pending, completed, failed, cancelled,
                CAST(CASE WHEN finished_at IS NULL THEN 0 ELSE 1 END AS BIGINT) AS finished,
                CAST(CASE WHEN cancelled_at IS NULL THEN 0 ELSE 1 END AS BIGINT) AS cancel_asked,
                CAST(CASE WHEN caught_at IS NULL THEN 0 ELSE 1 END AS BIGINT) AS caught
           FROM rwfw_job_batches WHERE id = {id}"
    )
    .optional(app.db())
    .await
    .unwrap()?;
    let int = |name: &str| row.try_get::<i64>("", name).unwrap();
    Some(Row {
        total: int("total"),
        pending: int("pending"),
        completed: int("completed"),
        failed: int("failed"),
        cancelled: int("cancelled"),
        finished: int("finished") == 1,
        cancel_asked: int("cancel_asked") == 1,
        caught: int("caught") == 1,
    })
}

/// A callback or a member that logs its label.
pub fn note(label: &str) -> Record {
    Record {
        label: label.into(),
    }
}

/// The members that ended or wait and are not counted.
pub fn uncounted(app: &TestApp) -> &'static str {
    if postgres(app) {
        "batch_id IS NOT NULL AND NOT batch_counted"
    } else {
        "batch_id IS NOT NULL AND batch_counted = 0"
    }
}
