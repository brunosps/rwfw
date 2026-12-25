//! R38 stage A: an `i18n::key!` that is in no catalog stops the boot, as a `t("literal")` does.
//!
//! This binary is its own `[[test]]`: the `inventory` holds the keys of the whole binary, so the
//! bad one would stop every app of another file.

use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::i18n;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::testing::TestApp;

fn the_keys_of_the_app() -> [&'static str; 2] {
    [
        i18n::key!("rwfw.locale.name"),
        i18n::key!("shop.not_in_any_catalog"),
    ]
}

async fn build(config: AppConfig) -> anyhow::Result<axum::Router> {
    RwfwApp::new(config).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = Vec::new();
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

#[rwfw_macros::test]
async fn a_key_of_the_rust_code_that_is_in_no_catalog_stops_the_boot() {
    assert_eq!(the_keys_of_the_app().len(), 2);
    let error = TestApp::builder()
        .try_boot(build, run_migrations)
        .await
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("i18n::key!(\"shop.not_in_any_catalog\")"),
        "{error}"
    );
    assert!(error.contains("i18n_key_check.rs"), "{error}");
    // The key the framework has is fine.
    assert!(!error.contains("rwfw.locale.name"), "{error}");
}
