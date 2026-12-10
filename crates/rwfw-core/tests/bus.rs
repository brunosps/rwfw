//! R18: the bus on the test's database. On SQLite the memory bus; on Postgres
//! (`RWFW_TEST_DATABASE_URL`) LISTEN/NOTIFY: the transaction of whoever publishes, the
//! listener, the heartbeat and the way back after an outage.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::bus::{BusError, Delivery, GapReason, Message, Subscription};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{Scope, ScopedDb};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::{ConnectionTrait, DatabaseBackend, TransactionTrait};
use tokio::sync::oneshot;

/// The runtime role of these tests.
const ROLE: &str = "rwfw_bus_test_runtime";

struct Busy;

#[async_trait::async_trait]
impl Module for Busy {
    fn name(&self) -> &str {
        "busy"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612100201",
            "create_bus_items",
            "CREATE TABLE bus_items (id BIGSERIAL PRIMARY KEY, label TEXT NOT NULL)",
            "CREATE TABLE bus_items (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL)",
        )]
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/publish/{channel}/{id}", post(publish))
            .route("/scoped/{channel}", post(scoped))
            .route("/scoped/{channel}/fail", post(scoped_fail))
            .route("/scoped/{channel}/fail500", post(scoped_500))
            .route("/scoped/{channel}/savepoints", post(savepoints))
            .route("/scoped/{channel}/many", post(many))
            .route("/scoped/{channel}/gated/{key}", post(gated))
            .route("/invalid", post(invalid))
            .route("/subscribe", post(subscribe_once))
            .route("/begin/{channel}/{outcome}", post(begin))
    }
}

async fn insert(db: &impl ConnectionTrait, label: &str) -> Result<(), AppError> {
    sql!("INSERT INTO bus_items (label) VALUES ({label})")
        .execute(db)
        .await?;
    Ok(())
}

async fn publish(
    State(state): State<AppState>,
    Path((channel, id)): Path<(String, String)>,
) -> Result<StatusCode, AppError> {
    state.bus.publish(Message::new(channel, id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn scoped(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(channel): Path<String>,
) -> Result<StatusCode, AppError> {
    insert(&db, &channel).await?;
    state
        .bus
        .publish_in(&db, Message::new(channel, "1"))
        .await?;
    Ok(StatusCode::CREATED)
}

async fn scoped_fail(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(channel): Path<String>,
) -> Result<StatusCode, AppError> {
    state
        .bus
        .publish_in(&db, Message::new(channel, "1"))
        .await?;
    Err(AppError::BadRequest("no".into()))
}

async fn scoped_500(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(channel): Path<String>,
) -> Result<(StatusCode, &'static str), AppError> {
    state
        .bus
        .publish_in(&db, Message::new(channel, "1"))
        .await?;
    Ok((StatusCode::INTERNAL_SERVER_ERROR, "a plain 500"))
}

async fn savepoints(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(channel): Path<String>,
) -> Result<StatusCode, AppError> {
    state
        .bus
        .publish_in(&db, Message::new(&channel, "outer"))
        .await?;
    let rolled = db.begin().await?;
    state
        .bus
        .publish_in(&rolled, Message::new(&channel, "rolled-back"))
        .await?;
    rolled.rollback().await?;
    let released = db.begin().await?;
    state
        .bus
        .publish_in(&released, Message::new(&channel, "released"))
        .await?;
    released.commit().await?;
    Ok(StatusCode::OK)
}

/// The same id three times, and two others, in one transaction.
async fn many(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(channel): Path<String>,
) -> Result<StatusCode, AppError> {
    for id in ["1", "2", "1", "3", "1"] {
        state
            .bus
            .publish_in(&db, Message::new(&channel, id))
            .await?;
    }
    Ok(StatusCode::OK)
}

/// An invalid channel is refused before the SQL, and the transaction goes on to commit.
async fn invalid(State(state): State<AppState>, db: ScopedDb) -> Result<StatusCode, AppError> {
    match state
        .bus
        .publish_in(&db, Message::new("not valid", "1"))
        .await
    {
        Err(BusError::InvalidChannel(_)) => {}
        other => return Err(AppError::BadRequest(format!("{other:?}"))),
    }
    insert(&db, "after-invalid").await?;
    Ok(StatusCode::CREATED)
}

/// A subscription that ends with the request: the listener stays open after it.
async fn subscribe_once(State(state): State<AppState>) -> Result<StatusCode, AppError> {
    let _subscription = state.bus.subscribe(["items.once"]).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What a test holds a request at: it says when it published, and waits to be released.
type Gate = (oneshot::Sender<()>, oneshot::Receiver<()>);
static GATES: LazyLock<Mutex<HashMap<String, Gate>>> = LazyLock::new(Mutex::default);

async fn gated(
    State(state): State<AppState>,
    db: ScopedDb,
    Path((channel, key)): Path<(String, String)>,
) -> Result<StatusCode, AppError> {
    state
        .bus
        .publish_in(&db, Message::new(channel, "1"))
        .await?;
    let (published, release) = GATES.lock().unwrap().remove(&key).expect("the test's gate");
    let _ = published.send(());
    let _ = release.await;
    Ok(StatusCode::CREATED)
}

async fn begin(
    State(state): State<AppState>,
    Path((channel, outcome)): Path<(String, String)>,
) -> Result<StatusCode, AppError> {
    let tx = Scope::new().begin(&state.db).await?;
    state
        .bus
        .publish_in(&tx, Message::new(channel, "1"))
        .await?;
    if outcome == "commit" {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(StatusCode::OK)
}

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Busy)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Busy)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    boot(TestApp::builder()).await
}

async fn boot(builder: TestAppBuilder) -> TestApp {
    builder.boot(build_router, run_migrations).await
}

fn postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == DatabaseBackend::Postgres
}

async fn exec(app: &TestApp, statement: &str) {
    app.db()
        .execute_unprepared(statement)
        .await
        .unwrap_or_else(|error| panic!("{statement}: {error}"));
}

/// A connection to the server's `postgres` database, for what cannot run on the test's own.
async fn admin(app: &TestApp) -> sea_orm::DatabaseConnection {
    let (server, _) = app.database_url().rsplit_once('/').unwrap();
    sea_orm::Database::connect(format!("{server}/postgres"))
        .await
        .expect("connect to the postgres database")
}

async fn admin_exec(app: &TestApp, statement: &str) {
    let admin = admin(app).await;
    admin
        .execute_unprepared(statement)
        .await
        .unwrap_or_else(|error| panic!("{statement}: {error}"));
    let _ = admin.close().await;
}

async fn current_database(app: &TestApp) -> String {
    sql!("SELECT current_database() AS name")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "name")
        .unwrap()
}

/// The pids of the bus's listeners on the test's database.
async fn listeners(app: &TestApp) -> Vec<i32> {
    sql!(
        "SELECT pid FROM pg_stat_activity
         WHERE application_name = 'rwfw_bus' AND datname = current_database()"
    )
    .all(app.db())
    .await
    .unwrap()
    .iter()
    .map(|row| row.try_get("", "pid").unwrap())
    .collect()
}

async fn terminate_listeners(app: &TestApp) {
    sql!(
        "SELECT pg_terminate_backend(pid) AS done FROM pg_stat_activity
         WHERE application_name = 'rwfw_bus' AND datname = current_database()"
    )
    .all(app.db())
    .await
    .unwrap();
}

/// Wait up to `limit` for `condition`.
async fn eventually(limit: Duration, what: &str, mut condition: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + limit;
    while !condition().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "not in {limit:?}: {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[track_caller]
fn next(sub: &mut Subscription, limit: Duration) -> impl Future<Output = Delivery> + '_ {
    let caller = std::panic::Location::caller();
    async move {
        match tokio::time::timeout(limit, sub.recv()).await {
            Ok(Some(delivery)) => delivery,
            Ok(None) => panic!("{caller}: the subscription ended"),
            Err(_) => panic!("{caller}: no delivery in {limit:?}"),
        }
    }
}

#[track_caller]
fn nothing(sub: &mut Subscription, wait: Duration) -> impl Future<Output = ()> + '_ {
    let caller = std::panic::Location::caller();
    async move {
        if let Ok(delivery) = tokio::time::timeout(wait, sub.recv()).await {
            panic!("{caller}: expected nothing, got {delivery:?}");
        }
    }
}

#[track_caller]
fn id(delivery: Delivery) -> String {
    match delivery {
        Delivery::Message(message) => message.id().to_string(),
        other => panic!(
            "{}: expected a message, got {other:?}",
            std::panic::Location::caller()
        ),
    }
}

#[track_caller]
fn gap(delivery: Delivery) -> GapReason {
    match delivery {
        Delivery::Gap(gap) => gap.reason(),
        other => panic!(
            "{}: expected a gap, got {other:?}",
            std::panic::Location::caller()
        ),
    }
}

const SHORT: Duration = Duration::from_millis(200);
const WAIT: Duration = Duration::from_secs(5);

// --- both databases -----------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn publish_reaches_a_subscription(app: TestApp) {
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.a"]).await.unwrap();
    app.post("/busy/publish/items.a/7").await.assert_status(204);
    let message = bus.wait_for("items.a").await;
    assert_eq!(message.id(), "7");
    assert_eq!(id(next(&mut sub, WAIT).await), "7");
}

#[rwfw_macros::test(app = app)]
async fn publish_in_through_the_scoped_db_reaches_a_subscription(app: TestApp) {
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.b"]).await.unwrap();
    app.post("/busy/scoped/items.b").await.assert_status(201);
    assert_eq!(id(next(&mut sub, WAIT).await), "1");
    app.assert_database_has("bus_items", serde_json::json!({"label": "items.b"}))
        .await;
}

#[rwfw_macros::test(app = app)]
async fn an_invalid_channel_is_refused_and_the_transaction_commits(app: TestApp) {
    app.post("/busy/invalid").await.assert_status(201);
    app.assert_database_has("bus_items", serde_json::json!({"label": "after-invalid"}))
        .await;
}

#[rwfw_macros::test]
async fn a_full_subscription_gets_a_gap() {
    let app = boot(TestApp::builder().config("bus.buffer", 2)).await;
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.c"]).await.unwrap();
    for n in 1..=4 {
        bus.app_bus()
            .publish(Message::new("items.c", n))
            .await
            .unwrap();
    }
    bus.settle().await;
    assert_eq!(id(next(&mut sub, WAIT).await), "1");
    assert_eq!(id(next(&mut sub, WAIT).await), "2");
    assert_eq!(gap(next(&mut sub, WAIT).await), GapReason::Overflow);
    nothing(&mut sub, SHORT).await;
}

#[rwfw_macros::test(app = app)]
async fn close_ends_the_subscriptions_and_refuses_new_ones(app: TestApp) {
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.d"]).await.unwrap();
    bus.app_bus().close();
    assert_eq!(sub.recv().await, None);
    assert!(matches!(
        bus.app_bus().subscribe(["items.d"]).await.unwrap_err(),
        BusError::Closed
    ));
}

#[rwfw_macros::test(app = app)]
async fn the_boot_refuses_a_driver_that_does_not_fit_the_database(app: TestApp) {
    let (wrong, message) = if postgres(&app) {
        (
            "memory",
            "bus.driver is `memory`, but the database is Postgres",
        )
    } else {
        (
            "postgres",
            "bus.driver is `postgres`, but the database is SQLite",
        )
    };
    let config = app
        .config()
        .clone()
        .with_override("bus.driver", wrong)
        .unwrap();
    let error = build_router(config).await.unwrap_err().to_string();
    assert!(error.starts_with(message), "{error}");
}

#[rwfw_macros::test(app = app)]
async fn the_boot_refuses_a_bus_section_that_does_not_read(app: TestApp) {
    let config = app
        .config()
        .clone()
        .with_override("bus.heartbeat_secs", "soon")
        .unwrap();
    let error = build_router(config).await.unwrap_err().to_string();
    assert!(
        error.starts_with("config `bus` is invalid: `heartbeat_secs`"),
        "{error}"
    );
}

// --- SQLite: the memory bus ---------------------------------------------------------------

/// Documented: on SQLite a raw transaction's message goes out at once, even if it rolls back.
#[rwfw_macros::test(app = app)]
async fn on_sqlite_a_raw_transaction_publishes_before_the_commit(app: TestApp) {
    if postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    app.post("/busy/begin/items.e/rollback")
        .await
        .assert_status(200);
    bus.assert_delivered("items.e");
}

#[rwfw_macros::test(app = app)]
async fn on_sqlite_listen_url_is_refused(app: TestApp) {
    if postgres(&app) {
        return;
    }
    let config = app
        .config()
        .clone()
        .with_override("bus.listen_url", "postgres://localhost/x")
        .unwrap();
    let error = build_router(config).await.unwrap_err().to_string();
    assert_eq!(error, "bus.listen_url needs the Postgres driver");
}

// --- Postgres: the transaction ------------------------------------------------------------

/// The first thing to know: `SELECT pg_notify($1, $2)` with bound values runs through the
/// ScopedDb, and the message goes out at the commit, not before.
#[rwfw_macros::test(app = app)]
async fn on_postgres_publish_in_goes_out_at_the_commit(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let (published_tx, published) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    GATES
        .lock()
        .unwrap()
        .insert("commit".into(), (published_tx, release_rx));
    let request = app.post("/busy/scoped/items.f/gated/commit");
    let check = async {
        published.await.expect("the handler published");
        bus.settle().await;
        bus.assert_not_delivered("items.f");
        release.send(()).unwrap();
    };
    let (response, ()) = tokio::join!(async { request.await }, check);
    response.assert_status(201);
    bus.wait_for("items.f").await;
}

#[rwfw_macros::test(app = app)]
async fn on_postgres_nothing_goes_out_when_the_request_rolls_back(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    app.post("/busy/scoped/items.g/fail")
        .await
        .assert_status(400);
    app.post("/busy/scoped/items.h/fail500")
        .await
        .assert_status(500);
    app.post("/busy/scoped/items.i").await.assert_status(201);
    bus.wait_for("items.i").await;
    bus.settle().await;
    bus.assert_not_delivered("items.g")
        .assert_not_delivered("items.h");
}

#[rwfw_macros::test(app = app)]
async fn on_postgres_a_savepoint_keeps_or_drops_its_messages(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.j"]).await.unwrap();
    app.post("/busy/scoped/items.j/savepoints")
        .await
        .assert_status(200);
    assert_eq!(id(next(&mut sub, WAIT).await), "outer");
    assert_eq!(id(next(&mut sub, WAIT).await), "released");
    bus.settle().await;
    nothing(&mut sub, SHORT).await;
}

#[rwfw_macros::test(app = app)]
async fn on_postgres_a_scope_transaction_publishes_at_its_commit_only(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    app.post("/busy/begin/items.k/rollback")
        .await
        .assert_status(200);
    app.post("/busy/begin/items.l/commit")
        .await
        .assert_status(200);
    bus.wait_for("items.l").await;
    bus.settle().await;
    bus.assert_not_delivered("items.k");
}

#[rwfw_macros::test(app = app)]
async fn on_postgres_identical_messages_of_a_transaction_fold_in_order(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.m"]).await.unwrap();
    app.post("/busy/scoped/items.m/many")
        .await
        .assert_status(200);
    app.post("/busy/publish/items.m/4").await.assert_status(204);
    app.post("/busy/publish/items.m/1").await.assert_status(204);
    bus.settle().await;
    let mut ids = Vec::new();
    while let Ok(Some(delivery)) = tokio::time::timeout(SHORT, sub.recv()).await {
        ids.push(id(delivery));
    }
    // One of each id of the transaction, in the order sent; then the next transactions.
    assert_eq!(ids, ["1", "2", "3", "4", "1"]);
}

// --- Postgres: delivery -------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn on_postgres_two_instances_hear_each_other(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let other = app.another_instance(build_router).await;
    let (one, two) = (app.bus().await, other.bus().await);
    app.post("/busy/publish/items.n/from-one")
        .await
        .assert_status(204);
    other
        .post("/busy/publish/items.o/from-two")
        .await
        .assert_status(204);
    for bus in [&one, &two] {
        bus.wait_for("items.n").await;
        bus.wait_for("items.o").await;
    }
    // Each settles on its own marker.
    tokio::join!(one.settle(), two.settle());
}

#[rwfw_macros::test(app = app)]
async fn on_postgres_apps_with_other_channels_do_not_hear_each_other(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let other = app
        .another_instance(async |config: AppConfig| {
            build_router(config.with_override("bus.channel", "rwfw_bus_two")?).await
        })
        .await;
    let (one, two) = (app.bus().await, other.bus().await);
    app.post("/busy/publish/items.p/1").await.assert_status(204);
    other
        .post("/busy/publish/items.q/2")
        .await
        .assert_status(204);
    one.wait_for("items.p").await;
    two.wait_for("items.q").await;
    one.settle().await;
    two.settle().await;
    one.assert_not_delivered("items.q");
    two.assert_not_delivered("items.p");
}

/// What another service or a trigger publishes, in the documented format, arrives.
#[rwfw_macros::test(app = app)]
async fn on_postgres_a_trigger_publishes_in_the_documented_format(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    exec(
        &app,
        "CREATE FUNCTION bus_items_notify() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_notify('rwfw_bus', json_build_object('c', 'items.' || NEW.id, 'i', NEW.id::text)::text);
           RETURN NEW;
         END $$;
         CREATE TRIGGER bus_items_notify AFTER INSERT ON bus_items
             FOR EACH ROW EXECUTE FUNCTION bus_items_notify();",
    )
    .await;
    let bus = app.bus().await;
    let row = sql!("INSERT INTO bus_items (label) VALUES ('from-sql') RETURNING id")
        .one(app.db())
        .await
        .unwrap();
    let id: i64 = row.try_get("", "id").unwrap();
    let message = bus.wait_for(&format!("items.{id}")).await;
    assert_eq!(message.id(), id.to_string());
    assert_eq!(message.origin(), None);
}

/// The test app acts as the runtime role: it publishes and listens without a grant.
#[rwfw_macros::test(app = app)]
async fn on_postgres_the_runtime_role_publishes_and_listens(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let app = boot(TestApp::builder().config("database.runtime_role", ROLE)).await;
    let bus = app.bus().await;
    app.post("/busy/scoped/items.r").await.assert_status(201);
    bus.wait_for("items.r").await;
}

#[rwfw_macros::test(app = app)]
async fn on_postgres_a_role_without_pg_notify_gets_the_grant_to_run(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let app = boot(TestApp::builder().config("database.runtime_role", ROLE)).await;
    // Listening first: the heartbeat's ping needs pg_notify too.
    let bus = app.bus().await;
    exec(
        &app,
        "REVOKE EXECUTE ON FUNCTION pg_notify(text, text) FROM PUBLIC",
    )
    .await;
    let error = bus
        .app_bus()
        .publish(Message::new("items.s", "1"))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "the app's role cannot call pg_notify; run as a database admin: `GRANT EXECUTE ON \
             FUNCTION pg_notify(text, text) TO {ROLE}`"
        )
    );
}

// --- Postgres: the boot -------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn on_postgres_listen_url_passes_the_probe_on_the_same_database(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let config = app
        .config()
        .clone()
        .with_override("bus.listen_url", app.database_url())
        .unwrap();
    let _router = build_router(config).await.expect("the probe hears itself");
}

#[rwfw_macros::test(app = app)]
async fn on_postgres_listen_url_to_another_database_fails_the_probe(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let url = app.database_url();
    let (server, _) = url.rsplit_once('/').unwrap();
    let config = app
        .config()
        .clone()
        .with_override("bus.listen_url", format!("{server}/postgres"))
        .unwrap();
    let error = build_router(config).await.unwrap_err().to_string();
    assert!(
        error.starts_with("bus.listen_url does not hear what the app publishes:"),
        "{error}"
    );
    assert!(error.contains("database `postgres`"), "{error}");
}

// --- Postgres: the listener ---------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn on_postgres_the_listener_opens_on_the_first_subscription(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    assert_eq!(listeners(&app).await, Vec::<i32>::new());
    // A handler's subscription opens it (not the recorder of `app.bus()`).
    app.post("/busy/subscribe").await.assert_status(204);
    assert_eq!(listeners(&app).await.len(), 1);
    let bus = app.bus().await;
    let _one = bus.app_bus().subscribe(["a"]).await.unwrap();
    let _two = bus.app_bus().subscribe(["b"]).await.unwrap();
    assert_eq!(listeners(&app).await.len(), 1, "one LISTEN per app");
}

#[rwfw_macros::test(app = app)]
async fn on_postgres_close_ends_the_listener_connection(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    assert_eq!(listeners(&app).await.len(), 1);
    bus.app_bus().close();
    eventually(WAIT, "the listener's connection goes", async || {
        listeners(&app).await.is_empty()
    })
    .await;
}

/// sqlx reconnects on its own (`Ok(None)`): the gap comes once the ping is back.
#[rwfw_macros::test(app = app)]
async fn on_postgres_a_reconnection_of_sqlx_is_a_gap(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.t"]).await.unwrap();
    let before = listeners(&app).await;
    terminate_listeners(&app).await;
    assert_eq!(
        gap(next(&mut sub, Duration::from_secs(10)).await),
        GapReason::Resumed
    );
    assert!(bus.app_bus().is_listening());
    let after = listeners(&app).await;
    assert_eq!(after.len(), 1);
    assert_ne!(after, before);
    bus.app_bus()
        .publish(Message::new("items.t", "after"))
        .await
        .unwrap();
    assert_eq!(id(next(&mut sub, WAIT).await), "after");
}

/// An outage: the listener cannot reconnect. The gap comes when it listens again, not before,
/// to the old subscriptions and to one made during the outage; what committed in between is
/// lost.
#[rwfw_macros::test(app = app)]
async fn on_postgres_after_an_outage_the_gap_comes_when_the_bus_listens_again(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let mut old = bus.app_bus().subscribe(["items.u"]).await.unwrap();
    let name = current_database(&app).await;
    // No new connection, then the listener goes: sqlx's reconnection fails at once.
    admin_exec(
        &app,
        &format!("ALTER DATABASE \"{name}\" WITH ALLOW_CONNECTIONS false"),
    )
    .await;
    terminate_listeners(&app).await;
    eventually(WAIT, "the bus stops listening", async || {
        !bus.app_bus().is_listening()
    })
    .await;
    // Through the app's pool, which is open: lost, there is no replay.
    bus.app_bus()
        .publish(Message::new("items.u", "lost"))
        .await
        .unwrap();
    // A subscription made now waits 5 s and returns anyway.
    let mut new = bus.app_bus().subscribe(["items.u"]).await.unwrap();
    assert!(!bus.app_bus().is_listening());
    nothing(&mut old, SHORT).await;
    nothing(&mut new, SHORT).await;
    admin_exec(
        &app,
        &format!("ALTER DATABASE \"{name}\" WITH ALLOW_CONNECTIONS true"),
    )
    .await;
    for sub in [&mut old, &mut new] {
        assert_eq!(
            gap(next(sub, Duration::from_secs(30)).await),
            GapReason::Resumed
        );
    }
    bus.app_bus()
        .publish(Message::new("items.u", "after"))
        .await
        .unwrap();
    for sub in [&mut old, &mut new] {
        assert_eq!(id(next(sub, WAIT).await), "after");
    }
}

/// The ping goes and comes back through the app's pool, and reaches no subscription.
#[rwfw_macros::test]
async fn on_postgres_the_heartbeat_reaches_no_subscription() {
    let app = boot(TestApp::builder().config("bus.heartbeat_secs", 1)).await;
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.v"]).await.unwrap();
    let before = listeners(&app).await;
    nothing(&mut sub, Duration::from_millis(3500)).await;
    assert!(bus.app_bus().is_listening());
    assert_eq!(listeners(&app).await, before);
    assert!(bus.delivered().is_empty(), "{:?}", bus.delivered());
}

/// The server ends idle sessions after 1 s; the listener sends nothing after its LISTEN, and
/// stays.
#[rwfw_macros::test]
async fn on_postgres_the_listener_outlives_idle_session_timeout() {
    let app = boot(TestApp::builder().config("bus.heartbeat_secs", 1)).await;
    if !postgres(&app) {
        return;
    }
    let name = current_database(&app).await;
    exec(
        &app,
        &format!("ALTER DATABASE \"{name}\" SET idle_session_timeout = '1s'"),
    )
    .await;
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.w"]).await.unwrap();
    let before = listeners(&app).await;
    nothing(&mut sub, Duration::from_millis(3500)).await;
    assert_eq!(listeners(&app).await, before);
}

/// A ping that does not come back rebuilds the listener once; the gap comes after the new
/// LISTEN, not before.
#[rwfw_macros::test]
async fn on_postgres_a_lost_ping_rebuilds_the_listener() {
    let app = boot(TestApp::builder().config("bus.heartbeat_secs", 1)).await;
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.x"]).await.unwrap();
    let before = listeners(&app).await;
    bus.app_bus().__drop_own_pings(true);
    eventually(WAIT, "the heartbeat gives up", async || {
        !bus.app_bus().is_listening()
    })
    .await;
    bus.app_bus().__drop_own_pings(false);
    nothing(&mut sub, Duration::ZERO).await;
    assert_eq!(
        gap(next(&mut sub, Duration::from_secs(10)).await),
        GapReason::Resumed
    );
    let after = listeners(&app).await;
    assert_eq!(after.len(), 1);
    assert_ne!(after, before);
    // Once: past two heartbeats and a backoff, no second gap and the same listener.
    nothing(&mut sub, Duration::from_secs(4)).await;
    assert_eq!(listeners(&app).await, after);
}

/// A new listener that never hears its own ping (as behind a transaction-mode pooler) stops:
/// no listener stays open, and it does not try again for 10 minutes.
#[rwfw_macros::test]
async fn on_postgres_a_listener_that_never_hears_itself_stops() {
    let app = boot(TestApp::builder().config("bus.heartbeat_secs", 1)).await;
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let first = listeners(&app).await;
    bus.app_bus().__drop_own_pings(true);
    // The listener that heard goes after its deadline, and a new one opens.
    eventually(
        Duration::from_secs(10),
        "a new listener opens",
        async || {
            let now = listeners(&app).await;
            !now.is_empty() && now != first
        },
    )
    .await;
    // The new one never hears its ping: it goes, and the bus stops trying.
    eventually(Duration::from_secs(10), "no listener is left", async || {
        listeners(&app).await.is_empty()
    })
    .await;
    // Longer than the backoff could grow by now: a retry would open a listener in this window.
    let until = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < until {
        assert!(listeners(&app).await.is_empty(), "it tried again");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!bus.app_bus().is_listening());
}

/// The database goes away under the bus (as at the end of a test): the bus closes instead of
/// looping.
#[rwfw_macros::test(app = app)]
async fn on_postgres_a_dropped_database_closes_the_bus(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["items.y"]).await.unwrap();
    let name = current_database(&app).await;
    admin_exec(&app, &format!("DROP DATABASE \"{name}\" WITH (FORCE)")).await;
    let ended = tokio::time::timeout(Duration::from_secs(15), sub.recv()).await;
    assert_eq!(ended.expect("the subscription ends"), None);
    assert!(matches!(
        bus.app_bus().subscribe(["items.y"]).await.unwrap_err(),
        BusError::Closed
    ));
}
