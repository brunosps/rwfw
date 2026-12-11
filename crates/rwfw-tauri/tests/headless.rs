//! Headless boot test (no GUI, no external services): boot
//! the dogfood app (`rwfw-app`) through `serve_in_background_with` against a temp SQLite DB, hit `/health`, then shut down.
//! Runs under a plain `cargo test -p rwfw-tauri` (default features, no Tauri).

use rwfw_core::config::AppConfig;

#[tokio::test]
async fn serves_health_then_shuts_down() {
    let path = tempfile::NamedTempFile::new()
        .expect("temp db file")
        .into_temp_path();
    let db_url = format!("sqlite://{}?mode=rwc", path.to_string_lossy());
    let config = AppConfig::for_test(&db_url).expect("test config");

    rwfw_app::run_migrations(&config).await.expect("migrate");
    let handle = rwfw_tauri::serve_in_background_with(config, rwfw_app::build_router)
        .await
        .expect("boot server");

    assert_ne!(handle.addr().port(), 0, "an ephemeral port was bound");

    let base = handle.base_url();
    let res = reqwest::get(format!("{base}/health"))
        .await
        .expect("GET /health");
    assert_eq!(res.status().as_u16(), 200);
    let body: serde_json::Value = res.json().await.expect("json body");
    assert_eq!(body["status"], "ok");

    handle.shutdown().await;
}

#[tokio::test]
async fn serves_the_app_with_its_worker_then_stops_the_jobs() {
    let path = tempfile::NamedTempFile::new()
        .expect("temp db file")
        .into_temp_path();
    let db_url = format!("sqlite://{}?mode=rwc", path.to_string_lossy());
    let config = AppConfig::for_test(&db_url).expect("test config");

    rwfw_app::run_migrations(&config).await.expect("migrate");
    let handle = rwfw_tauri::serve_app_in_background_with(config, rwfw_app::build_app)
        .await
        .expect("boot server");

    let base = handle.base_url();
    let body: serde_json::Value = reqwest::get(format!("{base}/health"))
        .await
        .expect("GET /health")
        .json()
        .await
        .expect("json body");
    assert_eq!(body["role"], "all");
    assert_eq!(body["jobs"]["worker"], "running");

    let released = handle.stop_jobs(rwfw_tauri::SHUTDOWN).await;
    assert!(released.is_empty(), "no job was running: {released:?}");
    // A second stop finds nothing left.
    assert!(handle.stop_jobs(rwfw_tauri::SHUTDOWN).await.is_empty());
    handle.shutdown().await;
}
