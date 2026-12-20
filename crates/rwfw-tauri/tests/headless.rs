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

/// A stream of the blog's live list, open on `base`, after its `rwfw-open`. The page signs its
/// channel with the desktop's key of this run.
async fn open_stream(base: &str) -> reqwest::Response {
    let page = reqwest::get(format!("{base}/blog/posts"))
        .await
        .expect("GET /blog/posts")
        .text()
        .await
        .expect("the page");
    let marker = "<rwfw-stream channel=\"";
    let start = page.find(marker).expect("the list has an <x-stream>") + marker.len();
    let token = &page[start..start + page[start..].find('"').unwrap()];
    let mut stream = reqwest::Client::new()
        .get(format!("{base}/__rwfw/stream"))
        .query(&[("c", token)])
        .header("origin", base)
        .send()
        .await
        .expect("GET /__rwfw/stream");
    assert_eq!(stream.status().as_u16(), 200);
    let mut received = String::new();
    while !received.contains("event: rwfw-open") {
        let chunk = stream.chunk().await.expect("a chunk").expect("the stream");
        received.push_str(&String::from_utf8_lossy(&chunk));
    }
    stream
}

/// The server of a router alone has no bus to close: an open stream would hold its graceful
/// shutdown for good, and the shutdown stops waiting at its deadline.
#[tokio::test]
async fn an_open_stream_does_not_hold_the_shutdown() {
    let path = tempfile::NamedTempFile::new()
        .expect("temp db file")
        .into_temp_path();
    let db_url = format!("sqlite://{}?mode=rwc", path.to_string_lossy());
    let config = AppConfig::for_test(&db_url).expect("test config");
    rwfw_app::run_migrations(&config).await.expect("migrate");
    let handle = rwfw_tauri::serve_in_background_with(config, rwfw_app::build_router)
        .await
        .expect("boot server");
    let _stream = open_stream(&handle.base_url()).await;

    let started = std::time::Instant::now();
    tokio::time::timeout(std::time::Duration::from_secs(20), handle.shutdown())
        .await
        .expect("the shutdown ended");
    let took = started.elapsed();
    assert!(took >= rwfw_tauri::JOIN_DEADLINE, "{took:?}");
    assert!(took < rwfw_tauri::JOIN_DEADLINE * 2, "{took:?}");
}

/// The app's server closes its bus when the jobs stop: the stream ends with `renew`, and the
/// shutdown does not wait for the deadline.
#[tokio::test]
async fn the_apps_shutdown_ends_its_streams() {
    let path = tempfile::NamedTempFile::new()
        .expect("temp db file")
        .into_temp_path();
    let db_url = format!("sqlite://{}?mode=rwc", path.to_string_lossy());
    let config = AppConfig::for_test(&db_url).expect("test config");
    rwfw_app::run_migrations(&config).await.expect("migrate");
    let handle = rwfw_tauri::serve_app_in_background_with(config, rwfw_app::build_app)
        .await
        .expect("boot server");
    let mut stream = open_stream(&handle.base_url()).await;

    let started = std::time::Instant::now();
    let shutdown = tokio::spawn(handle.shutdown());
    let mut received = String::new();
    while let Ok(Some(chunk)) = stream.chunk().await {
        received.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(received.contains("\"reason\":\"renew\""), "{received}");
    shutdown.await.expect("the shutdown");
    assert!(
        started.elapsed() < rwfw_tauri::JOIN_DEADLINE,
        "{:?}",
        started.elapsed()
    );
}
