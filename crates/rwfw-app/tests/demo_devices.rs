//! R25: the dogfood's fake device. The page `/demo/devices` creates it (its token is shown once),
//! lists it with its presence, sends it jobs and revokes it; the device is the socket
//! `GET /api/demo/devices/socket` with its Bearer token and the calls `demo.hello`,
//! `demo.pending` and `demo.done`. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`,
//! where the test of two instances runs too.
//!
//! This binary registers a module of its own (`sesstest`), for the socket opened with a session's
//! cookie: the demo has no route for it.

use std::time::Duration;

use axum::response::Response;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::module::{Module, ModuleRegistration};
use rwfw_core::routes::declare;
use rwfw_core::sql::sql;
use rwfw_core::streams::{Call, Socket};
use rwfw_core::testing::{TestApp, TestSocket, UserFactory};
use serde_json::{Value, json};

const SOCKET: &str = "/api/demo/devices/socket";

/// The token of the page's `<x-stream>`.
fn stream_token(page: &str) -> String {
    let marker = "<rwfw-stream channel=\"";
    let start = page.find(marker).expect("the page has an <x-stream>") + marker.len();
    page[start..start + page[start..].find('"').unwrap()].to_string()
}

/// A device made through the page's form: its id and the token the page shows once.
async fn create_device(app: &TestApp, name: &str) -> (i64, String) {
    let page = app
        .post("/demo/devices")
        .form(&[("name", name)])
        .await
        .assert_ok()
        .text();
    let marker = "id=\"device-token\"";
    let at = page.find(marker).expect("the page shows the token") + marker.len();
    let from = at + page[at..].find('>').unwrap() + 1;
    let token = page[from..from + page[from..].find('<').unwrap()]
        .trim()
        .to_string();
    assert!(token.starts_with("demo_"), "{token}");
    let hash = rwfw_core::auth::token_hash(&token);
    let id = sql!("SELECT id FROM demo_devices WHERE token_hash = {hash}")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "id")
        .unwrap();
    (id, token)
}

async fn open(app: &TestApp, token: &str) -> TestSocket {
    let mut socket = app
        .socket(SOCKET)
        .header("authorization", &format!("Bearer {token}"))
        .open()
        .await;
    socket.assert_open().await;
    socket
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
    panic!("the instance never had {count} presence connections");
}

fn postgres(app: &TestApp) -> bool {
    app.database_url().starts_with("postgres")
}

#[rwfw_macros::test]
async fn a_device_opens_its_socket_with_its_token(app: TestApp) {
    let (id, token) = create_device(&app, "lab").await;
    let mut socket = open(&app, &token).await;
    let reply: Value = socket
        .call("demo.hello", json!({ "machine": "m1" }))
        .await
        .unwrap();
    assert_eq!(reply, json!({ "device": id }));
    let pending: Vec<Value> = socket.call("demo.pending", json!(null)).await.unwrap();
    assert!(pending.is_empty(), "{pending:?}");
    // `demo.hello` committed the machine: the page shows it.
    app.get("/demo/devices")
        .await
        .assert_ok()
        .assert_select_text(&format!("#device-{id} .device-machine"), "m1");

    // No Bearer, a wrong one and one that is not a Bearer: 401 in JSON, before the upgrade.
    let refused = app.socket(SOCKET).refused().await;
    assert_eq!(refused.status, 401, "{refused:?}");
    assert!(
        serde_json::from_str::<Value>(&refused.body).is_ok_and(|body| body["error"].is_string()),
        "{refused:?}"
    );
    let refused = app
        .socket(SOCKET)
        .header("authorization", "Bearer demo_wrong")
        .refused()
        .await;
    assert_eq!(refused.status, 401, "{refused:?}");
    let refused = app
        .socket(SOCKET)
        .header("authorization", &format!("Basic {token}"))
        .refused()
        .await;
    assert_eq!(refused.status, 401, "{refused:?}");
}

#[rwfw_macros::test]
async fn the_presence_refreshes_the_page(app: TestApp) {
    let (id, token) = create_device(&app, "lab").await;
    let page = app.get("/demo/devices").await.assert_ok();
    let page = page.assert_select_text(&format!("#device-{id} .device-state"), "offline");
    let mut stream = app.stream(&[&stream_token(&page.text())]).open().await;
    stream.wait_for("rwfw-open").await;

    let mut socket = open(&app, &token).await;
    app.streams().sweep().await;
    stream.assert_refresh().await;
    app.streams().assert_online(&format!("device:{id}")).await;
    app.get("/demo/devices")
        .await
        .assert_ok()
        .assert_select_text(&format!("#device-{id} .device-state"), "online");

    // It closes: the grace keeps it online for a while, then it is gone.
    socket.close().await;
    until_connections(&app, 0).await;
    app.streams().sweep().await;
    app.streams().assert_online(&format!("device:{id}")).await;
    app.travel(chrono::Duration::seconds(16));
    app.streams().sweep().await;
    app.streams().assert_offline(&format!("device:{id}")).await;
    stream.assert_refresh().await;
    app.get("/demo/devices")
        .await
        .assert_ok()
        .assert_select_text(&format!("#device-{id} .device-state"), "offline");
}

#[rwfw_macros::test]
async fn revoking_a_device_closes_its_socket(app: TestApp) {
    let (id, token) = create_device(&app, "lab").await;
    let mut socket = open(&app, &token).await;
    // The task that hears the notices subscribes a moment after the first stream of an instance
    // opens: a `recheck_key` published before it would be lost.
    tokio::time::sleep(Duration::from_millis(500)).await;
    app.post(&format!("/demo/devices/{id}/revoke"))
        .await
        .assert_redirect("/demo/devices");
    socket.assert_stop("denied").await;
    socket.assert_closed(4003).await;
    let refused = app
        .socket(SOCKET)
        .header("authorization", &format!("Bearer {token}"))
        .refused()
        .await;
    assert_eq!(refused.status, 401, "{refused:?}");
    app.get("/demo/devices")
        .await
        .assert_ok()
        .assert_select_text(&format!("#device-{id} .device-state"), "revoked");
}

#[rwfw_macros::test]
async fn a_job_reaches_the_device_or_waits_for_its_pending(app: TestApp) {
    let (id, token) = create_device(&app, "lab").await;
    let (other_id, _) = create_device(&app, "other").await;
    let jobs = format!("/demo/devices/{id}/jobs");

    // Connected: the job arrives as a message of the device's channel, and the page says so.
    let mut socket = open(&app, &token).await;
    // `connected` reads the presence's row, which the actor writes at its round: run it now.
    app.streams().sweep().await;
    let response = app
        .post(&jobs)
        .form(&[("body", "first")])
        .await
        .assert_redirect("/demo/devices");
    let flash = response.carried().and_then(|carried| carried.flash.clone());
    assert!(
        flash
            .as_ref()
            .and_then(|flash| flash.success.as_deref())
            .is_some_and(|text| text.contains("is connected")),
        "{flash:?}"
    );
    let message = socket.assert_message(&format!("demo.devices.{id}")).await;
    let first: i64 = message["id"].as_str().unwrap().parse().unwrap();
    let pending: Vec<Value> = socket.call("demo.pending", json!(null)).await.unwrap();
    assert_eq!(pending, vec![json!({ "id": first, "body": "first" })]);
    let _: Value = socket
        .call("demo.done", json!({ "job": first }))
        .await
        .unwrap();

    // Not connected: the socket closed, the server saw it, and a round marked its row closing.
    socket.close().await;
    until_connections(&app, 0).await;
    app.streams().sweep().await;
    let response = app
        .post(&jobs)
        .form(&[("body", "second")])
        .await
        .assert_redirect("/demo/devices");
    let flash = response.carried().and_then(|carried| carried.flash.clone());
    assert!(
        flash
            .as_ref()
            .and_then(|flash| flash.info.as_deref())
            .is_some_and(|text| text.contains("not connected")),
        "{flash:?}"
    );

    // It reconnects and asks: the job it missed is there. `demo.done` is idempotent.
    let mut socket = open(&app, &token).await;
    let pending: Vec<Value> = socket.call("demo.pending", json!(null)).await.unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0]["body"], "second");
    let second = pending[0]["id"].as_i64().unwrap();
    for _ in 0..2 {
        let reply: Value = socket
            .call("demo.done", json!({ "job": second }))
            .await
            .unwrap();
        assert_eq!(reply, Value::Null);
    }
    let pending: Vec<Value> = socket.call("demo.pending", json!(null)).await.unwrap();
    assert!(pending.is_empty(), "{pending:?}");

    // A job that does not exist, or that is another device's, is a 404.
    let error = socket
        .call::<Value>("demo.done", json!({ "job": 424242 }))
        .await
        .unwrap_err();
    assert_eq!(error.status, 404, "{error:?}");
    app.post(&format!("/demo/devices/{other_id}/jobs"))
        .form(&[("body", "not yours")])
        .await
        .assert_redirect("/demo/devices");
    let theirs = sql!("SELECT id FROM demo_device_jobs WHERE device_id = {other_id}")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "id")
        .unwrap();
    let error = socket
        .call::<Value>("demo.done", json!({ "job": theirs }))
        .await
        .unwrap_err();
    assert_eq!(error.status, 404, "{error:?}");
}

#[rwfw_macros::test]
async fn the_socket_on_one_instance_and_the_job_on_another(app: TestApp) {
    // On SQLite each instance has a bus of memory of its own, so a message does not cross.
    if !postgres(&app) {
        return;
    }
    let other = app.another_instance(rwfw_app::build_router).await;
    let (id, token) = create_device(&app, "lab").await;
    let key = format!("device:{id}");
    let mut socket = open(&app, &token).await;
    app.streams().sweep().await;

    let response = other
        .post(&format!("/demo/devices/{id}/jobs"))
        .form(&[("body", "from the other")])
        .await
        .assert_redirect("/demo/devices");
    let flash = response.carried().and_then(|carried| carried.flash.clone());
    assert!(
        flash
            .as_ref()
            .and_then(|flash| flash.success.as_deref())
            .is_some_and(|text| text.contains("is connected")),
        "{flash:?}"
    );
    socket.assert_message(&format!("demo.devices.{id}")).await;
    // The presence is the database's: the other instance reads it.
    other.streams().assert_connected(&key).await;

    socket.close().await;
    until_connections(&app, 0).await;
    app.streams().sweep().await;
    app.travel(chrono::Duration::seconds(16));
    other.streams().sweep().await;
    other.streams().assert_offline(&key).await;
}

/// The route of the test's own module: a socket authenticated by the session's cookie.
async fn session_socket(user: CurrentUser, socket: Socket) -> Result<Response, AppError> {
    Ok(socket
        .key(format!("user:{}", user.id))
        .user(user.id)
        .on("sesstest.me", |call: Call<()>, _: ()| async move {
            Ok::<_, AppError>(call.user())
        })
        .no_recheck()
        .response())
}

/// A device with a credential of the app's own, which knows its person and nothing of a block: no
/// cookie, and no check.
async fn device_socket(
    axum::extract::Path(user): axum::extract::Path<uuid::Uuid>,
    socket: Socket,
) -> Response {
    socket
        .key("device:1")
        .user(user)
        .on("sesstest.me", |call: Call<()>, _: ()| async move {
            Ok::<_, AppError>(call.user())
        })
        .no_recheck()
        .response()
}

/// The same, on a data stream.
async fn device_events(
    axum::extract::Path(user): axum::extract::Path<uuid::Uuid>,
    data: rwfw_core::streams::Data,
) -> Result<Response, AppError> {
    let name = rwfw_core::channel!("demo.devices")?;
    Ok(data
        .channels([name])
        .key("device:1")
        .user(user)
        .no_recheck()
        .response())
}

struct SessTest;

#[async_trait::async_trait]
impl Module for SessTest {
    fn name(&self) -> &str {
        "sesstest"
    }

    fn routes(&self) -> axum::Router<rwfw_core::app::AppState> {
        use axum::routing::get;
        axum::Router::new()
            .route(declare("/socket"), get(session_socket))
            .route(declare("/device/{user}/socket"), get(device_socket))
            .route(declare("/device/{user}/events"), get(device_events))
    }
}

inventory::submit! {
    ModuleRegistration::new("sesstest", || Box::new(SessTest))
}

#[rwfw_macros::test]
async fn a_socket_with_the_session_cookie_stops_at_the_sign_out(app: TestApp) {
    let user = app.sign_in_admin().await;
    let mut socket = app.socket("/sesstest/socket").session().open().await;
    socket.assert_open().await;
    let me: Option<uuid::Uuid> = socket.call("sesstest.me", json!(null)).await.unwrap();
    assert_eq!(me, Some(user));
    // The task that hears the notices subscribes a moment after the first stream of an instance
    // opens: a sign-out published before it would be lost.
    tokio::time::sleep(Duration::from_millis(500)).await;
    app.sign_out().await;
    socket.assert_stop("signed_out").await;
    socket.assert_closed(4001).await;
}

/// R40: a device's own credential says nothing of the block of its person, so the framework looks.
#[rwfw_macros::test]
async fn a_block_stops_the_devices_of_the_person(app: TestApp) {
    use mod_auth::accounts;
    let ana = UserFactory::new().create(&app).await;
    let bia = UserFactory::new().create(&app).await;
    let socket_of = |user: uuid::Uuid| format!("/sesstest/device/{user}/socket");
    let events_of = |user: uuid::Uuid| format!("/sesstest/device/{user}/events");
    let mut socket = app.socket(&socket_of(ana.id)).open().await;
    socket.assert_open().await;
    let mut events = app.data_stream(&events_of(ana.id)).open().await;
    events.wait_for("rwfw-open").await;
    let mut other = app.socket(&socket_of(bia.id)).open().await;
    other.assert_open().await;
    // The task that hears the notices, as above.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let block = accounts::Block::by("bruno", "a disputed charge");
    accounts::block(app.state(), app.db(), ana.id, block)
        .await
        .unwrap();
    socket.assert_stop("denied").await;
    socket.assert_closed(4003).await;
    events.assert_stopped("denied").await;
    // They come back with the same credential.
    let mut socket = app.socket(&socket_of(ana.id)).open().await;
    socket.assert_stop("denied").await;
    let mut events = app.data_stream(&events_of(ana.id)).open().await;
    events.assert_stopped("denied").await;
    // Nobody else's stops.
    let me: Option<uuid::Uuid> = other.call("sesstest.me", json!(null)).await.unwrap();
    assert_eq!(me, Some(bia.id));

    accounts::unblock(app.db(), ana.id, "bruno").await.unwrap();
    let mut socket = app.socket(&socket_of(ana.id)).open().await;
    socket.assert_open().await;
}

/// A role that asks for a second factor stops the sockets opened before it (`docs/SECOND_FACTOR.md`),
/// and no new one opens.
#[rwfw_macros::test]
async fn a_socket_stops_when_a_role_asks_for_a_second_factor() {
    let app = TestApp::builder()
        .config("auth.second_factor.enabled", true)
        .config("auth.second_factor.required_roles", vec!["admin"])
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await;
    let ana = UserFactory::new()
        .email("ana@example.com")
        .create(&app)
        .await;
    app.post("/auth/login")
        .form(&[("email", "ana@example.com"), ("password", "password")])
        .await
        .assert_redirect("/home");
    let mut socket = app.socket("/sesstest/socket").session().open().await;
    socket.assert_open().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    rwfw_core::auth::ensure_role(app.db(), "admin", "")
        .await
        .unwrap();
    rwfw_core::auth::assign_role(app.db(), ana.id, "admin")
        .await
        .unwrap();
    rwfw_core::streams::recheck_user(&app.state().bus, app.db(), ana.id)
        .await
        .unwrap();
    socket.assert_stop("denied").await;
    socket.assert_closed(4003).await;
    let refused = app.socket("/sesstest/socket").session().refused().await;
    assert_eq!(refused.status, 303, "sent to the setup, as a page is");
}
