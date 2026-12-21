//! R25: the presence of `streams::Socket` and `streams::Data`. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`, where the tests of two instances run too.
//!
//! The actor does not start in the harness: each test runs its rounds with
//! `app.streams().sweep()`, after the `travel` it wants. This binary is its own `[[test]]`:
//! every `channel!` linked into a binary must name a channel every app of that binary declares.

use std::time::Duration;

use axum::Router;
use axum::extract::Path;
use axum::response::Response;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::sql::sql;
use rwfw_core::streams::{Call, Channels, Data, Socket, rules};
use rwfw_core::testing::{TestApp, TestSocket};
use serde_json::{Value, json};

struct Dev;

#[async_trait::async_trait]
impl Module for Dev {
    fn name(&self) -> &str {
        "dev"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route(declare("/devices/{id}/socket"), get(device_socket))
            .route(declare("/devices/{id}/data"), get(device_data))
            .route(declare("/keyless/data"), get(keyless_data))
    }

    fn channels(&self, c: &mut Channels) {
        c.channel("dev.devices.{id}", rules::nobody);
        c.channel("dev.board", rules::nobody);
        c.channel("dev.workspaces.{ws}", rules::nobody);
    }
}

const BOARD: &str = "dev.board";

/// The device says which workspace it is in.
async fn workspace(call: Call<()>, ws: i64) -> Result<(), AppError> {
    call.presence()
        .channels([rwfw_core::channel!("dev.workspaces.{ws}", ws)?])
        .await
}

async fn device_socket(socket: Socket, Path(id): Path<i64>) -> Result<Response, AppError> {
    Ok(socket
        .channels([rwfw_core::channel!("dev.devices.{id}", id)?])
        .key(format!("device:{id}"))
        .presence([rwfw_core::channel!("dev.board")?])
        .on("dev.workspace", workspace)
        .no_recheck()
        .response())
}

async fn device_data(data: Data, Path(id): Path<i64>) -> Result<Response, AppError> {
    Ok(data
        .channels([rwfw_core::channel!("dev.devices.{id}", id)?])
        .key(format!("device:{id}"))
        .presence([rwfw_core::channel!("dev.board")?])
        .no_recheck()
        .response())
}

async fn keyless_data(data: Data) -> Result<Response, AppError> {
    Ok(data
        .channels([rwfw_core::channel!("dev.board")?])
        .presence([rwfw_core::channel!("dev.board")?])
        .no_recheck()
        .response())
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Dev)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Dev)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::boot(build, run_migrations).await
}

fn postgres(app: &TestApp) -> bool {
    app.database_url().starts_with("postgres")
}

async fn open(app: &TestApp, id: i64) -> TestSocket {
    let mut socket = app
        .socket(&format!("/dev/devices/{id}/socket"))
        .open()
        .await;
    socket.assert_open().await;
    socket
}

/// The presence rows of `key`: whether each is closing.
async fn rows(app: &TestApp, key: &str) -> Vec<bool> {
    let rows = sql!("SELECT closing FROM rwfw_presence WHERE key = {key}")
        .all(&app.state().db)
        .await
        .unwrap();
    rows.iter()
        .map(|row| {
            row.try_get::<bool>("", "closing")
                .or_else(|_| row.try_get::<i64>("", "closing").map(|n| n != 0))
                .unwrap()
        })
        .collect()
}

/// Until the socket's end reached the server: its guard left the set.
async fn until_left(app: &TestApp) {
    until_connections(app, 0).await;
}

/// Until the presence set of the instance has `count` connections.
async fn until_connections(app: &TestApp, count: usize) {
    for _ in 0..100 {
        let health = app.get("/health").await.json_value();
        if health["streams"]["presence"]["connections"] == json!(count) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the connection never left the presence set");
}

#[rwfw_macros::test]
async fn a_socket_is_online_after_the_round_and_the_board_hears_it() {
    let app = app().await;
    let _socket = open(&app, 7).await;
    app.streams().assert_offline("device:7").await;

    let bus = app.bus().await;
    app.streams().sweep().await;
    bus.wait_for(BOARD).await;
    app.streams().assert_online("device:7").await;
    app.streams().assert_connected("device:7").await;
    assert_eq!(rows(&app, "device:7").await, [false]);
    // The notice has no key: the page reads the table again.
    assert_eq!(bus.wait_for(BOARD).await.id(), "");
}

#[rwfw_macros::test]
async fn a_second_connection_tells_again_and_a_close_waits_the_grace() {
    let app = app().await;
    let mut first = open(&app, 7).await;
    app.streams().sweep().await;
    let bus = app.bus().await;
    let _second = open(&app, 7).await;
    app.streams().sweep().await;
    // An entry always tells: the page reads the table again, and nothing blinks.
    bus.wait_for(BOARD).await;
    assert_eq!(rows(&app, "device:7").await.len(), 2);

    first.close().await;
    until_connections(&app, 1).await;
    // The second one is still there.
    app.streams().sweep().await;
    app.streams().assert_connected("device:7").await;
}

#[rwfw_macros::test]
async fn a_closed_socket_is_online_in_the_grace_and_offline_after() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    app.streams().sweep().await;
    socket.close().await;
    until_left(&app).await;

    let bus = app.bus().await;
    app.streams().sweep().await;
    // Closing: online for the page, not connected for "delivered", and no notice yet.
    app.streams().assert_online("device:7").await;
    assert!(
        !app.state()
            .streams
            .connected(&app.state().db, "device:7")
            .await
            .unwrap()
    );
    assert_eq!(rows(&app, "device:7").await, [true]);
    bus.settle().await;
    bus.assert_not_delivered(BOARD);

    app.travel(chrono::Duration::seconds(16));
    app.streams().sweep().await;
    app.streams().assert_offline("device:7").await;
    bus.wait_for(BOARD).await;
    assert!(rows(&app, "device:7").await.is_empty());
}

#[rwfw_macros::test]
async fn a_reconnection_in_the_grace_never_goes_offline() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    app.streams().sweep().await;
    socket.close().await;
    until_left(&app).await;
    app.streams().sweep().await;

    let _again = open(&app, 7).await;
    app.travel(chrono::Duration::seconds(5));
    app.streams().sweep().await;
    app.streams().assert_connected("device:7").await;

    // The old row goes; the key keeps the new one, so the board hears only the entry.
    app.travel(chrono::Duration::seconds(16));
    let bus = app.bus().await;
    app.streams().sweep().await;
    app.streams().assert_online("device:7").await;
    assert_eq!(rows(&app, "device:7").await, [false]);
    bus.settle().await;
    bus.assert_not_delivered(BOARD);
}

#[rwfw_macros::test]
async fn the_sweep_tells_each_channel_once_for_the_keys_gone() {
    let app = app().await;
    let mut seven = open(&app, 7).await;
    let mut nine = open(&app, 9).await;
    app.streams().sweep().await;
    seven.close().await;
    nine.close().await;
    until_left(&app).await;
    app.streams().sweep().await;

    app.travel(chrono::Duration::seconds(16));
    let bus = app.bus().await;
    app.streams().sweep().await;
    bus.wait_for(BOARD).await;
    app.streams().assert_offline("device:7").await;
    app.streams().assert_offline("device:9").await;
    if !postgres(&app) {
        // The memory bus does not fold: one message on the channel for both keys.
        let on_board = bus
            .delivered()
            .iter()
            .filter(|message| message.channel() == BOARD)
            .count();
        assert_eq!(on_board, 1);
    }
}

#[rwfw_macros::test]
async fn a_dropped_connection_closes_its_row_by_the_guard() {
    let app = app().await;
    let socket = open(&app, 7).await;
    app.streams().sweep().await;
    socket.drop_connection();
    until_left(&app).await;
    app.streams().sweep().await;
    assert_eq!(rows(&app, "device:7").await, [true]);
}

#[rwfw_macros::test]
async fn a_row_deleted_by_hand_comes_back_with_a_notice() {
    let app = app().await;
    let _socket = open(&app, 7).await;
    app.streams().sweep().await;
    sql!("DELETE FROM rwfw_presence")
        .execute(&app.state().db)
        .await
        .unwrap();
    app.streams().assert_offline("device:7").await;

    let bus = app.bus().await;
    app.streams().sweep().await;
    bus.wait_for(BOARD).await;
    app.streams().assert_connected("device:7").await;
}

#[rwfw_macros::test]
async fn a_connection_past_the_cap_goes_offline() {
    let app = app().await;
    let _socket = open(&app, 7).await;
    app.streams().sweep().await;
    // 1.2 × max_lifetime_secs (3600): the row's own cap, and the set's.
    app.travel(chrono::Duration::seconds(4321));
    let bus = app.bus().await;
    app.streams().sweep().await;
    app.streams().assert_offline("device:7").await;
    bus.wait_for(BOARD).await;
    // It does not come back in the next round.
    app.streams().sweep().await;
    app.streams().assert_offline("device:7").await;
}

#[rwfw_macros::test]
async fn a_failed_round_keeps_the_set_and_the_missing_table_answers_500() {
    let app = app().await;
    let _socket = open(&app, 7).await;
    sql!("DROP TABLE rwfw_presence")
        .execute(app.db())
        .await
        .unwrap();
    assert!(app.streams().try_sweep().await.is_err());
    let health = app.get("/health").await.json_value();
    assert_eq!(health["streams"]["presence"]["failing"], json!(true));
    assert_eq!(health["streams"]["presence"]["table"], json!("missing"));

    let refused = app.socket("/dev/devices/9/socket").refused().await;
    assert_eq!(refused.status, 500);
    let body: Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(
        body["error"],
        json!("the rwfw_presence table is missing: run the app's migrate command")
    );

    // The table back: the next round writes what the set kept.
    let create = if postgres(&app) {
        include_str!("../src/migrations/202612210001_create_rwfw_presence.sql")
    } else {
        include_str!("../src/migrations/202612210001_create_rwfw_presence.sqlite.sql")
    };
    use sea_orm::ConnectionTrait;
    app.db().execute_unprepared(create).await.unwrap();
    app.streams().sweep().await;
    app.streams().assert_connected("device:7").await;
    let health = app.get("/health").await.json_value();
    assert_eq!(health["streams"]["presence"]["failing"], json!(false));
    assert_eq!(health["streams"]["presence"]["table"], json!("ok"));
}

#[rwfw_macros::test]
async fn a_refusal_looks_for_the_table_again() {
    let app = app().await;
    sql!("DROP TABLE rwfw_presence")
        .execute(app.db())
        .await
        .unwrap();
    assert!(app.streams().try_sweep().await.is_err());
    // A migrate after the boot, and no round since.
    let create = if postgres(&app) {
        include_str!("../src/migrations/202612210001_create_rwfw_presence.sql")
    } else {
        include_str!("../src/migrations/202612210001_create_rwfw_presence.sqlite.sql")
    };
    use sea_orm::ConnectionTrait;
    app.db().execute_unprepared(create).await.unwrap();

    // The refusal still answers 500, and looks for the table behind it.
    let refused = app.socket("/dev/devices/9/socket").refused().await;
    assert_eq!(refused.status, 500);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let health = app.get("/health").await.json_value();
        if health["streams"]["presence"]["table"] == json!("ok") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the table is still missing"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let _socket = open(&app, 9).await;
    app.streams().sweep().await;
    app.streams().assert_connected("device:9").await;
}

#[rwfw_macros::test]
async fn online_keys_reads_many_at_once() {
    let app = app().await;
    let _seven = open(&app, 7).await;
    let _nine = open(&app, 9).await;
    app.streams().sweep().await;
    let streams = &app.state().streams;
    let db = &app.state().db;
    let online = streams
        .online_keys(db, ["device:7", "device:8", "device:9"])
        .await
        .unwrap();
    let mut online: Vec<String> = online.into_iter().collect();
    online.sort();
    assert_eq!(online, ["device:7", "device:9"]);
    assert!(
        streams
            .online_keys(db, Vec::<String>::new())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(streams.online(db, "device:7").await.unwrap());
    assert!(!streams.online(db, "device:8").await.unwrap());
}

#[rwfw_macros::test]
async fn a_call_changes_the_channels_and_both_hear_it() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    app.streams().sweep().await;

    socket
        .call::<Value>("dev.workspace", json!(2))
        .await
        .unwrap();
    let bus = app.bus().await;
    app.streams().sweep().await;
    bus.wait_for(BOARD).await;
    bus.wait_for("dev.workspaces.2").await;

    // Gone: the new channel hears it, the old one no more.
    socket.close().await;
    until_left(&app).await;
    app.streams().sweep().await;
    app.travel(chrono::Duration::seconds(16));
    let bus = app.bus().await;
    app.streams().sweep().await;
    bus.wait_for("dev.workspaces.2").await;
    bus.settle().await;
    bus.assert_not_delivered(BOARD);
}

#[rwfw_macros::test]
async fn a_data_stream_keeps_its_key_online() {
    let app = app().await;
    let mut stream = app
        .data_stream("/dev/devices/7/data")
        .same_origin()
        .open()
        .await;
    stream.wait_for("rwfw-open").await;
    app.streams().sweep().await;
    app.streams().assert_connected("device:7").await;
    drop(stream);
    until_left(&app).await;
    app.streams().sweep().await;
    assert_eq!(rows(&app, "device:7").await, [true]);
}

#[rwfw_macros::test]
async fn a_data_stream_with_presence_and_no_key_is_a_500() {
    let app = app().await;
    let response = app
        .get("/dev/keyless/data")
        .header("sec-fetch-site", "same-origin")
        .await;
    assert_eq!(response.status().as_u16(), 500);
}

// Two instances on one database: Postgres only, as the bus's.

#[rwfw_macros::test]
async fn the_other_instance_reads_and_hears_the_presence() {
    let app = app().await;
    if !postgres(&app) {
        return;
    }
    let other = app.another_instance(build).await;
    let other_bus = other.bus().await;
    let mut socket = open(&app, 7).await;
    app.streams().sweep().await;
    other_bus.wait_for(BOARD).await;
    other.streams().assert_connected("device:7").await;

    // The other sweeps the rows this one left.
    socket.close().await;
    until_left(&app).await;
    app.streams().sweep().await;
    app.travel(chrono::Duration::seconds(16));
    let bus = app.bus().await;
    other.streams().sweep().await;
    bus.wait_for(BOARD).await;
    app.streams().assert_offline("device:7").await;
}

#[rwfw_macros::test]
async fn two_instances_entering_together_keep_both_rows() {
    let app = app().await;
    if !postgres(&app) {
        return;
    }
    let other = app.another_instance(build).await;
    let _here = open(&app, 7).await;
    let _there = open(&other, 7).await;
    let (here, there) = (app.streams(), other.streams());
    let (a, b) = tokio::join!(here.try_sweep(), there.try_sweep());
    a.unwrap();
    b.unwrap();
    assert_eq!(rows(&app, "device:7").await, [false, false]);
    app.streams().assert_connected("device:7").await;
}
