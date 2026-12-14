//! R21: the cache on the test's database. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`. The `database` driver on both (the `auto` of SQLite is `memory`,
//! which a test below covers on its own), on the app's clock.

use std::future::IntoFuture;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use chrono::{DateTime, Utc};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::schedule::Units;
use rwfw_core::scope::Scope;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};

/// How many loads ran, and whether the next ones fail.
#[derive(Default)]
struct Loads {
    count: AtomicUsize,
    fail: AtomicBool,
}

impl Loads {
    async fn load(&self, delay: Duration) -> anyhow::Result<Price> {
        tokio::time::sleep(delay).await;
        let n = self.count.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail.load(Ordering::SeqCst) {
            anyhow::bail!("the provider is down");
        }
        Ok(Price {
            cents: 100 * n as u64,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Price {
    cents: u64,
}

struct Shop;

#[async_trait::async_trait]
impl Module for Shop {
    fn name(&self) -> &str {
        "shop"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/price", get(price))
            .route("/slow", get(slow))
            .route("/stale", get(stale))
            .route("/forget", post(forget))
            .route("/fail/{on}", post(fail))
            .route("/tenant/{tenant}", get(tenant_price).post(put_tenant_price))
            .route("/loads", get(loads))
            .route("/typed", get(typed))
    }
}

fn counter(state: &AppState) -> Arc<Loads> {
    state.get::<Loads>().expect("provided")
}

async fn price(State(state): State<AppState>) -> Result<String, AppError> {
    let loads = counter(&state);
    let price: Price = state
        .cache
        .remember("price:pro", 1.hours(), || loads.load(Duration::ZERO))
        .await?;
    Ok(price.cents.to_string())
}

async fn slow(State(state): State<AppState>) -> Result<String, AppError> {
    let loads = counter(&state);
    let price: Price = state
        .cache
        .remember("price:slow", 1.hours(), || {
            loads.load(Duration::from_millis(200))
        })
        .await?;
    Ok(price.cents.to_string())
}

async fn stale(State(state): State<AppState>) -> Result<String, AppError> {
    let loads = counter(&state);
    let price: Price = state
        .cache
        .local()
        .remember("idp:keys", 10.seconds(), || loads.load(Duration::ZERO))
        .stale(1.hours())
        .await?;
    Ok(price.cents.to_string())
}

async fn forget(State(state): State<AppState>) -> &'static str {
    state.cache.forget("price:pro").await;
    "forgotten"
}

async fn fail(State(state): State<AppState>, Path(on): Path<bool>) -> &'static str {
    counter(&state).fail.store(on, Ordering::SeqCst);
    "set"
}

async fn tenant_price(State(state): State<AppState>, Path(tenant): Path<String>) -> String {
    let cache = state.cache.for_tenant(&Scope::new().tenant(&tenant));
    match cache.get::<Price>("price").await {
        Some(price) => price.cents.to_string(),
        None => "none".to_string(),
    }
}

async fn put_tenant_price(
    State(state): State<AppState>,
    Path(tenant): Path<String>,
) -> &'static str {
    let cache = state.cache.for_tenant(&Scope::new().tenant(&tenant));
    cache.put("price", &Price { cents: 7 }, 1.hours()).await;
    "put"
}

async fn loads(State(state): State<AppState>) -> String {
    counter(&state).count.load(Ordering::SeqCst).to_string()
}

/// A value stored as one type and read as another is a miss.
async fn typed(State(state): State<AppState>) -> String {
    state.cache.put("typed", &"text", 1.hours()).await;
    let as_number: Option<u64> = state.cache.get("typed").await;
    let as_text: Option<String> = state.cache.get("typed").await;
    format!("{as_number:?} {as_text:?}")
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config)
        .module(Box::new(Shop))
        .provide(Loads::default())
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

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-14T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

async fn boot() -> TestApp {
    boot_with(TestApp::builder().config("cache.driver", "database")).await
}

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    let app = builder.boot(build, run_migrations).await;
    app.freeze();
    app.travel_to(start());
    app
}

async fn loads_ran(app: &TestApp) -> String {
    app.get("/shop/loads").await.text()
}

#[rwfw_macros::test(app = boot)]
async fn remember_loads_once_per_ttl(app: TestApp) {
    app.get("/shop/price").await.assert_see("100");
    app.get("/shop/price").await.assert_see("100");
    assert_eq!(loads_ran(&app).await, "1");
    app.cache().assert_cached("price:pro").await;
    assert_eq!(
        app.cache().get_raw("price:pro").await,
        Some(serde_json::json!({"cents": 100}))
    );
    app.travel(chrono::Duration::minutes(61));
    app.cache().assert_not_cached("price:pro").await;
    app.get("/shop/price").await.assert_see("200");
    assert_eq!(loads_ran(&app).await, "2");
}

#[rwfw_macros::test(app = boot)]
async fn forget_makes_the_next_remember_load(app: TestApp) {
    app.get("/shop/price").await.assert_see("100");
    app.post("/shop/forget").await.assert_ok();
    app.cache().assert_not_cached("price:pro").await;
    app.get("/shop/price").await.assert_see("200");
    app.cache().assert_cached("price:pro").await;
}

#[rwfw_macros::test(app = boot)]
async fn concurrent_misses_share_one_load(app: TestApp) {
    let mut requests = tokio::task::JoinSet::new();
    for _ in 0..8 {
        requests.spawn(app.get("/shop/slow").into_future());
    }
    while let Some(answer) = requests.join_next().await {
        answer.unwrap().assert_see("100");
    }
    assert_eq!(loads_ran(&app).await, "1");
}

#[rwfw_macros::test(app = boot)]
async fn a_stale_value_serves_while_the_source_is_down(app: TestApp) {
    app.get("/shop/stale").await.assert_see("100");
    app.travel(chrono::Duration::seconds(11));
    app.post("/shop/fail/true").await.assert_ok();
    // The reload fails: the stale value goes back, and the key rests for a second.
    app.get("/shop/stale").await.assert_see("100");
    app.get("/shop/stale").await.assert_see("100");
    assert_eq!(loads_ran(&app).await, "2");
    app.travel(chrono::Duration::seconds(2));
    app.post("/shop/fail/false").await.assert_ok();
    app.get("/shop/stale").await.assert_see("300");
    // Past the stale time, the value is gone.
    app.travel(chrono::Duration::hours(2));
    app.post("/shop/fail/true").await.assert_ok();
    app.get("/shop/stale").await.assert_status(500);
}

#[rwfw_macros::test(app = boot)]
async fn tenants_never_read_each_other(app: TestApp) {
    app.post("/shop/tenant/a").await.assert_ok();
    app.get("/shop/tenant/a").await.assert_see("7");
    app.get("/shop/tenant/b").await.assert_see("none");
    // The app's own space is another still.
    app.cache().assert_not_cached("price").await;
}

#[rwfw_macros::test(app = boot)]
async fn a_value_of_another_type_is_a_miss(app: TestApp) {
    app.get("/shop/typed")
        .await
        .assert_see("None Some(\"text\")");
}

#[rwfw_macros::test(app = boot)]
async fn a_database_that_fails_is_a_miss_and_remember_keeps_the_value(app: TestApp) {
    app.get("/shop/price").await.assert_see("100");
    app.db()
        .execute_unprepared("DROP TABLE rwfw_cache")
        .await
        .unwrap();
    // The read fails: a load, kept in the instance's memory.
    app.get("/shop/price").await.assert_see("200");
    app.get("/shop/price").await.assert_see("200");
    assert_eq!(loads_ran(&app).await, "2");
    let health = app.get("/health").await.json_value();
    assert_eq!(
        health["cache"],
        serde_json::json!({"driver": "database", "failing": true})
    );
}

#[rwfw_macros::test]
async fn the_memory_driver_keeps_values_in_the_process() {
    let app = boot_with(TestApp::builder().config("cache.driver", "memory")).await;
    app.get("/shop/price").await.assert_see("100");
    app.get("/shop/price").await.assert_see("100");
    app.cache().assert_cached("price:pro").await;
    let rows = app
        .db()
        .query_all(sea_orm::Statement::from_string(
            app.db().get_database_backend(),
            "SELECT key FROM rwfw_cache",
        ))
        .await
        .unwrap();
    assert!(rows.is_empty());
    app.cache().clear().await;
    app.cache().assert_not_cached("price:pro").await;
}

/// The keys in `rwfw_cache`, as `tenant/key`.
async fn stored(app: &TestApp) -> Vec<String> {
    app.db()
        .query_all(sea_orm::Statement::from_string(
            app.db().get_database_backend(),
            "SELECT tenant_id, key FROM rwfw_cache ORDER BY tenant_id, key",
        ))
        .await
        .unwrap()
        .iter()
        .map(|row| {
            let tenant: String = row.try_get("", "tenant_id").unwrap();
            let key: String = row.try_get("", "key").unwrap();
            format!("{tenant}/{key}")
        })
        .collect()
}

#[rwfw_macros::test(app = boot)]
async fn the_maintenance_sweeps_the_expired_entries(app: TestApp) {
    app.get("/shop/price").await.assert_see("100");
    app.post("/shop/tenant/acme").await.assert_ok();
    assert_eq!(stored(&app).await, ["/price:pro", "acme/price"]);
    app.travel(chrono::Duration::minutes(59));
    app.jobs().maintain().await;
    assert_eq!(stored(&app).await.len(), 2);
    app.travel(chrono::Duration::minutes(2));
    app.jobs().maintain().await;
    assert!(stored(&app).await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn the_commands_clear_and_prune_the_table(app: TestApp) {
    app.get("/shop/price").await.assert_see("100");
    app.post("/shop/tenant/acme").await.assert_ok();
    app.post("/shop/tenant/bia").await.assert_ok();
    let cleared = command(&app, &["cache:clear", "--tenant", "acme"])
        .await
        .unwrap();
    assert_eq!(cleared.trim(), "Deleted 1 cache entry.");
    assert_eq!(stored(&app).await, ["/price:pro", "bia/price"]);
    command(&app, &["cache:clear", "--prefix", "price:"])
        .await
        .unwrap();
    assert_eq!(stored(&app).await, ["bia/price"]);
    app.travel(chrono::Duration::minutes(61));
    let pruned = command(&app, &["cache:prune"]).await.unwrap();
    assert_eq!(pruned.trim(), "Deleted 1 expired cache entry.");
    assert!(stored(&app).await.is_empty());
    app.get("/shop/price").await.assert_see("200");
    let cleared = command(&app, &["cache:clear"]).await.unwrap();
    assert_eq!(cleared.trim(), "Deleted 1 cache entry.");
    let wrong = command(&app, &["cache:clear", "--key", "x"])
        .await
        .unwrap_err();
    assert!(
        wrong.contains("`cache:clear` does not take --key"),
        "{wrong}"
    );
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
