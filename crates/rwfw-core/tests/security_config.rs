//! `security:` that does not read stops the boot; a missing section is the defaults.

use axum::Router;
use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::testing::TestApp;

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).build().await
}

async fn migrate(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = run_pending_migrations(&db, &[]).await;
    let _ = db.close().await;
    report
}

#[tokio::test]
async fn a_hsts_of_the_wrong_type_stops_the_boot_and_names_the_field() {
    let result = TestApp::builder()
        .config("security.hsts", "sim")
        .try_boot(build, migrate)
        .await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(
        error.contains("config `security` is invalid: `hsts`"),
        "{error}"
    );
}

#[tokio::test]
async fn a_headers_flag_of_the_wrong_type_stops_the_boot() {
    let result = TestApp::builder()
        .config("security.headers_enabled", "maybe")
        .try_boot(build, migrate)
        .await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("`headers_enabled`"), "{error}");
}

#[tokio::test]
async fn without_the_section_the_app_boots_with_the_defaults() {
    let app = TestApp::builder().boot(build, migrate).await;
    app.get("/health").send().await.assert_ok();
}
