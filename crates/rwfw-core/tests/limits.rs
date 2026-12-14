//! R21: the rate limits and the client's address on the test's database. SQLite by default;
//! Postgres with `RWFW_TEST_DATABASE_URL`. The `database` driver on both (the `auto` of SQLite
//! is `memory`, which a test below covers on its own), on the app's clock.

use axum::Router;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use chrono::{DateTime, Utc};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::client_ip::ClientIp;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::limits::{self, By, Fail, Limits};
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::schedule::Units;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::ConnectionTrait;

struct Api;

#[async_trait::async_trait]
impl Module for Api {
    fn name(&self) -> &str {
        "api"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/hit/{name}/{key}", post(hit))
            .route("/undo/{key}", post(hit_and_undo))
            .route("/check/{key}", get(check))
            .route("/reset/{key}", post(reset))
            .route("/ip", get(ip))
            .route("/ip/hit", post(hit_by_ip))
            .merge(
                Router::new()
                    .route("/limited", get(|| async { "in" }).post(|| async { "in" }))
                    .route_layer(limits::layer("test.layer.ip", By::Ip)),
            )
    }

    fn limits(&self, l: &mut Limits) {
        l.rate("test.hits", 3, 1.minutes());
        l.rate("test.closed", 2, 1.minutes()).on_error(Fail::Closed);
        l.rate("test.secret", 2, 1.minutes()).sensitive();
        l.rate("test.layer.ip", 2, 1.minutes());
        l.rate("test.ip", 1, 1.minutes());
    }
}

async fn hit(
    State(state): State<AppState>,
    Path((name, key)): Path<(String, String)>,
) -> Result<&'static str, AppError> {
    let _ = state.limits.rate(&name).hit(&key).await?;
    Ok("ok")
}

async fn hit_and_undo(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> Result<&'static str, AppError> {
    let hit = state.limits.rate("test.hits").hit(&key).await?;
    hit.undo().await;
    Ok("given back")
}

async fn check(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> Result<&'static str, AppError> {
    state.limits.rate("test.hits").check(&key).await?;
    Ok("free")
}

async fn reset(State(state): State<AppState>, Path(key): Path<String>) -> &'static str {
    state.limits.rate("test.hits").reset(&key).await;
    "reset"
}

async fn ip(ip: ClientIp) -> String {
    format!("{} {}", ip.source().as_str(), ip.key().unwrap_or("-"))
}

async fn hit_by_ip(State(state): State<AppState>, ip: ClientIp) -> Result<&'static str, AppError> {
    let _ = state.limits.rate("test.ip").hit_ip(&ip).await?;
    Ok("ok")
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Api)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Api)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-14T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// The test app on the `database` driver, with the clock frozen at `start()`.
async fn boot() -> TestApp {
    boot_with(TestApp::builder()).await
}

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    let app = builder
        .config("limits.driver", "database")
        .boot(build, run_migrations)
        .await;
    app.freeze();
    app.travel_to(start());
    app
}

fn on_postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres
}

async fn rows(app: &TestApp, name: &str) -> Vec<String> {
    sql!("SELECT key FROM rwfw_rate_limits WHERE name = {name} ORDER BY key")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("", "key").unwrap())
        .collect()
}

#[rwfw_macros::test(app = boot)]
async fn a_burst_passes_then_one_per_interval(app: TestApp) {
    for _ in 0..3 {
        app.post("/api/hit/test.hits/ana").await.assert_ok();
    }
    app.post("/api/hit/test.hits/ana")
        .await
        .assert_status(429)
        .assert_header("retry-after", "20")
        .assert_json("/error", "Too many requests. Try again in 20 s.");
    // Another key has its own slots.
    app.post("/api/hit/test.hits/bia").await.assert_ok();
    app.travel(chrono::Duration::seconds(19));
    app.post("/api/hit/test.hits/ana").await.assert_status(429);
    app.travel(chrono::Duration::seconds(1));
    // The refusal this instance remembers is capped at 5 s, so the next hit goes to the table.
    app.travel(chrono::Duration::seconds(5));
    app.post("/api/hit/test.hits/ana").await.assert_ok();
    assert_eq!(rows(&app, "test.hits").await, ["ana", "bia"]);
}

#[rwfw_macros::test(app = boot)]
async fn undo_check_and_reset(app: TestApp) {
    for _ in 0..3 {
        app.post("/api/undo/ana").await.assert_ok();
    }
    app.get("/api/check/ana").await.assert_ok();
    for _ in 0..3 {
        app.post("/api/hit/test.hits/ana").await.assert_ok();
    }
    app.get("/api/check/ana").await.assert_status(429);
    app.post("/api/reset/ana").await.assert_ok();
    app.get("/api/check/ana").await.assert_ok();
    app.post("/api/hit/test.hits/ana").await.assert_ok();
}

#[rwfw_macros::test(app = boot)]
async fn the_sensitive_keys_never_reach_the_table(app: TestApp) {
    app.post("/api/hit/test.secret/ana@example.com")
        .await
        .assert_ok();
    let keys = rows(&app, "test.secret").await;
    assert_eq!(keys.len(), 1);
    assert!(!keys[0].contains("ana"), "{keys:?}");
    assert_eq!(keys[0].len(), 43);
}

#[rwfw_macros::test(app = boot)]
async fn the_client_comes_from_the_socket_or_a_trusted_proxy(app: TestApp) {
    app.get("/api/ip").await.assert_see("socket 192.0.2.10");
    app.get("/api/ip")
        .from_ip("203.0.113.7")
        .header("x-forwarded-for", "1.2.3.4")
        .await
        .assert_see("socket 203.0.113.7");
    app.get("/api/ip")
        .from_ip("10.0.0.1")
        .header("x-forwarded-for", "1.2.3.4, 198.51.100.9")
        .await
        .assert_see("forwarded 198.51.100.9");
    app.get("/api/ip")
        .from_ip("10.0.0.1")
        .await
        .assert_see("unknown -");
    app.get("/api/ip")
        .from_ip("2001:db8:0:1ff::1")
        .await
        .assert_see("socket 2001:db8:0:100::/56");
    // Every request counts but the probes of /health itself, this one included.
    let health = app.get("/health").await.json_value();
    assert_eq!(
        health["client_ip"],
        serde_json::json!({"socket": 3, "forwarded": 1, "unknown": 1})
    );
    assert_eq!(
        health["limits"],
        serde_json::json!({"driver": "database", "failing": false})
    );
}

#[rwfw_macros::test(app = boot)]
async fn unknown_clients_share_one_key_with_thirty_times_the_limit(app: TestApp) {
    // test.ip is 1 per minute; the unknown clients get 30.
    for _ in 0..30 {
        app.post("/api/ip/hit")
            .from_ip("10.0.0.1")
            .await
            .assert_ok();
    }
    app.post("/api/ip/hit")
        .from_ip("10.0.0.2")
        .await
        .assert_status(429);
    assert_eq!(rows(&app, "test.ip").await, ["?"]);
    // A known client has its own key.
    app.post("/api/ip/hit")
        .from_ip("203.0.113.7")
        .await
        .assert_ok();
    app.post("/api/ip/hit")
        .from_ip("203.0.113.7")
        .await
        .assert_status(429);
}

#[rwfw_macros::test(app = boot)]
async fn the_layer_counts_every_request_but_the_live_validation(app: TestApp) {
    for _ in 0..3 {
        app.post("/api/limited")
            .header("precognition", "true")
            .await
            .assert_ok();
    }
    app.get("/api/limited").await.assert_ok();
    app.post("/api/limited").await.assert_ok();
    let refused = app.get("/api/limited").await;
    refused
        .assert_status(429)
        .assert_header("retry-after", "30");
    app.get("/api/limited")
        .from_ip("198.51.100.4")
        .await
        .assert_ok();
}

#[rwfw_macros::test]
async fn the_config_changes_or_turns_off_a_limit() {
    let app = boot_with(
        TestApp::builder()
            .config("limits.rates.test.hits.limit", 1)
            .config("limits.rates.test.closed.enabled", false),
    )
    .await;
    app.post("/api/hit/test.hits/ana").await.assert_ok();
    app.post("/api/hit/test.hits/ana")
        .await
        .assert_status(429)
        .assert_header("retry-after", "60");
    for _ in 0..5 {
        app.post("/api/hit/test.closed/ana").await.assert_ok();
    }
    assert!(rows(&app, "test.closed").await.is_empty());
}

#[rwfw_macros::test]
async fn the_boot_refuses_names_it_cannot_use() {
    let Err(error) = TestApp::builder()
        .config("limits.rates.test.hitz.limit", 1)
        .try_boot(build, run_migrations)
        .await
    else {
        panic!("an unknown name in the config booted");
    };
    assert!(
        error
            .to_string()
            .starts_with("limits.rates.test.hitz: no rate limit with this name is declared"),
        "{error:#}"
    );

    let Err(error) = TestApp::builder()
        .try_boot(
            async |config| {
                RwfwApp::new(config)
                    .module(Box::new(Api))
                    .limits(|l| {
                        l.rate("test.hits", 1, 1.minutes());
                    })
                    .build()
                    .await
            },
            run_migrations,
        )
        .await
    else {
        panic!("a name declared twice booted");
    };
    assert_eq!(
        error.to_string(),
        "rate limit `test.hits` is declared twice (modules `api` and `app`)"
    );
}

#[rwfw_macros::test(app = boot)]
async fn a_missing_table_follows_on_error(app: TestApp) {
    app.db()
        .execute_unprepared("DROP TABLE rwfw_rate_limits")
        .await
        .unwrap();
    // Open counts in memory: three pass, the fourth is refused.
    for _ in 0..3 {
        app.post("/api/hit/test.hits/ana").await.assert_ok();
    }
    app.post("/api/hit/test.hits/ana").await.assert_status(429);
    // Closed refuses with a 503.
    app.post("/api/hit/test.closed/ana")
        .await
        .assert_status(503)
        .assert_header("retry-after", "1");
    assert_eq!(
        app.get("/health").await.json_value()["limits"]["failing"],
        true
    );
}

#[rwfw_macros::test]
async fn the_memory_driver_counts_in_the_process() {
    let app = TestApp::builder()
        .config("limits.driver", "memory")
        .boot(build, run_migrations)
        .await;
    app.freeze();
    app.travel_to(start());
    for _ in 0..3 {
        app.post("/api/hit/test.hits/ana").await.assert_ok();
    }
    app.post("/api/hit/test.hits/ana")
        .await
        .assert_status(429)
        .assert_header("retry-after", "20");
    assert!(rows(&app, "test.hits").await.is_empty());
    app.travel(chrono::Duration::seconds(20));
    app.post("/api/hit/test.hits/ana").await.assert_ok();
}

#[rwfw_macros::test(app = boot)]
async fn instances_share_the_database_driver(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let other = app.another_instance(build).await;
    app.post("/api/hit/test.hits/ana").await.assert_ok();
    other.post("/api/hit/test.hits/ana").await.assert_ok();
    app.post("/api/hit/test.hits/ana").await.assert_ok();
    other
        .post("/api/hit/test.hits/ana")
        .await
        .assert_status(429);
}

#[rwfw_macros::test(app = boot)]
async fn the_maintenance_sweeps_the_keys_whose_time_passed(app: TestApp) {
    // One hit of 3 a minute counts for 20 s; one of 1 a minute, for 60 s.
    app.post("/api/hit/test.hits/ana").await.assert_ok();
    app.post("/api/hit/test.ip/bia").await.assert_ok();
    app.travel(chrono::Duration::seconds(30));
    app.jobs().maintain().await;
    assert!(rows(&app, "test.hits").await.is_empty());
    assert_eq!(rows(&app, "test.ip").await, ["bia"]);
    app.travel(chrono::Duration::seconds(30));
    app.jobs().maintain().await;
    assert!(rows(&app, "test.ip").await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn the_commands_show_reset_and_prune_the_keys(app: TestApp) {
    for _ in 0..3 {
        app.post("/api/hit/test.hits/ana").await.assert_ok();
    }
    app.post("/api/hit/test.hits/ana").await.assert_status(429);
    app.post("/api/hit/test.hits/bia").await.assert_ok();
    app.post("/api/hit/test.secret/carol@example.com")
        .await
        .assert_ok();

    let show = command(&app, &["limits:show"]).await.unwrap();
    let line = |name: &str| -> Vec<String> {
        show.lines()
            .find(|line| line.starts_with(name))
            .unwrap_or_else(|| panic!("no {name} in {show}"))
            .split_whitespace()
            .map(str::to_string)
            .collect()
    };
    assert_eq!(line("NAME"), ["NAME", "KEYS", "ACTIVE", "REFUSED"]);
    assert_eq!(line("test.hits"), ["test.hits", "2", "2", "1"]);
    assert_eq!(line("test.secret"), ["test.secret", "1", "1", "0"]);
    let one = command(&app, &["limits:show", "test.secret"])
        .await
        .unwrap();
    assert!(!one.contains("test.hits"), "{one}");

    // A key, in the form it is stored in: as it is, or summarized for a sensitive limit.
    let reset = command(&app, &["limits:reset", "test.hits", "ana"])
        .await
        .unwrap();
    assert!(reset.contains("Deleted 1 row(s) of `test.hits`"), "{reset}");
    assert_eq!(rows(&app, "test.hits").await, ["bia"]);
    command(&app, &["limits:reset", "test.secret", "carol@example.com"])
        .await
        .unwrap();
    assert!(rows(&app, "test.secret").await.is_empty());
    command(&app, &["limits:reset", "test.hits"]).await.unwrap();
    assert!(rows(&app, "test.hits").await.is_empty());

    app.post("/api/hit/test.hits/dan").await.assert_ok();
    app.travel(chrono::Duration::minutes(1));
    let pruned = command(&app, &["limits:prune"]).await.unwrap();
    assert!(
        pruned.contains("Deleted 1 expired rate-limit key(s)"),
        "{pruned}"
    );
    assert!(rows(&app, "test.hits").await.is_empty());

    let usage = command(&app, &["limits:reset"]).await.unwrap_err();
    assert!(
        usage.contains("usage: limits:reset <name> [<key>]"),
        "{usage}"
    );
}

#[rwfw_macros::test]
async fn the_commands_say_the_memory_driver_is_out_of_reach() {
    let app = TestApp::builder()
        .config("limits.driver", "memory")
        .boot(build, run_migrations)
        .await;
    let show = command(&app, &["limits:show"]).await.unwrap();
    assert!(show.contains("memory driver"), "{show}");
}

/// The deprecated `security.rate_limit`: the limit `rwfw.security.auth` on `/auth/*` only, by
/// the client's address, with the JSON 429; `max_requests: 0` counts as 1.
#[rwfw_macros::test]
async fn the_old_rate_limit_becomes_a_declared_limit_on_auth() {
    let app = boot_with(
        TestApp::builder()
            .config("security.rate_limit.enabled", true)
            .config("security.rate_limit.max_requests", 0)
            .config("security.rate_limit.window_secs", 60),
    )
    .await;
    app.get("/auth/anything").await.assert_status(404);
    app.get("/auth/anything")
        .await
        .assert_status(429)
        .assert_header("retry-after", "60");
    // Another address has its own count, and other paths none.
    app.get("/auth/anything")
        .from_ip("192.0.2.77")
        .await
        .assert_status(404);
    for _ in 0..3 {
        app.get("/api/ip").await.assert_ok();
    }
    assert_eq!(rows(&app, "rwfw.security.auth").await.len(), 2);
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
