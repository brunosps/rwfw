//! A fake device of `streams::Socket` (docs/SOCKETS.md), the dogfood of R25. The page
//! `/demo/devices` creates a device (its token is shown once), lists them with who is online,
//! sends a job and revokes. The device is `GET /api/demo/devices/socket` with its Bearer token:
//! `demo.hello` writes its machine, `demo.pending` lists its jobs and `demo.done` marks one.

use axum::extract::{FromRequestParts, Path, State};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::response::{Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use rwfw_core::app::AppState;
use rwfw_core::bus::Message;
use rwfw_core::channel;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::scope::ScopedDb;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::streams::{Call, Socket, recheck_key};
use rwfw_core::view::{RedirectExt, View};
use rwfw_macros::route;
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};

/// The device behind a Bearer token: its row, not revoked.
#[derive(Debug, Clone)]
pub struct DemoDevice {
    pub id: i64,
    pub name: String,
}

impl FromRequestParts<AppState> for DemoDevice {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let unauthorized = || AppError::Unauthorized("a valid device token is required".into());
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(unauthorized)?;
        let (scheme, token) = header.split_once(' ').ok_or_else(unauthorized)?;
        if !scheme.eq_ignore_ascii_case("bearer") || token.trim().is_empty() {
            return Err(unauthorized());
        }
        // Only the hash is stored: the lookup is by hash, not by the secret.
        let hash = rwfw_core::auth::token_hash(token.trim());
        let row = sql!(
            "SELECT id, name FROM demo_devices WHERE token_hash = {hash} AND revoked_at IS NULL"
        )
        .optional(&state.db)
        .await?
        .ok_or_else(unauthorized)?;
        Ok(DemoDevice {
            id: row.try_get("", "id")?,
            name: row.try_get("", "name")?,
        })
    }
}

/// `GET /api/demo/devices/socket`: the device's socket.
pub async fn socket(device: DemoDevice, socket: Socket) -> Result<Response, AppError> {
    let id = device.id;
    Ok(socket
        // What the server sends to this device: only its socket may subscribe.
        .channels([channel!("demo.devices.{id}", id)?])
        .key(format!("device:{id}"))
        // The presence tells the page's channel when the device comes and goes.
        .presence([channel!("demo.devices")?])
        .with(device)
        .on("demo.hello", hello)
        .on("demo.pending", pending)
        .on("demo.done", done)
        // A revoked device is closed with `denied`; the revoke route asks for it with
        // `recheck_key`.
        .recheck(move |state| async move {
            let row = sql!("SELECT id FROM demo_devices WHERE id = {id} AND revoked_at IS NULL")
                .optional(&state.db)
                .await?;
            Ok(row.is_some())
        })
        .response())
}

/// The device's routes, mounted at `/api/demo`.
pub fn api_routes() -> Router<AppState> {
    Router::new().route(rwfw_core::routes::declare("/devices/socket"), get(socket))
}

#[derive(Deserialize)]
struct Hello {
    machine: String,
}

#[derive(Serialize)]
struct HelloReply {
    device: i64,
}

/// `demo.hello`: the device says which machine it is; the page shows it.
async fn hello(call: Call<DemoDevice>, hello: Hello) -> Result<HelloReply, AppError> {
    let id = call.who().id;
    let machine = hello.machine;
    sql!("UPDATE demo_devices SET machine = {machine} WHERE id = {id}")
        .execute(call.db())
        .await?;
    // In the call's transaction: the page refreshes only if the write commits.
    call.state()
        .bus
        .publish_in(call.db(), Message::new(channel!("demo.devices")?, id))
        .await?;
    Ok(HelloReply { device: id })
}

#[derive(Serialize)]
struct PendingJob {
    id: i64,
    body: String,
}

/// `demo.pending`: the jobs not done yet, oldest first. A device asks at each reconnection, so a
/// job sent while it was away is not lost.
async fn pending(call: Call<DemoDevice>, _: ()) -> Result<Vec<PendingJob>, AppError> {
    let id = call.who().id;
    let rows = sql!(
        "SELECT id, body FROM demo_device_jobs \
         WHERE device_id = {id} AND done_at IS NULL ORDER BY id"
    )
    .all(call.db())
    .await?;
    rows.iter()
        .map(|row| {
            Ok(PendingJob {
                id: row.try_get("", "id")?,
                body: row.try_get("", "body")?,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct Done {
    job: i64,
}

/// `demo.done`: mark a job of this device as done. Idempotent: a second `done` answers the same.
async fn done(call: Call<DemoDevice>, done: Done) -> Result<(), AppError> {
    let id = call.who().id;
    let job = done.job;
    let now = Sql::now();
    // Only the device's own job, and only the first time.
    sql!(
        "UPDATE demo_device_jobs SET done_at = {now} \
         WHERE id = {job} AND device_id = {id} AND done_at IS NULL"
    )
    .execute(call.db())
    .await?;
    let exists = sql!("SELECT id FROM demo_device_jobs WHERE id = {job} AND device_id = {id}")
        .optional(call.db())
        .await?;
    if exists.is_none() {
        return Err(AppError::NotFound(format!("job {job}")));
    }
    Ok(())
}

/// The page's routes, under `/demo`.
pub fn page_routes() -> Router<AppState> {
    use rwfw_core::routes::declare;
    Router::new()
        .route(declare("/devices"), get(index).post(create))
        .route(declare("/devices/{id}/revoke"), post(revoke))
        .route(declare("/devices/{id}/jobs"), post(send_job))
}

/// The devices with who is online: one query for the presence of all of them. `db` is the
/// request's `ScopedDb`: on SQLite the pool has one connection, which the transaction holds.
async fn listing<C: ConnectionTrait>(
    state: &AppState,
    db: &C,
) -> Result<Vec<serde_json::Value>, AppError> {
    let rows = sql!(
        "SELECT id, name, machine, CASE WHEN revoked_at IS NULL THEN 0 ELSE 1 END AS revoked \
         FROM demo_devices ORDER BY id"
    )
    .all(db)
    .await?;
    let mut devices = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: i64 = row.try_get("", "id")?;
        let name: String = row.try_get("", "name")?;
        let machine: Option<String> = row.try_get("", "machine")?;
        let revoked: i64 = row
            .try_get::<i64>("", "revoked")
            .or_else(|_| row.try_get::<i32>("", "revoked").map(i64::from))?;
        devices.push((id, name, machine, revoked != 0));
    }
    // `online` is not an ack: a connection the sign of life has not caught yet still counts.
    let online = state
        .streams
        .online_keys(db, devices.iter().map(|d| format!("device:{}", d.0)))
        .await?;
    Ok(devices
        .into_iter()
        .map(|(id, name, machine, revoked)| {
            serde_json::json!({
                "id": id,
                "name": name,
                "machine": machine,
                "revoked": revoked,
                "online": online.contains(&format!("device:{id}")),
            })
        })
        .collect())
}

/// `GET /demo/devices`: the devices, live on `demo.devices`.
async fn index(State(state): State<AppState>, v: View, db: ScopedDb) -> Result<Response, AppError> {
    let devices = listing(&state, &db).await?;
    Ok(v.render(
        "demo/devices/index",
        serde_json::json!({ "devices": devices, "new_token": null }),
    ))
}

#[derive(Deserialize)]
struct NewDevice {
    name: String,
}

/// `POST /demo/devices`: create a device with a random token and keep only its hash. The answer
/// is the page itself, not a redirect: the token exists in the clear only in this response, and a
/// redirect would have to park it in a flash row or a cookie first.
async fn create(
    State(state): State<AppState>,
    v: View,
    db: ScopedDb,
    Form(form): Form<NewDevice>,
) -> Result<Response, AppError> {
    let name = form.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::BadRequest("the device needs a name".into()));
    }
    let token = format!("demo_{}", rwfw_core::auth::random_token());
    let hash = rwfw_core::auth::token_hash(&token);
    let now = Sql::now();
    sql!("INSERT INTO demo_devices (name, token_hash, created_at) VALUES ({name}, {hash}, {now})")
        .execute(&db)
        .await?;
    state
        .bus
        .publish_in(&db, Message::new(channel!("demo.devices")?, "created"))
        .await?;
    let devices = listing(&state, &db).await?;
    Ok(v.render(
        "demo/devices/index",
        serde_json::json!({
            "devices": devices,
            "new_token": { "name": name, "value": token },
        }),
    ))
}

/// `POST /demo/devices/{id}/revoke`: the device can no longer open a socket, and the one it has
/// open is closed with `denied` (`recheck_key` reaches every instance).
async fn revoke(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<Redirect, AppError> {
    let now = Sql::now();
    sql!("UPDATE demo_devices SET revoked_at = {now} WHERE id = {id} AND revoked_at IS NULL")
        .execute(&db)
        .await?;
    // Both in the transaction: the notices leave at the commit, after the write is visible.
    recheck_key(&state.bus, &db, &format!("device:{id}")).await?;
    state
        .bus
        .publish_in(&db, Message::new(channel!("demo.devices")?, "revoked"))
        .await?;
    Ok(Redirect::to(&route!("/demo/devices")))
}

#[derive(Deserialize)]
struct NewJob {
    body: String,
}

/// `POST /demo/devices/{id}/jobs`: write the job and publish its id on the device's channel, in
/// the request's transaction. Then say whether the device was connected. That is not an ack: the
/// device that was not gets the job from its next `demo.pending`, and the one that was may still
/// drop it before it reads.
async fn send_job(
    State(state): State<AppState>,
    locale: Locale,
    db: ScopedDb,
    Path(id): Path<i64>,
    Form(form): Form<NewJob>,
) -> Result<Response, AppError> {
    let exists = sql!("SELECT id FROM demo_devices WHERE id = {id}")
        .optional(&db)
        .await?;
    if exists.is_none() {
        return Err(AppError::NotFound(format!("device {id}")));
    }
    let body = form.body;
    let now = Sql::now();
    let job: i64 = sql!(
        "INSERT INTO demo_device_jobs (device_id, body, created_at) \
         VALUES ({id}, {body}, {now}) RETURNING id"
    )
    .one(&db)
    .await?
    .try_get("", "id")?;
    state
        .bus
        .publish_in(&db, Message::new(channel!("demo.devices.{id}", id)?, job))
        .await?;
    let connected = state
        .streams
        .connected(&db, &format!("device:{id}"))
        .await?;
    let back = Redirect::to(&route!("/demo/devices"));
    Ok(if connected {
        back.with_success(locale.t_with(i18n::key!("demo.devices.job_sent"), &[("job", &job)]))
    } else {
        back.with_info(locale.t_with(i18n::key!("demo.devices.job_waiting"), &[("job", &job)]))
    })
}
