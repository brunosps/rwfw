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
