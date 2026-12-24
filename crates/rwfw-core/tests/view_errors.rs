//! A template that does not render: its detail is on the page in development and only in the
//! log elsewhere, where the page is a plain 500.

use axum::Router;
use axum::response::Response;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::testing::TestApp;
use rwfw_core::view::View;
use serde_json::json;

struct Broken;

#[async_trait::async_trait]
impl Module for Broken {
    fn name(&self) -> &str {
        "brk"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new().route(declare("/page"), get(page))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[("page.html.j2", "<p>{{ \"zzz\" | duration_ms }}</p>")]
    }
}

async fn page(v: View) -> Response {
    v.render("brk/page", json!({}))
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Broken)).build().await
}

async fn migrate(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Broken)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

#[tokio::test]
async fn development_shows_the_detail() {
    // The harness keeps `env: test`; the app is built with the config it is given, here
    // changed to development.
    let app = TestApp::builder()
        .boot(
            async |config| build(config.with_override("env", "development")?).await,
            migrate,
        )
        .await;
    let response = app.get("/brk/page").send().await;
    assert_eq!(response.status().as_u16(), 500);
    let text = response.text();
    assert!(text.contains("Template error"), "{text}");
    assert!(text.contains("duration"), "{text}");
}

#[tokio::test]
async fn production_and_test_show_a_plain_500() {
    for env in ["production", "test"] {
        let app = TestApp::builder()
            .boot(
                async |config| build(config.with_override("env", env)?).await,
                migrate,
            )
            .await;
        let response = app.get("/brk/page").send().await;
        assert_eq!(response.status().as_u16(), 500, "{env}");
        let text = response.text();
        assert!(text.contains("Internal server error"), "{env}: {text}");
        assert!(!text.contains("Template error"), "{env}: {text}");
        assert!(!text.contains("duration"), "{env}: {text}");
        assert!(!text.contains("zzz"), "{env}: {text}");
    }
}
