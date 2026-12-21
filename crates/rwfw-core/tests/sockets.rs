//! R25: `streams::Socket`, its protocol and its calls. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.
//!
//! This binary is its own `[[test]]`: every `channel!` linked into a binary must name a channel
//! every app of that binary declares.

use std::sync::Mutex;
use std::time::Duration;

use axum::Router;
use axum::extract::Path;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::bus::Message;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::scope::Scope;
use rwfw_core::sql::sql;
use rwfw_core::streams::{Call, Channels, Socket, now_ms, rules};
use rwfw_core::testing::{TestApp, TestSocket};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

struct Dev;

#[async_trait::async_trait]
impl Module for Dev {
    fn name(&self) -> &str {
        "dev"
    }

    fn migrations(&self) -> Vec<Migration> {
        let mut migrations = vec![Migration::with_sqlite(
            "202612210101",
            "create_dev_notes",
            "CREATE TABLE dev_notes (id BIGSERIAL PRIMARY KEY, label TEXT NOT NULL)",
            "CREATE TABLE dev_notes (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL)",
        )];
        // The sessions a socket opened with a cookie checks: the auth module's tables, which
        // this crate does not have (`sign_in_admin` needs them).
        macro_rules! auth {
            ($version:literal, $file:literal) => {
                migrations.push(Migration::with_sqlite(
                    $version,
                    $file,
                    include_str!(concat!(
                        "../../modules/auth/src/migrations/",
                        $version,
                        "_",
                        $file,
                        ".sql"
                    )),
                    include_str!(concat!(
                        "../../modules/auth/src/migrations/",
                        $version,
                        "_",
                        $file,
                        ".sqlite.sql"
                    )),
                ))
            };
        }
        auth!("202605060000", "enable_pgcrypto");
        auth!("202605060001", "create_auth_schema");
        auth!("202605060002", "create_users_table");
        auth!("202605060003", "create_sessions_table");
        auth!("202605060004", "create_roles_table");
        auth!("202605060005", "create_permissions_table");
        auth!("202605060006", "create_user_roles_table");
        auth!("202605060007", "create_role_permissions_table");
        migrations.push(Migration::new(
            "202605060010",
            "add_session_oidc",
            include_str!("../../modules/auth/src/migrations/202605060010_add_session_oidc.sql"),
        ));
        auth!("202612050001", "hash_session_tokens");
        auth!("202612180001", "auth_tokens_and_email_verified_at");
        migrations
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route(declare("/devices/{id}/socket"), get(device_socket))
            .route(declare("/two-channels"), get(two_channels))
            .route(declare("/tenant-socket"), get(tenant_socket))
            .route(declare("/session-socket"), get(session_socket))
            .route(declare("/calls-only"), get(calls_only))
            .route(declare("/broken/{case}"), get(broken))
    }

    fn channels(&self, c: &mut Channels) {
        c.channel("dev.devices.{id}", rules::nobody);
        c.channel("dev.board", rules::nobody);
    }
}

/// The devices whose access a test took away.
static REVOKED: Mutex<Vec<i64>> = Mutex::new(Vec::new());

/// The devices whose check fails (an error, not a no).
static FAILING: Mutex<Vec<i64>> = Mutex::new(Vec::new());

/// The devices whose `dev.nothing` ran.
static RUNS: Mutex<Vec<i64>> = Mutex::new(Vec::new());

/// The device of `x-device: <id>`, which must be the path's.
fn device(headers: &HeaderMap, id: i64) -> Result<i64, AppError> {
    headers
        .get("x-device")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .filter(|device| *device == id)
        .ok_or_else(|| AppError::Unauthorized("no device".into()))
}

#[derive(Debug, Clone)]
struct DeviceAuth {
    id: i64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Hello {
    machine: String,
    #[serde(default)]
    count: u32,
}

async fn hello(call: Call<DeviceAuth>, hello: Hello) -> Result<Value, AppError> {
    Ok(json!({ "device": call.who().id, "key": call.key(), "machine": hello.machine }))
}

async fn nothing(call: Call<DeviceAuth>, _: ()) -> Result<(), AppError> {
    RUNS.lock().unwrap().push(call.who().id);
    Ok(())
}

async fn echo(_: Call<DeviceAuth>, text: String) -> Result<usize, AppError> {
    Ok(text.len())
}

#[derive(Deserialize)]
struct Note {
    label: String,
    #[serde(default)]
    fail: bool,
}

/// Insert a row in the call's transaction; with `fail`, then fail.
async fn note(call: Call<DeviceAuth>, note: Note) -> Result<(), AppError> {
    let label = note.label;
    sql!("INSERT INTO dev_notes (label) VALUES ({label})")
        .execute(call.db())
        .await?;
    if note.fail {
        return Err(AppError::BadRequest("the note failed".into()));
    }
    Ok(())
}

/// Publish in the call's transaction, on the device's channel; with `fail`, then fail.
async fn announce(call: Call<DeviceAuth>, fail: bool) -> Result<(), AppError> {
    let id = call.who().id;
    call.state()
        .bus
        .publish_in(
            call.db(),
            Message::new(rwfw_core::channel!("dev.devices.{id}", id)?, "x"),
        )
        .await?;
    if fail {
        return Err(AppError::BadRequest("the announcement failed".into()));
    }
    Ok(())
}

async fn scope_of<I: Send + Sync + 'static>(call: Call<I>, _: ()) -> Result<Value, AppError> {
    Ok(json!({ "user": call.scope().user_id(), "tenant": call.scope().tenant_id() }))
}

async fn fail(_: Call<DeviceAuth>, status: u16) -> Result<(), AppError> {
    Err(match status {
        404 => AppError::NotFound("no such task".into()),
        429 => AppError::too_many_requests(Some(Duration::from_secs(3))),
        _ => AppError::Internal(anyhow::anyhow!("the secret detail")),
    })
}

async fn boom(_: Call<DeviceAuth>, _: ()) -> Result<(), AppError> {
    panic!("the handler's panic")
}

async fn sleep(_: Call<DeviceAuth>, ms: u64) -> Result<u64, AppError> {
    tokio::time::sleep(Duration::from_millis(ms)).await;
    Ok(ms)
}

async fn big(_: Call<DeviceAuth>, bytes: usize) -> Result<String, AppError> {
    Ok("x".repeat(bytes))
}

async fn device_socket(
    socket: Socket,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let id = device(&headers, id)?;
    Ok(socket
        .channels([rwfw_core::channel!("dev.devices.{id}", id)?])
        .key(format!("device:{id}"))
        .user(uuid::Uuid::from_u128(id as u128))
        .with(DeviceAuth { id })
        .on("dev.hello", hello)
        .on("dev.nothing", nothing)
        .on("dev.fail", fail)
        .on("dev.boom", boom)
        .on("dev.sleep", sleep)
        .on("dev.big", big)
        .on("dev.echo", echo)
        .on("dev.note", note)
        .on("dev.announce", announce)
        .on("dev.scope", scope_of)
        .recheck(move |_state| async move {
            if FAILING.lock().unwrap().contains(&id) {
                return Err(AppError::Internal(anyhow::anyhow!("the check is down")));
            }
            Ok(!REVOKED.lock().unwrap().contains(&id))
        })
        .response())
}

/// Two channels, to see `streams.max_channels` cut the second.
async fn two_channels(socket: Socket) -> Result<Response, AppError> {
    Ok(socket
        .channels([
            rwfw_core::channel!("dev.devices.{id}", id = 1)?,
            rwfw_core::channel!("dev.board")?,
        ])
        .key("two:1")
        .no_recheck()
        .response())
}

/// A socket with its own scope.
async fn tenant_socket(socket: Socket) -> Response {
    socket
        .key("tenant:1")
        .scope(Scope::new().tenant("t1"))
        .on("dev.scope", scope_of)
        .no_recheck()
        .response()
}

/// A socket of a signed-in user, opened with the session's cookie.
async fn session_socket(user: rwfw_core::auth::CurrentUser, socket: Socket) -> Response {
    socket
        .key(format!("user:{}", user.id))
        .user(user.id)
        .on("dev.scope", scope_of)
        .no_recheck()
        .response()
}

async fn calls_only(socket: Socket) -> Response {
    socket
        .key("agent:1")
        .on("dev.nothing", |_: Call<()>, _: ()| async {
            Ok::<_, AppError>(())
        })
        .no_recheck()
        .response()
}

async fn broken(socket: Socket, Path(case): Path<String>) -> Response {
    let name = rwfw_core::channel!("dev.board").unwrap();
    match case.as_str() {
        "no-key" => socket.channels([name]).no_recheck().response(),
        "long-key" => socket
            .channels([name])
            .key("k".repeat(191))
            .no_recheck()
            .response(),
        "nothing" => socket.key("k").no_recheck().response(),
        "twice" => socket
            .key("k")
            .on("dev.a", |_: Call<()>, _: ()| async {
                Ok::<_, AppError>(())
            })
            .on("dev.a", |_: Call<()>, _: ()| async {
                Ok::<_, AppError>(())
            })
            .no_recheck()
            .response(),
        "reserved" => socket
            .key("k")
            .on("rwfw.a", |_: Call<()>, _: ()| async {
                Ok::<_, AppError>(())
            })
            .no_recheck()
            .response(),
        _ => socket
            .channels([rwfw_core::streams::ChannelName::unchecked("loose.things")])
            .key("k")
            .no_recheck()
            .response(),
    }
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

async fn open(app: &TestApp, id: i64) -> TestSocket {
    let mut socket = app
        .socket(&format!("/dev/devices/{id}/socket"))
        .header("x-device", &id.to_string())
        .open()
        .await;
    socket.assert_open().await;
    socket
}

#[rwfw_macros::test]
async fn a_socket_opens_and_sends_its_channels_messages() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    let bus = &app.state().bus;
    bus.publish(Message::new(
        rwfw_core::channel!("dev.devices.{id}", id = 7).unwrap(),
        981,
    ))
    .await
    .unwrap();
    let message = socket.assert_message("dev.devices.7").await;
    assert_eq!(message["id"], "981");
    assert!(message["at"].as_u64().is_some(), "{message}");
}

#[rwfw_macros::test]
async fn a_call_gets_its_reply_by_ref() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    let reply: Value = socket
        .call("dev.hello", json!({ "machine": "m1" }))
        .await
        .unwrap();
    assert_eq!(
        reply,
        json!({ "device": 7, "key": "device:7", "machine": "m1" })
    );
    let unit: Value = socket.call("dev.nothing", Value::Null).await.unwrap();
    assert_eq!(unit, Value::Null);
    let error = socket
        .call::<Value>("dev.nope", Value::Null)
        .await
        .unwrap_err();
    assert_eq!((error.status, error.error()), (404, "unknown call"));
    let error = socket
        .call::<Value>("dev.hello", json!({ "machine": 7 }))
        .await
        .unwrap_err();
    assert_eq!(error.status, 422);
    assert_eq!(
        error.body,
        json!({ "error": "invalid data", "field": "machine", "kind": "type" })
    );
    let error = socket
        .call::<Value>("dev.hello", json!({}))
        .await
        .unwrap_err();
    assert_eq!(
        error.body,
        json!({ "error": "invalid data", "kind": "missing" })
    );
}

#[rwfw_macros::test]
async fn a_calls_error_is_a_reply_and_the_socket_stays() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    let error = socket
        .call::<Value>("dev.fail", json!(404))
        .await
        .unwrap_err();
    assert_eq!(error.status, 404);
    assert_eq!(error.error(), "no such task");
    let error = socket
        .call::<Value>("dev.fail", json!(429))
        .await
        .unwrap_err();
    assert_eq!(error.status, 429);
    assert_eq!(error.body["retry"], 3000);
    let error = socket
        .call::<Value>("dev.fail", json!(500))
        .await
        .unwrap_err();
    assert_eq!(error.status, 500);
    assert_eq!(error.error(), "Internal server error");
    let error = socket
        .call::<Value>("dev.boom", Value::Null)
        .await
        .unwrap_err();
    assert_eq!(
        (error.status, error.error()),
        (500, "Internal server error")
    );
    let ok: u64 = socket.call("dev.sleep", json!(1)).await.unwrap();
    assert_eq!(ok, 1);
}

#[rwfw_macros::test]
async fn a_socket_of_calls_only_opens() {
    let app = app().await;
    let mut socket = app.socket("/dev/calls-only").open().await;
    socket.assert_open().await;
    let unit: Value = socket.call("dev.nothing", Value::Null).await.unwrap();
    assert_eq!(unit, Value::Null);
}

#[rwfw_macros::test]
async fn the_routes_own_401_comes_before_the_upgrade() {
    let app = app().await;
    let refused = app
        .socket("/dev/devices/7/socket")
        .header("x-device", "8")
        .refused()
        .await;
    assert_eq!(refused.status, 401);
    // A GET without the upgrade gets the upgrade's rejection.
    let response = app
        .get("/dev/calls-only")
        .header("connection", "upgrade")
        .send()
        .await;
    let status = response.status().as_u16();
    assert!([400, 426].contains(&status), "{status}");
}

#[rwfw_macros::test]
async fn a_programming_error_is_a_500() {
    let app = app().await;
    for case in [
        "no-key", "long-key", "nothing", "twice", "reserved", "loose",
    ] {
        let refused = app.socket(&format!("/dev/broken/{case}")).refused().await;
        assert_eq!(refused.status, 500, "{case}");
    }
}

#[rwfw_macros::test]
async fn the_origin_and_a_cookie_without_it_are_refused() {
    let app = app().await;
    let refused = app
        .socket("/dev/calls-only")
        .header("origin", "https://evil.example")
        .refused()
        .await;
    assert_eq!(refused.status, 403);
    let refused = app
        .socket("/dev/calls-only")
        .header("sec-fetch-site", "cross-site")
        .refused()
        .await;
    assert_eq!(refused.status, 403);
    let refused = app
        .socket("/dev/calls-only")
        .header("cookie", "rwfw_session=x")
        .refused()
        .await;
    assert_eq!(refused.status, 403);
    // Same host passes; a native client sends neither.
    let mut socket = app.socket("/dev/calls-only").same_origin().open().await;
    socket.assert_open().await;
}

#[rwfw_macros::test]
async fn a_frame_out_of_the_protocol_stops_with_invalid() {
    let app = app().await;
    for frame in [
        r#"not json"#,
        r#"{"call":"dev.nothing"}"#,
        r#"{"t":"what"}"#,
    ] {
        let mut socket = open(&app, 7).await;
        socket.send_raw(frame).await;
        socket.assert_stop("invalid").await;
        socket.assert_closed(4000).await;
    }
    let mut socket = open(&app, 7).await;
    socket.send_binary(b"\x00\x01").await;
    socket.assert_stop("invalid").await;
    socket.assert_closed(4000).await;
}

#[rwfw_macros::test]
async fn a_message_over_the_limit_closes_with_1009() {
    let app = TestApp::builder()
        .config("streams.socket_max_message_bytes", 1024)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 7).await;
    let big = json!({ "call": "dev.nothing", "ref": 1, "data": "x".repeat(2000) });
    socket.send_raw(&big.to_string()).await;
    socket.assert_closed(1009).await;
}

#[rwfw_macros::test]
async fn the_recheck_stops_the_socket_at_the_keys_notice() {
    let app = app().await;
    let mut socket = open(&app, 12).await;
    REVOKED.lock().unwrap().push(12);
    rwfw_core::streams::recheck_key(&app.state().bus, app.db(), "device:12")
        .await
        .unwrap();
    socket.assert_stop("denied").await;
    socket.assert_closed(4003).await;
}

#[rwfw_macros::test]
async fn a_call_rechecks_first_and_a_no_stops_the_socket() {
    let app = TestApp::builder()
        .config("streams.socket_call_recheck_secs", 0)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 13).await;
    let _: Value = socket.call("dev.nothing", Value::Null).await.unwrap();
    REVOKED.lock().unwrap().push(13);
    let error = socket
        .call::<Value>("dev.nothing", Value::Null)
        .await
        .unwrap_err();
    assert_eq!((error.status, error.error()), (403, "revoked"));
    socket.assert_stop("denied").await;
    socket.assert_closed(4003).await;
}

#[rwfw_macros::test]
async fn a_call_over_its_deadline_is_a_504_and_the_next_waits() {
    let app = TestApp::builder()
        .config("streams.socket_call_secs", 1)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 7).await;
    let slow = socket.send_call("dev.sleep", json!(1500)).await;
    let next = socket.send_call("dev.sleep", json!(1)).await;
    let reply = socket.reply(slow).await;
    assert_eq!(
        (reply["status"].clone(), reply["error"].clone()),
        (json!(504), json!("timeout"))
    );
    let reply = socket.reply(next).await;
    assert_eq!(reply["data"], 1);
}

#[rwfw_macros::test]
async fn bad_utf8_closes_with_1007() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    socket.send_invalid_utf8().await;
    socket.assert_closed(1007).await;
}

#[rwfw_macros::test]
async fn a_reply_over_the_limit_is_a_500() {
    let app = TestApp::builder()
        .config("streams.socket_max_reply_bytes", 1024)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 7).await;
    let error = socket
        .call::<Value>("dev.big", json!(2000))
        .await
        .unwrap_err();
    assert_eq!((error.status, error.error()), (500, "reply too large"));
    let ok: String = socket.call("dev.big", json!(10)).await.unwrap();
    assert_eq!(ok.len(), 10);
}

#[rwfw_macros::test]
async fn a_third_socket_of_a_key_evicts_its_oldest() {
    let app = app().await;
    let mut first = open(&app, 7).await;
    let mut second = open(&app, 7).await;
    let mut other = open(&app, 9).await;
    let mut third = open(&app, 7).await;
    first.assert_stop("full").await;
    first.assert_closed(4029).await;
    for socket in [&mut second, &mut other, &mut third] {
        let unit: Value = socket.call("dev.nothing", Value::Null).await.unwrap();
        assert_eq!(unit, Value::Null);
    }
}

#[rwfw_macros::test]
async fn without_a_sign_of_life_the_socket_ends_without_a_frame() {
    let app = TestApp::builder()
        .config("streams.tick_secs", 1)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 7).await;
    // 2 × 1 s + 1 s: the client said nothing.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    socket.assert_closed(1006).await;
    // A client that pings stays.
    let mut socket = open(&app, 7).await;
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(800)).await;
        socket.ping().await;
    }
    let unit: Value = socket.call("dev.nothing", Value::Null).await.unwrap();
    assert_eq!(unit, Value::Null);
}

fn on_postgres(app: &TestApp) -> bool {
    app.database_url().starts_with("postgres")
}

/// The first socket of an app starts the task that hears the notices, which subscribes a
/// moment later: a notice published before it is not heard (the next periodic check would
/// stop the socket).
async fn heard_notices() {
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Every frame that comes within `wait`, ticks left out.
async fn frames_within(socket: &mut TestSocket, wait: Duration) -> Vec<Value> {
    socket.listen(wait).await;
    let mut frames = Vec::new();
    while let Some(frame) = socket.next_within(Duration::from_millis(5)).await {
        if frame["t"] != "tick" {
            frames.push(frame);
        }
    }
    frames
}

#[rwfw_macros::test]
async fn a_since_behind_a_message_resyncs_and_a_current_one_does_not() {
    let app = app().await;
    // Past the slack of the bus's start, "since" is known.
    let _listening = app.bus().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    let bus = &app.state().bus;
    let channel = || rwfw_core::channel!("dev.devices.{id}", id = 7).unwrap();

    let before = now_ms();
    bus.publish(Message::new(channel(), "x")).await.unwrap();
    let mut behind = app
        .socket("/dev/devices/7/socket")
        .header("x-device", "7")
        .since(before)
        .open()
        .await;
    behind.assert_open().await;
    behind.assert_resync().await;

    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut current = app
        .socket("/dev/devices/9/socket")
        .header("x-device", "9")
        .since(now_ms())
        .open()
        .await;
    current.assert_open().await;
    let frames = frames_within(&mut current, Duration::from_millis(700)).await;
    assert!(frames.is_empty(), "{frames:?}");
}

#[rwfw_macros::test]
async fn a_gap_resyncs_and_the_tick_has_no_time_while_the_bus_is_out() {
    let app = TestApp::builder()
        .config("streams.tick_secs", 1)
        .config("bus.heartbeat_secs", 1)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 7).await;
    app.bus().await.gap().await;
    socket.assert_resync().await;
    // A gap alone leaves the bus listening: the tick is in sync, the instance has its time.
    let tick = socket.expect("tick").await;
    assert!(tick["at"].is_u64(), "{tick}");
    // Only on Postgres the bus can be out (its listener loses its pings), and then a tick says
    // no time until the bus is back, with a resync.
    if !on_postgres(&app) {
        return;
    }
    let bus = &app.state().bus;
    bus.__drop_own_pings(true);
    // The client pings, as a live one does, while it waits for the outage.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        assert!(tokio::time::Instant::now() < deadline, "the bus stayed in");
        socket.ping().await;
        match socket.next_within(Duration::from_millis(500)).await {
            Some(frame) if frame["t"] == "tick" && frame["at"].is_null() => break,
            Some(frame) => assert_ne!(frame["t"], "stop", "{frame}"),
            None => {}
        }
    }
    bus.__drop_own_pings(false);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let resync = loop {
        assert!(tokio::time::Instant::now() < deadline, "no resync");
        socket.ping().await;
        match socket.next_within(Duration::from_millis(500)).await {
            Some(frame) if frame["t"] == "resync" => break frame,
            Some(frame) => assert_ne!(frame["t"], "stop", "{frame}"),
            None => {}
        }
    };
    assert!(resync["at"].is_u64(), "{resync}");
}

#[rwfw_macros::test]
async fn the_servers_ping_comes_while_a_channel_publishes_without_pause() {
    let app = TestApp::builder()
        .config("streams.tick_secs", 1)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 7).await;
    let bus = &app.state().bus;
    for n in 0..25 {
        bus.publish(Message::new(
            rwfw_core::channel!("dev.devices.{id}", id = 7).unwrap(),
            n,
        ))
        .await
        .unwrap();
        socket.listen(Duration::from_millis(100)).await;
    }
    assert!(socket.pings() >= 2, "{} pings", socket.pings());
}

#[rwfw_macros::test]
async fn the_buss_end_stops_with_renew_and_the_close_4012() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    app.state().bus.close();
    let stop = socket.assert_stop("renew").await;
    let retry = stop["retry"].as_u64().unwrap();
    assert!((1_000..=10_000).contains(&retry), "{stop}");
    socket.assert_closed(4012).await;
}

#[rwfw_macros::test]
async fn max_channels_leaves_the_channels_over_it_out() {
    let app = TestApp::builder()
        .config("streams.max_channels", 1)
        .boot(build, run_migrations)
        .await;
    let mut socket = app.socket("/dev/two-channels").open().await;
    socket.assert_open().await;
    let bus = &app.state().bus;
    bus.publish(Message::new(rwfw_core::channel!("dev.board").unwrap(), "b"))
        .await
        .unwrap();
    bus.publish(Message::new(
        rwfw_core::channel!("dev.devices.{id}", id = 1).unwrap(),
        "d",
    ))
    .await
    .unwrap();
    let message = socket.assert_message("dev.devices.1").await;
    assert_eq!(message["id"], "d");
    let frames = frames_within(&mut socket, Duration::from_millis(400)).await;
    assert!(frames.is_empty(), "{frames:?}");
}

#[rwfw_macros::test]
async fn the_rate_of_opens_of_a_key_refuses_with_full() {
    let app = app().await;
    let mut sockets = Vec::new();
    for _ in 0..24 {
        let socket = app
            .socket("/dev/devices/7/socket")
            .header("x-device", "7")
            .open()
            .await;
        sockets.push(socket);
    }
    // The burst is 20 opens; those over it get a short retry (an evicted one, 60 s or more).
    let mut refused = None;
    for socket in sockets.iter_mut().skip(20) {
        let first = socket.next_frame().await.unwrap();
        if first["t"] == "stop" {
            refused = Some((first, socket));
            break;
        }
    }
    let (stop, socket) = refused.expect("an open the rate refused");
    assert_eq!(stop["reason"], "full", "{stop}");
    let retry = stop["retry"].as_u64().unwrap();
    assert!((1_000..=5_000).contains(&retry), "{stop}");
    socket.assert_closed(4029).await;
}

#[rwfw_macros::test]
async fn the_instance_ceiling_refuses_with_a_long_retry() {
    let app = TestApp::builder()
        .config("streams.max_total", 1)
        .boot(build, run_migrations)
        .await;
    let mut first = open(&app, 7).await;
    let mut second = app
        .socket("/dev/devices/9/socket")
        .header("x-device", "9")
        .open()
        .await;
    let stop = second.assert_stop("full").await;
    let retry = stop["retry"].as_u64().unwrap();
    assert!((60_000..=300_000).contains(&retry), "{stop}");
    second.assert_closed(4029).await;
    let unit: Value = first.call("dev.nothing", Value::Null).await.unwrap();
    assert_eq!(unit, Value::Null);
}

#[rwfw_macros::test]
async fn calls_sent_without_waiting_are_answered_in_order() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    let mut refs = Vec::new();
    for ms in [300, 1, 1] {
        refs.push(socket.send_call("dev.sleep", json!(ms)).await);
    }
    let mut replies = Vec::new();
    while replies.len() < 3 {
        let frame = socket.next_frame().await.unwrap();
        if frame["t"] == "reply" {
            replies.push(frame["ref"].as_u64().unwrap());
        }
    }
    assert_eq!(replies, refs);
}

#[rwfw_macros::test]
async fn a_full_queue_by_count_answers_busy() {
    let app = TestApp::builder()
        .config("streams.socket_queue", 1)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 7).await;
    let running = socket.send_call("dev.sleep", json!(1000)).await;
    // Let the first leave the queue for its run.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let queued = socket.send_call("dev.sleep", json!(1)).await;
    let refused = socket.send_call("dev.sleep", json!(1)).await;
    let reply = socket.reply(refused).await;
    assert_eq!(
        (reply["status"].clone(), reply["error"].clone()),
        (json!(503), json!("busy"))
    );
    assert_eq!(socket.reply(running).await["data"], 1000);
    assert_eq!(socket.reply(queued).await["data"], 1);
}

#[rwfw_macros::test]
async fn a_full_queue_by_bytes_answers_busy() {
    let app = TestApp::builder()
        .config("streams.socket_queue", 100)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 7).await;
    let running = socket.send_call("dev.sleep", json!(1500)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    // 10 calls of ~15 KB, each under the frame limit, over the 128 KiB a queue holds.
    let text = "x".repeat(15_000);
    let mut refs = Vec::new();
    for _ in 0..10 {
        refs.push(socket.send_call("dev.echo", json!(text)).await);
    }
    let mut busy = 0;
    let mut done = 0;
    for reference in refs {
        let reply = socket.reply(reference).await;
        if reply["status"] == 503 {
            assert_eq!(reply["error"], "busy", "{reply}");
            busy += 1;
        } else {
            assert_eq!(reply["data"], 15_000, "{reply}");
            done += 1;
        }
    }
    assert!(busy >= 1, "{busy} busy, {done} done");
    assert!(done >= 1, "{busy} busy, {done} done");
    assert_eq!(socket.reply(running).await["data"], 1500);
}

#[rwfw_macros::test]
async fn the_instances_calls_in_flight_are_shared_by_its_sockets() {
    let app = TestApp::builder()
        .config("streams.socket_calls_in_flight", 1)
        .boot(build, run_migrations)
        .await;
    let mut a = open(&app, 7).await;
    let mut b = open(&app, 9).await;
    let running = a.send_call("dev.sleep", json!(1000)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let error = b
        .call::<Value>("dev.nothing", Value::Null)
        .await
        .unwrap_err();
    assert_eq!((error.status, error.error()), (503, "busy"));
    assert_eq!(a.reply(running).await["data"], 1000);
    let unit: Value = b.call("dev.nothing", Value::Null).await.unwrap();
    assert_eq!(unit, Value::Null);
}

#[rwfw_macros::test]
async fn the_rate_of_calls_is_the_keys_across_its_sockets() {
    let app = TestApp::builder()
        .config("streams.socket_calls_per_minute", 60)
        .boot(build, run_migrations)
        .await;
    let mut a = open(&app, 7).await;
    let mut b = open(&app, 7).await;
    // The burst is 20.
    for n in 0..20 {
        let socket = if n % 2 == 0 { &mut a } else { &mut b };
        let unit: Value = socket.call("dev.nothing", Value::Null).await.unwrap();
        assert_eq!(unit, Value::Null);
    }
    let error = a
        .call::<Value>("dev.nothing", Value::Null)
        .await
        .unwrap_err();
    assert_eq!((error.status, error.error()), (429, "too many calls"));
    assert!(error.body["retry"].as_u64().unwrap() > 0, "{}", error.body);
}

#[rwfw_macros::test]
async fn a_recheck_that_fails_is_a_503_and_the_handler_does_not_run() {
    let app = TestApp::builder()
        .config("streams.socket_call_recheck_secs", 0)
        .boot(build, run_migrations)
        .await;
    let mut socket = open(&app, 14).await;
    FAILING.lock().unwrap().push(14);
    let error = socket
        .call::<Value>("dev.nothing", Value::Null)
        .await
        .unwrap_err();
    assert_eq!((error.status, error.error()), (503, "recheck failed"));
    assert!(!RUNS.lock().unwrap().contains(&14));
    // The socket stays: once the check answers, the call runs.
    FAILING.lock().unwrap().retain(|id| *id != 14);
    let unit: Value = socket.call("dev.nothing", Value::Null).await.unwrap();
    assert_eq!(unit, Value::Null);
    assert!(RUNS.lock().unwrap().contains(&14));
}

#[rwfw_macros::test]
async fn the_stop_waits_for_the_call_in_flight_and_refuses_the_queued() {
    let app = app().await;
    let mut socket = open(&app, 15).await;
    // The notice comes within 2 s: the call runs through it.
    let running = socket.send_call("dev.sleep", json!(2300)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let queued = socket.send_call("dev.nothing", Value::Null).await;
    REVOKED.lock().unwrap().push(15);
    rwfw_core::streams::recheck_key(&app.state().bus, app.db(), "device:15")
        .await
        .unwrap();
    let mut seen: Vec<Value> = Vec::new();
    loop {
        let frame = socket.next_frame().await.expect("a stop before the Close");
        if frame["t"] == "tick" {
            continue;
        }
        let stop = frame["t"] == "stop";
        seen.push(frame);
        if stop {
            break;
        }
    }
    let at = |wanted: u64| {
        seen.iter()
            .position(|f| f["t"] == "reply" && f["ref"] == wanted)
    };
    let stop_at = seen.len() - 1;
    let running_at = at(running).expect("the in-flight call's reply");
    assert!(running_at < stop_at, "{seen:?}");
    assert_eq!(seen[running_at]["data"], 2300);
    if let Some(queued_at) = at(queued) {
        assert_eq!(seen[queued_at]["status"], 503, "{seen:?}");
        assert_eq!(seen[queued_at]["error"], "closing", "{seen:?}");
    }
    assert_eq!(seen[stop_at]["reason"], "denied");
    socket.assert_closed(4003).await;
}

#[rwfw_macros::test]
async fn a_calls_db_commits_on_ok_and_rolls_back_on_an_error() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    let _: Value = socket
        .call("dev.note", json!({ "label": "kept" }))
        .await
        .unwrap();
    app.assert_database_has("dev_notes", json!({ "label": "kept" }))
        .await;
    // On SQLite the call's db has no transaction: each statement commits on its own, so
    // there is nothing to roll back.
    if !on_postgres(&app) {
        return;
    }
    let error = socket
        .call::<Value>("dev.note", json!({ "label": "lost", "fail": true }))
        .await
        .unwrap_err();
    assert_eq!(error.status, 400);
    app.assert_database_missing("dev_notes", json!({ "label": "lost" }))
        .await;
}

#[rwfw_macros::test]
async fn the_calls_scope_is_the_users_unless_the_route_gives_another() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    let scope: Value = socket.call("dev.scope", Value::Null).await.unwrap();
    assert_eq!(
        scope,
        json!({ "user": uuid::Uuid::from_u128(7).to_string(), "tenant": null })
    );
    let mut tenant = app.socket("/dev/tenant-socket").open().await;
    tenant.assert_open().await;
    let scope: Value = tenant.call("dev.scope", Value::Null).await.unwrap();
    assert_eq!(scope, json!({ "user": null, "tenant": "t1" }));
}

#[rwfw_macros::test]
async fn a_publish_in_a_call_reaches_the_socket_after_the_reply() {
    let app = app().await;
    let mut socket = open(&app, 7).await;
    let _: Value = socket.call("dev.announce", json!(false)).await.unwrap();
    let message = socket.assert_message("dev.devices.7").await;
    assert_eq!(message["id"], "x");
    // On SQLite the publish does not wait for a transaction, so only Postgres can drop it.
    if !on_postgres(&app) {
        return;
    }
    let error = socket
        .call::<Value>("dev.announce", json!(true))
        .await
        .unwrap_err();
    assert_eq!(error.status, 400);
    let frames = frames_within(&mut socket, Duration::from_secs(1)).await;
    assert!(
        frames.iter().all(|frame| frame["t"] != "message"),
        "{frames:?}"
    );
}

#[rwfw_macros::test]
async fn recheck_user_stops_the_sockets_of_the_user() {
    let app = app().await;
    let mut socket = open(&app, 18).await;
    heard_notices().await;
    REVOKED.lock().unwrap().push(18);
    rwfw_core::streams::recheck_user(&app.state().bus, app.db(), uuid::Uuid::from_u128(18))
        .await
        .unwrap();
    socket.assert_stop("denied").await;
    socket.assert_closed(4003).await;
}

#[rwfw_macros::test]
async fn a_socket_with_the_sessions_cookie_stops_at_the_sign_out() {
    let app = app().await;
    app.sign_in_admin().await;
    let mut socket = app.socket("/dev/session-socket").session().open().await;
    socket.assert_open().await;
    let scope: Value = socket.call("dev.scope", Value::Null).await.unwrap();
    assert!(scope["user"].is_string(), "{scope}");
    heard_notices().await;
    app.sign_out().await;
    socket.assert_stop("signed_out").await;
    socket.assert_closed(4001).await;
}
