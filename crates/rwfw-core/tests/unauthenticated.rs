//! `AppError::Unauthenticated`, what `Authz` answers to nobody and to a user who has to confirm
//! the email: JSON for an API request, the redirect of `#[input]` for a browser's.

use axum::Router;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::MigrationReport;
use rwfw_core::module::Module;
use rwfw_core::testing::TestApp;

struct Pages;

#[async_trait::async_trait]
impl Module for Pages {
    fn name(&self) -> &str {
        "pages"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/nobody", get(nobody))
            .route("/pending", get(pending))
            .route("/worded", get(worded))
    }
}

async fn nobody() -> Result<(), AppError> {
    Err(AppError::Unauthenticated { pending: false })
}

async fn pending() -> Result<(), AppError> {
    Err(AppError::Unauthenticated { pending: true })
}

async fn worded() -> Result<(), AppError> {
    Err(AppError::Unauthenticated { pending: false }
        .message("Ask a manager for access.")
        .details(serde_json::json!({ "team": "design" })))
}

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Pages)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = rwfw_core::migration::run_pending_migrations(&db, &[]).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::boot(build_router, run_migrations).await
}

#[rwfw_macros::test(app = app)]
async fn nobody_gets_the_login_page_in_a_browser(app: TestApp) {
    // A page asked for by its address comes back to itself.
    let response = app
        .get("/pages/nobody?tab=2")
        .from("/pages/here")
        .send()
        .await;
    assert_eq!(response.status().as_u16(), 303);
    assert_eq!(
        response.header("location"),
        Some("/auth/login?return_to=%2Fpages%2Fnobody%3Ftab%3D2")
    );
    // A frame comes back to the page it is on, not to its own fragment.
    let response = app
        .get("/pages/nobody")
        .from("/pages/here")
        .header("turbo-frame", "results")
        .send()
        .await;
    assert_eq!(
        response.header("location"),
        Some("/auth/login?return_to=%2Fpages%2Fhere")
    );
}

#[rwfw_macros::test(app = app)]
async fn a_sentence_of_the_app_does_not_take_the_login_page_away(app: TestApp) {
    let response = app.get("/pages/worded").send().await;
    assert_eq!(response.status().as_u16(), 303);
    assert_eq!(
        response.header("location"),
        Some("/auth/login?return_to=%2Fpages%2Fworded")
    );
}

#[rwfw_macros::test(app = app)]
async fn nobody_gets_a_401_json_from_an_api_client(app: TestApp) {
    let response = app.get("/pages/nobody").accept_json().send().await;
    assert_eq!(response.status().as_u16(), 401);
    assert_eq!(response.json_value()["error"], "Unauthenticated");
    assert_eq!(response.json_value()["code"], "unauthorized");
}

#[rwfw_macros::test(app = app)]
async fn a_pending_user_gets_the_confirmation_page_or_a_403_json(app: TestApp) {
    let response = app.get("/pages/pending").send().await;
    assert_eq!(response.header("location"), Some("/auth/email/pending"));

    let response = app.get("/pages/pending").accept_json().send().await;
    assert_eq!(response.status().as_u16(), 403);
    assert_eq!(response.json_value()["error"], "email_not_confirmed");
    assert_eq!(response.json_value()["code"], "email_not_confirmed");
}
