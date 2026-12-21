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
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::streams::{Call, Channels, Socket, rules};
use rwfw_core::testing::{TestApp, TestSocket};
use serde::{Deserialize, Serialize};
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

async fn nothing(_: Call<DeviceAuth>, _: ()) -> Result<(), AppError> {
    Ok(())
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
        .recheck(move |_state| async move { Ok(!REVOKED.lock().unwrap().contains(&id)) })
        .response())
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
