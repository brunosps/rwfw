//! `streams::Socket` (R25): a WebSocket for a client outside the browser (a desktop, an
//! agent), behind the route's own authentication. Through it go the messages of its channels,
//! the calls the route registers, and the key's presence (`docs/SOCKETS.md`).
//!
//! ```ignore
//! pub async fn get(device: DeviceAuth, socket: streams::Socket) -> Result<Response, AppError> {
//!     let id = device.id;
//!     Ok(socket
//!         .channels([channel!("wired.device.{id}", id = id)?])
//!         .key(format!("device:{id}"))
//!         .user(device.user_id)
//!         .with(device)
//!         .on("wired.pending", pending)
//!         .recheck(move |state| async move {
//!             DeviceRepository::new(state.db.clone()).is_active(id).await
//!         })
//!         .response())
//! }
//!
//! async fn pending(call: Call<DeviceAuth>, _: ()) -> Result<Vec<Task>, AppError> {
//!     TaskRepository::new(call.db()).pending(call.who().id).await
//! }
//! ```
//!
//! The check is not optional, as in `streams::Data`, and `.with` comes before the first `.on`:
//!
//! ```compile_fail
//! fn no_check(socket: rwfw_core::streams::Socket, name: rwfw_core::streams::ChannelName) {
//!     let _ = socket.channels([name]).key("device:7").response();
//! }
//! ```
//!
//! ```compile_fail
//! use rwfw_core::error::AppError;
//! use rwfw_core::streams::{Call, Socket};
//! async fn hello(_: Call<()>, _: ()) -> Result<(), AppError> { Ok(()) }
//! fn late_with(socket: Socket) {
//!     let _ = socket.key("device:7").on("demo.hello", hello).with(7u32);
//! }
//! ```

use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::FromRequestParts;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message as WsMessage, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::http::header::{COOKIE, ORIGIN};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, OwnedSemaphorePermit, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use uuid::Uuid;

use super::ChannelName;
use super::data::{RecheckMissing, RecheckSet, read_since};
use super::endpoint::check_origin;
use super::machine::{self, Check, Checked, End, Live, Out, PROTOCOL, RecheckFn, Stop, Transport};
use super::registry::{Bucket, SocketGuard};
use super::{now_ms, random_ms};
use crate::app::AppState;
use crate::bus::Freshness;
use crate::client_ip::ClientIp;
use crate::error::AppError;
use crate::scope::{Scope, ScopedDb};

/// A socket's calls may wait, together, up to this many bytes.
const QUEUE_BYTES: usize = 128 * 1024;
/// The longest key.
const MAX_KEY: usize = 190;
/// The largest `ref`: an integer every client's JSON keeps.
const MAX_REF: u64 = (1 << 53) - 1;
/// After its Close, the server waits this long for the client's.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// The frames that may wait for the writer, as the SSE's events do.
const FRAMES: usize = 16;
/// A call's check has this long.
const CHECK_DEADLINE: Duration = Duration::from_secs(5);
/// The panics of a call are logged once a minute, by name.
const PANIC_EVERY: Duration = Duration::from_secs(60);

/// The extractor of a socket: the upgrade, the `?since=` (or `Last-Event-ID`), the address,
/// the session's cookie and the origin check. Then the builder: [`channels`](SocketStream::channels),
/// [`key`](SocketStream::key), [`on`](SocketStream::on), [`recheck`](SocketStream::recheck),
/// [`response`](SocketStream::response). A request that is not an upgrade gets the
/// `WebSocketUpgrade` rejection (400 or 426).
pub type Socket = SocketStream<(), Fresh, RecheckMissing>;

/// Before the first [`on`](SocketStream::on): [`with`](SocketStream::with) may still set the
/// identity the calls get.
pub struct Fresh;

/// After the first [`on`](SocketStream::on).
pub struct Taken;

/// The calls' JSON could not become the handler's type: where, and what kind of problem.
#[derive(Debug, Clone)]
struct DataError {
    field: Option<String>,
    kind: &'static str,
}

impl DataError {
    fn of(error: &serde_path_to_error::Error<serde_json::Error>) -> Self {
        let path = error.path().to_string();
        let message = error.inner().to_string();
        let kind = if message.starts_with("missing field") {
            "missing"
        } else if message.starts_with("unknown field") || message.starts_with("unknown variant") {
            "unknown"
        } else if error.inner().is_syntax() || error.inner().is_eof() {
            "syntax"
        } else {
            "type"
        };
        Self {
            field: (path != ".").then_some(path),
            kind,
        }
    }
}

type CallFuture = Pin<Box<dyn Future<Output = Result<serde_json::Value, AppError>> + Send>>;
/// A call whose data was read: it runs with its `Call`.
type Prepared<I> = Box<dyn FnOnce(Call<I>) -> CallFuture + Send>;
/// A registered call: it reads the data, then runs.
type Handler<I> = Arc<dyn Fn(serde_json::Value) -> Result<Prepared<I>, DataError> + Send + Sync>;

/// What the extractor read, and what the builder set that does not change its type.
struct Setup {
    state: AppState,
    upgrade: WebSocketUpgrade,
    origin: Result<(), String>,
    /// It came with an API token, which opens no socket.
    token: bool,
    since: Option<u64>,
    session: Option<String>,
    address: Option<String>,
    channels: Vec<String>,
    key: Option<String>,
    user: Option<Uuid>,
    scope: Option<Scope>,
    presence: Option<Vec<String>>,
    problems: Vec<String>,
}

/// A socket about to open: [`Socket`].
#[must_use = "a socket does nothing until .response()"]
pub struct SocketStream<I, C, R> {
    setup: Setup,
    who: Arc<I>,
    calls: Vec<(String, Handler<I>)>,
    recheck: R,
    stage: PhantomData<fn() -> C>,
}

impl FromRequestParts<AppState> for Socket {
    type Rejection = WebSocketUpgradeRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let upgrade = WebSocketUpgrade::from_request_parts(parts, state).await?;
        let mut origin = check_origin(state, parts);
        let headers = &parts.headers;
        if origin.is_ok()
            && !headers.contains_key(ORIGIN)
            && !headers.contains_key("sec-fetch-site")
            && headers.contains_key(COOKIE)
        {
            // A browser always sends Origin on a handshake; a native client with a Bearer sends
            // no cookie. A proxy that drops Origin does not open a cross-site socket.
            origin = Err("a cookie without Origin".to_string());
        }
        let session = crate::auth::extract_session_token(headers)
            .map(|token| crate::auth::session_token_hash(&token));
        let address = parts
            .extensions
            .get::<ClientIp>()
            .and_then(ClientIp::key)
            .map(str::to_string);
        Ok(SocketStream {
            setup: Setup {
                state: state.clone(),
                upgrade,
                origin,
                token: crate::api_tokens::door::has_token(&parts.extensions),
                since: read_since(parts),
                session,
                address,
                channels: Vec::new(),
                key: None,
                user: None,
                scope: None,
                presence: None,
                problems: Vec::new(),
            },
            who: Arc::new(()),
            calls: Vec::new(),
            recheck: RecheckMissing,
            stage: PhantomData,
        })
    }
}

impl<I, C, R> SocketStream<I, C, R> {
    /// What the client says it knows up to (`?since=` or `Last-Event-ID`, the later one), in
    /// ms of the system clock: the socket sends a `resync` after its `open` when something
    /// changed after it, or when the instance cannot tell.
    pub fn since(&self) -> Option<u64> {
        self.setup.since
    }

    /// The channels whose messages the socket sends: names from [`channel!`](crate::channel),
    /// whose patterns are declared (`rules::nobody` will do: the route decides).
    pub fn channels<N>(mut self, names: N) -> Self
    where
        N: IntoIterator<Item = ChannelName>,
    {
        for name in names {
            let name = String::from(name);
            if !self.setup.channels.contains(&name) {
                self.setup.channels.push(name);
            }
        }
        self
    }

    /// The key of the client, such as `device:7`: required. Its sockets have their slots
    /// (`streams.socket_max_per_key`), their rate of opens and of calls, their presence, and
    /// [`recheck_key`](super::recheck_key) with it runs the check. Up to 190 bytes, without
    /// control characters.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.setup.key = Some(key.into());
        self
    }

    /// The user of the socket: the notices of the user ([`recheck_user`](super::recheck_user),
    /// sign-out) run its check, and the calls' scope is the user's unless
    /// [`scope`](Self::scope) gives another. The socket of a blocked account does not open, and an
    /// open one stops with `denied`.
    pub fn user(mut self, user: Uuid) -> Self {
        self.setup.user = Some(user);
        self
    }

    /// The scope of the calls' [`db`](Call::db).
    pub fn scope(mut self, scope: Scope) -> Self {
        self.setup.scope = Some(scope);
        self
    }

    /// Keep the key online in `rwfw_presence` while the socket lives, and tell `channels` when
    /// it comes and goes (`docs/SOCKETS.md`, "Presence").
    pub fn presence<N>(mut self, channels: N) -> Self
    where
        N: IntoIterator<Item = ChannelName>,
    {
        let mut names: Vec<String> = Vec::new();
        for name in channels {
            let name = String::from(name);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        self.setup.presence = Some(names);
        self
    }

    fn stage<C2, R2>(self, recheck: R2) -> SocketStream<I, C2, R2> {
        SocketStream {
            setup: self.setup,
            who: self.who,
            calls: self.calls,
            recheck,
            stage: PhantomData,
        }
    }
}

impl<I, R> SocketStream<I, Fresh, R> {
    /// The identity the calls get as [`call.who()`](Call::who): what the route authenticated.
    /// Before the first [`on`](SocketStream::on).
    pub fn with<J: Send + Sync + 'static>(self, who: J) -> SocketStream<J, Fresh, R> {
        SocketStream {
            setup: self.setup,
            who: Arc::new(who),
            calls: Vec::new(),
            recheck: self.recheck,
            stage: PhantomData,
        }
    }
}

impl<I: Send + Sync + 'static, C, R> SocketStream<I, C, R> {
    /// A call the client may make, by name (`[a-z0-9_.:-]`, up to 100, not `rwfw.`): an `async
    /// fn(Call<I>, T) -> Result<O, AppError>`. `T` comes from the call's `data` (`()` takes none),
    /// `O` is the reply's `data` (`()` answers `null`). It runs as a request does: with
    /// [`call.db()`](Call::db) in a transaction rwfw commits on `Ok`.
    pub fn on<T, O, F, Fut>(mut self, name: &str, handler: F) -> SocketStream<I, Taken, R>
    where
        T: DeserializeOwned + Send + 'static,
        O: Serialize + 'static,
        F: Fn(Call<I>, T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<O, AppError>> + Send + 'static,
    {
        if let Some(problem) = call_name_problem(name) {
            self.setup.problems.push(problem);
        } else if self.calls.iter().any(|(seen, _)| seen == name) {
            self.setup
                .problems
                .push(format!("registers the call {name:?} twice"));
        }
        let handler = Arc::new(handler);
        let erased: Handler<I> = Arc::new(move |data: serde_json::Value| {
            let value: T = serde_path_to_error::deserialize(data).map_err(|e| DataError::of(&e))?;
            let handler = handler.clone();
            let prepared: Prepared<I> = Box::new(move |call: Call<I>| {
                Box::pin(async move {
                    let out = handler(call, value).await?;
                    serde_json::to_value(out).map_err(|error| {
                        AppError::Internal(anyhow::anyhow!("the call's reply: {error}"))
                    })
                })
            });
            Ok(prepared)
        });
        self.calls.push((name.to_string(), erased));
        SocketStream {
            setup: self.setup,
            who: self.who,
            calls: self.calls,
            recheck: self.recheck,
            stage: PhantomData,
        }
    }
}

impl<I, C> SocketStream<I, C, RecheckMissing> {
    /// The check of the socket, every `streams.recheck_secs`, on the notices of its user and
    /// key, and before a call when the last one is older than `streams.socket_call_recheck_secs`:
    /// `Ok(true)` keeps it, `Ok(false)` or a 4xx error stops it with `denied`, another error keeps
    /// it and checks again in 30 s (a call gets a 503).
    pub fn recheck<F, Fut>(self, check: F) -> SocketStream<I, C, RecheckSet>
    where
        F: Fn(AppState) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<bool, AppError>> + Send + 'static,
    {
        let check: RecheckFn = Arc::new(move |state| Box::pin(check(state)));
        self.stage(RecheckSet(Some(check)))
    }

    /// No check: nothing the route authorized can change while the socket is open (it still
    /// ends at `streams.max_lifetime_secs`, and the client opens it again through the route).
    /// A socket opened with a session's cookie still stops with `signed_out` at the sign-out, and
    /// one with a [`user`](Self::user), with `denied` when the account is blocked.
    pub fn no_recheck(self) -> SocketStream<I, C, RecheckSet> {
        self.stage(RecheckSet(None))
    }
}

/// Why a call's name is refused, if it is.
fn call_name_problem(name: &str) -> Option<String> {
    let shaped = !name.is_empty()
        && name.len() <= 100
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.:-".contains(&byte)
        });
    if !shaped {
        return Some(format!(
            "call name {name:?} is not made of [a-z0-9_.:-], 1 to 100 of them"
        ));
    }
    if name.starts_with("rwfw.") {
        return Some(format!(
            "call name {name:?} starts with `rwfw.`, which rwfw keeps"
        ));
    }
    None
}

/// Why a key is refused, if it is.
fn key_problem(key: Option<&str>) -> Option<String> {
    match key {
        None => Some("without .key(..)".to_string()),
        Some(key) if key.is_empty() || key.len() > MAX_KEY || key.chars().any(char::is_control) => {
            Some(format!(
                "key is empty, over {MAX_KEY} bytes or has a control character"
            ))
        }
        Some(_) => None,
    }
}

impl<I: Send + Sync + 'static, C> SocketStream<I, C, RecheckSet> {
    /// The socket: a `101 Switching Protocols`, or a 403 for a refused origin, or a 500 for a
    /// programming error, whose reason goes to the log.
    pub fn response(self) -> Response {
        let SocketStream {
            setup,
            who,
            calls,
            recheck,
            ..
        } = self;
        if setup.token {
            return super::endpoint::refuse_token();
        }
        let state = setup.state.clone();
        let streams = &state.streams;
        let registry = streams.registry();
        if let Err(seen) = &setup.origin {
            tracing::debug!(
                target: "rwfw::streams",
                reason = "invalid", detail = %seen,
                "socket refused"
            );
            registry.refused(format!("invalid: socket origin: {seen}"));
            return (
                StatusCode::FORBIDDEN,
                "this socket's origin is not the app's",
            )
                .into_response();
        }

        let mut problems = setup.problems;
        if let Some(problem) = key_problem(setup.key.as_deref()) {
            problems.push(problem);
        }
        if setup.channels.is_empty() && calls.is_empty() {
            problems.push("with no channel and no call".to_string());
        }
        for channel in setup.channels.iter().chain(setup.presence.iter().flatten()) {
            if streams.table().find(channel).is_none() {
                problems.push(format!(
                    "channel {channel:?} that no declared pattern matches"
                ));
            }
        }
        if problems.is_empty()
            && setup.presence.is_some()
            && streams.presence().missing_now(&state.db)
        {
            return super::presence::refusal("a socket", super::presence::MISSING.to_string());
        }
        if !problems.is_empty() {
            for problem in &problems {
                tracing::error!(target: "rwfw::streams", "a socket {problem}");
            }
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({ "error": "Internal server error" })),
            )
                .into_response();
        }
        let key = setup.key.unwrap_or_default();

        let config = streams.config().clone();
        let max_channels = config.max_channels as usize;
        let mut channels = setup.channels;
        if channels.len() > max_channels {
            channels.truncate(max_channels);
            registry.refused(format!(
                "over streams.max_channels ({max_channels}): a socket's channels left out"
            ));
        }
        registry.hear_notices(&state.bus);

        let scope = setup.scope.unwrap_or_else(|| match setup.user {
            Some(user) => Scope::new().user(user),
            None => Scope::new(),
        });
        let opening = Opening {
            state: state.clone(),
            channels,
            key,
            user: setup.user,
            scope,
            session: setup.session,
            address: setup.address,
            since: setup.since,
            who,
            calls: Arc::new(calls.into_iter().collect()),
            recheck: recheck.0,
            presence: setup.presence,
        };
        let max_message = config.socket_max_message_bytes as usize;
        let clock = state.clock.clone();
        setup
            .upgrade
            .max_message_size(max_message)
            .max_frame_size(max_message)
            .read_buffer_size(4 * 1024)
            .write_buffer_size(0)
            .max_write_buffer_size(config.socket_max_reply_bytes as usize + 64 * 1024)
            .on_upgrade(move |socket| clock.scope(serve(socket, opening)))
    }
}

/// What a socket opens with, after the upgrade.
struct Opening<I> {
    state: AppState,
    channels: Vec<String>,
    key: String,
    user: Option<Uuid>,
    scope: Scope,
    session: Option<String>,
    address: Option<String>,
    since: Option<u64>,
    who: Arc<I>,
    calls: Arc<HashMap<String, Handler<I>>>,
    recheck: Option<RecheckFn>,
    presence: Option<Vec<String>>,
}

/// The code of a Close for `stop`.
fn close_code(stop: Stop) -> u16 {
    match stop {
        Stop::Invalid | Stop::Key => 4000,
        Stop::SignedOut => 4001,
        Stop::Denied => 4003,
        Stop::Full => 4029,
        Stop::Renew(_) => 4012,
    }
}

/// A frame of the server.
#[derive(Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum ServerFrame<'a> {
    Open {
        v: u32,
        at: Option<u64>,
    },
    Message {
        channel: &'a str,
        id: &'a str,
        at: Option<u64>,
    },
    Resync {
        at: Option<u64>,
    },
    Tick {
        at: Option<u64>,
    },
    Stop {
        reason: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        retry: Option<u64>,
    },
}

impl ServerFrame<'_> {
    fn text(&self) -> String {
        serde_json::to_string(self).expect("a frame is JSON")
    }
}

/// The success of a call.
#[derive(Serialize)]
struct Reply<'a> {
    t: &'static str,
    #[serde(rename = "ref")]
    reference: u64,
    data: &'a serde_json::Value,
}

/// The error of a call: its status, the body of the error, and the wait in ms.
#[derive(Serialize)]
struct ErrorReply {
    t: &'static str,
    #[serde(rename = "ref")]
    reference: u64,
    status: u16,
    #[serde(flatten)]
    body: serde_json::Map<String, serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry: Option<u64>,
}

/// The text of an error reply.
fn error_reply(
    reference: u64,
    status: StatusCode,
    body: serde_json::Value,
    retry: Option<Duration>,
) -> String {
    let body = match body {
        serde_json::Value::Object(map) => map,
        other => {
            let mut map = serde_json::Map::new();
            map.insert("error".into(), other);
            map
        }
    };
    serde_json::to_string(&ErrorReply {
        t: "reply",
        reference,
        status: status.as_u16(),
        body,
        retry: retry.map(|wait| wait.as_millis() as u64),
    })
    .expect("a reply is JSON")
}

/// The text of an error reply with only `error`.
fn simple_error(reference: u64, status: StatusCode, error: &str) -> String {
    error_reply(
        reference,
        status,
        serde_json::json!({ "error": error }),
        None,
    )
}

/// The stop frame and the Close of a socket refused after the upgrade, then the client's Close.
async fn refuse_open(mut socket: WebSocket, stop: Stop, retry: Option<u64>, write: Duration) {
    let frame = ServerFrame::Stop {
        reason: stop.reason(),
        retry,
    }
    .text();
    let _ = tokio::time::timeout(write, socket.send(WsMessage::Text(frame.into()))).await;
    let close = WsMessage::Close(Some(CloseFrame {
        code: close_code(stop),
        reason: Utf8Bytes::from_static(""),
    }));
    let _ = tokio::time::timeout(write, socket.send(close)).await;
    let _ = tokio::time::timeout(CLOSE_WAIT, async {
        while let Some(Ok(message)) = socket.recv().await {
            if matches!(message, WsMessage::Close(_)) {
                return;
            }
        }
    })
    .await;
}

/// What the tasks of a socket share.
pub(crate) struct Link {
    /// When the socket opened: the base of the times below, in ms.
    base: Instant,
    /// The client's last text frame.
    last_seen: AtomicU64,
    /// How long the client may say nothing.
    alive_for: Duration,
    /// The last check of the route's recheck.
    last_check: AtomicU64,
    end: Mutex<Option<End>>,
    ended: Notify,
    opened: AtomicBool,
    open_now: Notify,
    closing: AtomicBool,
    close_sent: AtomicBool,
    /// The calls queued or running that have no reply yet.
    pending: AtomicUsize,
    queued_bytes: AtomicUsize,
    idle: Notify,
    // The counts of the log.
    messages: AtomicU64,
    calls: AtomicU64,
    busy: AtomicU64,
    limited: AtomicU64,
}

impl Link {
    fn new(tick: Duration) -> Self {
        let alive_for = tick * 2 + tick.min(Duration::from_secs(5));
        Self {
            base: Instant::now(),
            last_seen: AtomicU64::new(0),
            alive_for,
            last_check: AtomicU64::new(0),
            end: Mutex::new(None),
            ended: Notify::new(),
            opened: AtomicBool::new(false),
            open_now: Notify::new(),
            closing: AtomicBool::new(false),
            close_sent: AtomicBool::new(false),
            pending: AtomicUsize::new(0),
            queued_bytes: AtomicUsize::new(0),
            idle: Notify::new(),
            messages: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            busy: AtomicU64::new(0),
            limited: AtomicU64::new(0),
        }
    }

    fn since_base(&self) -> u64 {
        self.base.elapsed().as_millis() as u64
    }

    /// A text frame of the client: a sign of life.
    fn seen(&self) {
        self.last_seen.store(self.since_base(), Ordering::Release);
    }

    fn alive_until(&self) -> Instant {
        self.base + Duration::from_millis(self.last_seen.load(Ordering::Acquire)) + self.alive_for
    }

    /// The check ran now.
    fn checked(&self) {
        self.last_check.store(self.since_base(), Ordering::Release);
    }

    /// Whether the last check is older than `age`.
    fn check_older_than(&self, age: Duration) -> bool {
        self.since_base()
            .saturating_sub(self.last_check.load(Ordering::Acquire))
            >= age.as_millis() as u64
    }

    /// The first end wins.
    fn finish(&self, end: End) {
        {
            let mut current = self.end.lock().unwrap_or_else(|e| e.into_inner());
            if current.is_none() {
                *current = Some(end);
            }
        }
        self.ended.notify_waiters();
    }

    async fn ended(&self) -> End {
        loop {
            let notified = self.ended.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(end) = *self.end.lock().unwrap_or_else(|e| e.into_inner()) {
                return end;
            }
            notified.await;
        }
    }

    fn open(&self) {
        self.opened.store(true, Ordering::Release);
        self.open_now.notify_waiters();
    }

    async fn wait_open(&self) {
        loop {
            let notified = self.open_now.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.opened.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    fn is_close_sent(&self) -> bool {
        self.close_sent.load(Ordering::Acquire)
    }

    /// A call was answered (or dropped).
    fn answered(&self) {
        if self.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.idle.notify_waiters();
        }
    }

    /// Until no call waits for its reply.
    async fn idle(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.pending.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// The frames the writer sends.
enum Frame {
    Text(String),
    Close(u16),
}

/// The socket's side of a stream: [`Transport::Socket`].
pub(crate) struct SocketOut {
    frames: mpsc::Sender<Frame>,
    link: Arc<Link>,
    drain: Duration,
}

impl SocketOut {
    async fn frame(&self, text: String) -> bool {
        self.frames.send(Frame::Text(text)).await.is_ok()
    }

    pub(crate) async fn send(&mut self, out: Out) -> bool {
        let text = match out {
            Out::Open { at, resync, .. } => {
                let open = ServerFrame::Open { v: PROTOCOL, at }.text();
                if !self.frame(open).await {
                    return false;
                }
                if let Some(at) = resync
                    && !self.frame(ServerFrame::Resync { at }.text()).await
                {
                    return false;
                }
                // The calls run from now on.
                self.link.open();
                return true;
            }
            Out::Message { channel, id, at } => {
                self.link.messages.fetch_add(1, Ordering::Relaxed);
                ServerFrame::Message {
                    channel: &channel,
                    id: &id,
                    at,
                }
                .text()
            }
            Out::Resync { at } => ServerFrame::Resync { at }.text(),
            // The socket's protocol has no page refresh.
            Out::Refresh(_) => return true,
            Out::Tick { at } => ServerFrame::Tick { at }.text(),
            Out::Stop(stop) => {
                let retry = match stop {
                    Stop::Full => Some(random_ms(60_000, 300_000)),
                    Stop::Renew(retry) => Some(retry),
                    _ => None,
                };
                let frame = ServerFrame::Stop {
                    reason: stop.reason(),
                    retry,
                }
                .text();
                if !self.frame(frame).await {
                    return false;
                }
                return self.close(close_code(stop)).await;
            }
        };
        self.frame(text).await
    }

    /// A Close with `code`; nothing goes after it.
    pub(crate) async fn close(&mut self, code: u16) -> bool {
        self.link.close_sent.store(true, Ordering::Release);
        self.frames.send(Frame::Close(code)).await.is_ok()
    }

    pub(crate) async fn ended(&self) -> End {
        self.link.ended().await
    }

    /// No new call; the queued ones get `closing`; the one in flight has
    /// `streams.socket_drain_secs` to answer.
    pub(crate) async fn quiesce(&mut self) {
        self.link.closing.store(true, Ordering::Release);
        let _ = tokio::time::timeout(self.drain, self.link.idle()).await;
    }

    pub(crate) fn alive_until(&self) -> Instant {
        self.link.alive_until()
    }
}

/// What the route's check and the session's need to check a socket again.
pub(crate) struct SocketCheck {
    recheck: Option<RecheckFn>,
    /// The hash of the session's cookie, and the user it had at the opening.
    session: Option<(String, Uuid)>,
    /// The user the route gave, who may have come without a session.
    user: Option<Uuid>,
    link: Arc<Link>,
}

impl SocketCheck {
    pub(crate) fn is_none(&self) -> bool {
        self.recheck.is_none() && self.session.is_none() && self.user.is_none()
    }

    /// The check ran now (the stream's own).
    pub(crate) fn checked(&self) {
        self.link.checked();
    }

    /// The session first (`signed_out`), then the block of the user and the route's check. The
    /// session is read again, not remembered: a command that blocks sends no notice.
    pub(crate) async fn run(&self, state: &AppState) -> Checked {
        if let Some((hash, user)) = &self.session {
            match machine::session_user(state, Some(hash), false).await {
                Err(error) => {
                    tracing::warn!(
                        target: "rwfw::streams",
                        error = %format!("{error:#}"),
                        "a socket could not load its session's user; it checks again in 30s"
                    );
                    return Checked::Retry;
                }
                Ok(found) if found.as_ref().map(|found| found.id) != Some(*user) => {
                    tracing::debug!(target: "rwfw::streams", reason = "signed_out", "socket stopped");
                    return Checked::Stop(Stop::SignedOut);
                }
                // A rule began to ask a second factor of the person, who has none.
                Ok(Some(found))
                    if crate::auth::admit(found.clone(), state)
                        .is_err_and(|pending| pending.owes_second_factor()) =>
                {
                    tracing::debug!(target: "rwfw::streams", reason = "denied", "socket stopped");
                    return Checked::Stop(Stop::Denied);
                }
                Ok(_) => {}
            }
        }
        // A session of a blocked account is nobody's: its person is checked already.
        let of_session = self.session.as_ref().map(|(_, user)| *user);
        let user = self.user.filter(|user| Some(*user) != of_session);
        machine::recheck_data(state, user, self.recheck.as_ref(), "socket").await
    }
}

/// The identity, database and scope of a call: what an `async fn(call: Call<I>, data: T)` gets.
pub struct Call<I> {
    inner: Arc<CallInner<I>>,
}

struct CallInner<I> {
    state: AppState,
    who: Arc<I>,
    user: Option<Uuid>,
    key: Arc<str>,
    db: ScopedDb,
    presence: Option<(super::presence::Presence, Uuid)>,
}

impl<I> Clone for Call<I> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<I> Call<I> {
    pub fn state(&self) -> &AppState {
        &self.inner.state
    }

    /// The identity the route gave with [`with`](SocketStream::with).
    pub fn who(&self) -> &I {
        &self.inner.who
    }

    /// The socket's [`user`](SocketStream::user).
    pub fn user(&self) -> Option<Uuid> {
        self.inner.user
    }

    /// The socket's [`key`](SocketStream::key).
    pub fn key(&self) -> &str {
        &self.inner.key
    }

    /// The call's database, as a request's: the transaction opens at the first statement, with
    /// the socket's scope, and rwfw commits it when the handler returns `Ok` and rolls it back
    /// on an error or a panic. `state.dispatch(call.db(), ..)` and `enqueue_in` work.
    pub fn db(&self) -> &ScopedDb {
        &self.inner.db
    }

    /// The checks by resource ([`Authz`](crate::authz::Authz)) of the socket's
    /// [`user`](SocketStream::user), as they are at this call: the user is read again, so the
    /// roles are those of now, and the tenant is the call's scope's. A socket without a user, or
    /// whose user is gone, is the anonymous; an `Err` is a read of the user that failed. Ask on every call that acts on a resource, and pass
    /// it `call.db()`.
    ///
    /// ```ignore
    /// let project = call.authz().await?.find::<Project>(call.db(), id, ProjectAction::Comment).await?;
    /// ```
    pub async fn authz(&self) -> Result<crate::authz::Authz, crate::error::AppError> {
        let tenant = self.scope().tenant_id();
        match self.inner.user {
            Some(user) => crate::authz::Authz::of_user_id(&self.inner.state, user, tenant).await,
            None => Ok(crate::authz::Authz::new(
                &self.inner.state,
                crate::authz::Principal::Anonymous,
                tenant.map(str::to_string),
            )),
        }
    }

    /// The call's scope. Another one: `call.scope().clone().tenant(..).begin(&state.db)`.
    pub fn scope(&self) -> &Scope {
        self.inner.db.scope()
    }

    /// The socket's presence: [`channels`](CallPresence::channels) changes the channels that
    /// hear the key come and go.
    pub fn presence(&self) -> CallPresence<'_> {
        CallPresence {
            state: &self.inner.state,
            presence: self.inner.presence.as_ref(),
        }
    }
}

/// The presence of a socket, from [`Call::presence`].
pub struct CallPresence<'a> {
    state: &'a AppState,
    presence: Option<&'a (super::presence::Presence, Uuid)>,
}

impl CallPresence<'_> {
    /// Tell `channels`, from now on, when the key comes and goes: the hello of a device that
    /// says which workspace it is in. The old channels and the new ones hear the change. The
    /// channel comes from the database, never from the call's `data`; rwfw checks only that a
    /// declared pattern matches it. A 500 when the socket has no `.presence`.
    pub async fn channels<N>(&self, channels: N) -> Result<(), AppError>
    where
        N: IntoIterator<Item = super::ChannelName>,
    {
        let Some((presence, id)) = self.presence else {
            return Err(AppError::Internal(anyhow::anyhow!(
                "call.presence().channels() on a socket without .presence"
            )));
        };
        let mut names: Vec<String> = Vec::new();
        for name in channels {
            let name = String::from(name);
            if self.state.streams.table().find(&name).is_none() {
                return Err(AppError::Internal(anyhow::anyhow!(
                    "presence channel {name:?} that no declared pattern matches"
                )));
            }
            if !names.contains(&name) {
                names.push(name);
            }
        }
        presence.set_channels(*id, names);
        Ok(())
    }
}

/// A call the reader queued.
struct Pending {
    name: String,
    reference: u64,
    data: serde_json::Value,
    bytes: usize,
}

/// What the client sends.
#[derive(Deserialize)]
struct Incoming {
    #[serde(default)]
    t: Option<String>,
    #[serde(default)]
    call: Option<String>,
    #[serde(rename = "ref", default)]
    reference: Option<u64>,
    #[serde(default)]
    data: serde_json::Value,
}

/// A text frame of the client: a ping, or a call with its `ref`.
enum Read {
    Ping,
    Call {
        name: String,
        reference: u64,
        data: serde_json::Value,
    },
}

fn read_frame(text: &str) -> Option<Read> {
    let incoming: Incoming = serde_json::from_str(text).ok()?;
    match (incoming.t.as_deref(), incoming.call) {
        (Some("ping"), None) => Some(Read::Ping),
        (None, Some(name)) => {
            let reference = incoming
                .reference
                .filter(|reference| (1..=MAX_REF).contains(reference))?;
            Some(Read::Call {
                name,
                reference,
                data: incoming.data,
            })
        }
        _ => None,
    }
}

/// The end a read error means: a message over the limit or bad UTF-8 have their Close code.
fn read_error(error: axum::Error) -> End {
    let inner = error.into_inner();
    match inner.downcast_ref::<tungstenite::Error>() {
        Some(tungstenite::Error::Capacity(_)) => End::Protocol(1009),
        Some(tungstenite::Error::Utf8(_)) => End::Protocol(1007),
        _ => End::ClientLeft,
    }
}

/// What the reader needs.
struct ReaderCtx {
    link: Arc<Link>,
    frames: mpsc::Sender<Frame>,
    queue: mpsc::Sender<Pending>,
    state: AppState,
    key: Arc<str>,
}

impl ReaderCtx {
    /// An answer of the reader itself, unless the Close went.
    async fn answer(&self, text: String) {
        if !self.link.is_close_sent() {
            let _ = self.frames.send(Frame::Text(text)).await;
        }
    }

    /// Queue a call, or answer why not.
    async fn admit(&self, name: String, reference: u64, data: serde_json::Value, bytes: usize) {
        let link = &self.link;
        link.calls.fetch_add(1, Ordering::Relaxed);
        if link.is_closing() {
            return self
                .answer(simple_error(
                    reference,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "closing",
                ))
                .await;
        }
        let config = self.state.streams.config();
        if let Err(wait) = self
            .state
            .streams
            .registry()
            .allow_call(&self.key, config.socket_calls_per_minute)
        {
            link.limited.fetch_add(1, Ordering::Relaxed);
            let wait = wait.max(Duration::from_millis(1));
            let text = error_reply(
                reference,
                StatusCode::TOO_MANY_REQUESTS,
                serde_json::json!({ "error": "too many calls" }),
                Some(wait),
            );
            return self.answer(text).await;
        }
        let queued = link.queued_bytes.fetch_add(bytes, Ordering::AcqRel);
        link.pending.fetch_add(1, Ordering::AcqRel);
        let pending = Pending {
            name,
            reference,
            data,
            bytes,
        };
        let refused = queued + bytes > QUEUE_BYTES || self.queue.try_send(pending).is_err();
        if refused {
            link.queued_bytes.fetch_sub(bytes, Ordering::AcqRel);
            link.answered();
            link.busy.fetch_add(1, Ordering::Relaxed);
            self.answer(simple_error(
                reference,
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
            ))
            .await;
        }
    }
}

/// Read the client's frames until it goes, or until a frame the protocol does not have. After
/// the end it goes on reading, without answering, until the client's Close.
async fn reader(mut stream: SplitStream<WebSocket>, ctx: ReaderCtx) {
    let mut over = false;
    while let Some(next) = stream.next().await {
        let message = match next {
            Ok(message) => message,
            Err(error) => {
                ctx.link.finish(read_error(error));
                return;
            }
        };
        match message {
            WsMessage::Close(_) => {
                ctx.link.finish(End::ClientLeft);
                return;
            }
            _ if over => {}
            WsMessage::Text(text) => {
                ctx.link.seen();
                match read_frame(text.as_str()) {
                    Some(Read::Ping) => {}
                    Some(Read::Call {
                        name,
                        reference,
                        data,
                    }) => ctx.admit(name, reference, data, text.len()).await,
                    None => {
                        ctx.link.finish(End::Invalid);
                        over = true;
                    }
                }
            }
            WsMessage::Binary(_) => {
                ctx.link.finish(End::Invalid);
                over = true;
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) => {}
        }
    }
    ctx.link.finish(End::ClientLeft);
}

/// Send the frames, and a Ping every tick, each within `deadline`; a Close ends it.
async fn writer(
    mut sink: SplitSink<WebSocket, WsMessage>,
    mut frames: mpsc::Receiver<Frame>,
    link: Arc<Link>,
    tick: Duration,
    deadline: Duration,
) {
    let mut ping = tokio::time::interval_at(Instant::now() + tick, tick);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let message = tokio::select! {
            frame = frames.recv() => match frame {
                None => return,
                Some(Frame::Text(text)) => WsMessage::Text(text.into()),
                Some(Frame::Close(code)) => {
                    let close = WsMessage::Close(Some(CloseFrame {
                        code,
                        reason: Utf8Bytes::from_static(""),
                    }));
                    let _ = tokio::time::timeout(deadline, sink.send(close)).await;
                    return;
                }
            },
            _ = ping.tick() => WsMessage::Ping(Bytes::new()),
        };
        match tokio::time::timeout(deadline, sink.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                link.finish(End::ClientLeft);
                return;
            }
            Err(_) => {
                // The client does not read. What may still go, within a second.
                link.finish(End::Slow);
                let stop = ServerFrame::Stop {
                    reason: "slow",
                    retry: None,
                }
                .text();
                let second = Duration::from_secs(1);
                let _ = tokio::time::timeout(second, sink.send(WsMessage::Text(stop.into()))).await;
                let close = WsMessage::Close(Some(CloseFrame {
                    code: 4008,
                    reason: Utf8Bytes::from_static(""),
                }));
                let _ = tokio::time::timeout(second, sink.send(close)).await;
                return;
            }
        }
    }
}

/// What the task of the calls needs.
struct Calls<I> {
    state: AppState,
    link: Arc<Link>,
    frames: mpsc::Sender<Frame>,
    handlers: Arc<HashMap<String, Handler<I>>>,
    check: Arc<SocketCheck>,
    who: Arc<I>,
    user: Option<Uuid>,
    key: Arc<str>,
    scope: Scope,
    presence: Option<(super::presence::Presence, Uuid)>,
}

impl<I: Send + Sync + 'static> Calls<I> {
    /// The calls of the socket, one at a time, in their order, from its `open` on.
    async fn run(self, mut queue: mpsc::Receiver<Pending>) {
        self.link.wait_open().await;
        while let Some(pending) = queue.recv().await {
            self.link
                .queued_bytes
                .fetch_sub(pending.bytes, Ordering::AcqRel);
            if let Some(text) = self.answer(pending).await
                && !self.link.is_close_sent()
            {
                let _ = self.frames.send(Frame::Text(text)).await;
            }
            self.link.answered();
        }
    }

    /// The reply of a call, or `None` when it went already (a 504).
    async fn answer(&self, pending: Pending) -> Option<String> {
        let Pending {
            name,
            reference,
            data,
            ..
        } = pending;
        let started = Instant::now();
        let log = |status: u16| {
            tracing::debug!(
                target: "rwfw::sockets",
                call = %name, status, ms = started.elapsed().as_millis() as u64,
                "socket call"
            );
        };
        let config = self.state.streams.config();
        let Some(handler) = self.handlers.get(&name) else {
            log(404);
            return Some(simple_error(
                reference,
                StatusCode::NOT_FOUND,
                "unknown call",
            ));
        };
        if self.link.is_closing() {
            log(503);
            return Some(simple_error(
                reference,
                StatusCode::SERVICE_UNAVAILABLE,
                "closing",
            ));
        }
        let prepared = match handler(data) {
            Ok(prepared) => prepared,
            Err(problem) => {
                tracing::debug!(
                    target: "rwfw::sockets",
                    call = %name, field = problem.field.as_deref().unwrap_or("-"), kind = problem.kind,
                    "socket call with invalid data"
                );
                let mut body = serde_json::json!({ "error": "invalid data", "kind": problem.kind });
                if let Some(field) = problem.field {
                    body["field"] = serde_json::Value::String(field);
                }
                return Some(error_reply(
                    reference,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    body,
                    None,
                ));
            }
        };
        let registry = self.state.streams.registry();
        let Ok(permit) = registry.in_flight.clone().try_acquire_owned() else {
            self.link.busy.fetch_add(1, Ordering::Relaxed);
            log(503);
            return Some(simple_error(
                reference,
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
            ));
        };
        if !self.check.is_none()
            && self
                .link
                .check_older_than(Duration::from_secs(config.socket_call_recheck_secs))
        {
            let checked = tokio::time::timeout(CHECK_DEADLINE, self.check.run(&self.state))
                .await
                .unwrap_or(Checked::Retry);
            match checked {
                Checked::Fine => self.link.checked(),
                Checked::Retry => {
                    log(503);
                    return Some(simple_error(
                        reference,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "recheck failed",
                    ));
                }
                Checked::Stop(stop) => {
                    log(403);
                    self.link.finish(End::Stop(stop));
                    return Some(simple_error(reference, StatusCode::FORBIDDEN, "revoked"));
                }
            }
        }

        let call = Call {
            inner: Arc::new(CallInner {
                state: self.state.clone(),
                who: self.who.clone(),
                user: self.user,
                key: self.key.clone(),
                db: ScopedDb::for_call(self.scope.clone(), &self.state),
                presence: self.presence.clone(),
            }),
        };
        let clock = self.state.clock.clone();
        let supervised = supervise(
            prepared,
            call,
            permit,
            registry.socket(),
            name.clone(),
            reference,
            config.socket_max_reply_bytes as usize,
        );
        let mut supervisor: JoinHandle<(String, u16)> = tokio::spawn(clock.scope(supervised));
        let deadline = Duration::from_secs(config.socket_call_secs);
        match tokio::time::timeout(deadline, &mut supervisor).await {
            Ok(Ok((text, status))) => {
                log(status);
                Some(text)
            }
            Ok(Err(_)) => {
                log(500);
                Some(simple_error(
                    reference,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error",
                ))
            }
            Err(_) => {
                // The outcome is unknown: the handler goes on to its end, and the next call
                // waits for it, so the order holds.
                log(504);
                if !self.link.is_close_sent() {
                    let text = simple_error(reference, StatusCode::GATEWAY_TIMEOUT, "timeout");
                    let _ = self.frames.send(Frame::Text(text)).await;
                }
                let _ = supervisor.await;
                None
            }
        }
    }
}

/// Run a call in its own task, then commit or roll back its database, outside what a deadline
/// can drop: the reply and its status.
async fn supervise<I: Send + Sync + 'static>(
    prepared: Prepared<I>,
    call: Call<I>,
    permit: OwnedSemaphorePermit,
    guard: SocketGuard,
    name: String,
    reference: u64,
    max_reply: usize,
) -> (String, u16) {
    let _held = (permit, guard);
    let db = call.db().clone();
    let clock = call.state().clock.clone();
    let outcome = tokio::spawn(clock.scope(prepared(call))).await;
    let internal = || {
        simple_error(
            reference,
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error",
        )
    };
    let (reply, status, rollback) = match outcome {
        Ok(Ok(value)) => {
            let text = serde_json::to_string(&Reply {
                t: "reply",
                reference,
                data: &value,
            })
            .expect("a reply is JSON");
            if text.len() > max_reply {
                tracing::warn!(
                    target: "rwfw::sockets",
                    call = %name, bytes = text.len(),
                    "a socket call's reply is over streams.socket_max_reply_bytes"
                );
                let text = simple_error(
                    reference,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "reply too large",
                );
                (text, 500, true)
            } else {
                (text, 200, false)
            }
        }
        Ok(Err(error)) => {
            if let AppError::Internal(inner) = &error {
                tracing::error!(target: "rwfw::sockets", call = %name, error = %inner, "Internal server error");
            }
            let (status, body, retry) = error.parts();
            (
                error_reply(reference, status, body, retry),
                status.as_u16(),
                true,
            )
        }
        Err(join) => {
            panicked(&name, join);
            (internal(), 500, true)
        }
    };
    match db.finish(rollback).await {
        Err(error) if !rollback => {
            tracing::error!(
                target: "rwfw::sockets",
                call = %name, error = %error,
                "a socket call's transaction did not commit"
            );
            (internal(), 500)
        }
        _ => (reply, status),
    }
}

/// The panics of the calls, by name: when each was last logged and how many since.
static PANICS: Mutex<Option<HashMap<String, (std::time::Instant, u64)>>> = Mutex::new(None);

/// Log a call's panic, once a minute by name.
fn panicked(name: &str, join: tokio::task::JoinError) {
    let message = match join.try_into_panic() {
        Ok(payload) => payload
            .downcast_ref::<&str>()
            .map(|text| text.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic without a message".to_string()),
        Err(join) => join.to_string(),
    };
    let mut panics = PANICS.lock().unwrap_or_else(|e| e.into_inner());
    let panics = panics.get_or_insert_with(HashMap::new);
    let now = std::time::Instant::now();
    let entry = panics
        .entry(name.to_string())
        .or_insert((now - PANIC_EVERY, 0));
    entry.1 += 1;
    if now.duration_since(entry.0) >= PANIC_EVERY {
        tracing::error!(
            target: "rwfw::sockets",
            call = %name, count = entry.1, message = %message,
            "a socket call panicked"
        );
        *entry = (now, 0);
    }
}

/// A socket after the upgrade: its session, slot and subscription, then its tasks until the
/// end.
async fn serve<I: Send + Sync + 'static>(socket: WebSocket, opening: Opening<I>) {
    let Opening {
        state,
        channels,
        key,
        user,
        scope,
        session,
        address,
        since,
        who,
        calls,
        recheck,
        presence,
    } = opening;
    let registry = state.streams.registry().clone();
    let _guard = registry.socket();
    let config = state.streams.config().clone();
    let write = Duration::from_secs(config.socket_write_secs);
    let instance = state.streams.instance();
    let address = address.unwrap_or_else(|| "-".to_string());

    // 1. The session's user, whose sign-out stops the socket.
    let session = match session {
        None => None,
        Some(hash) => match machine::session_user(&state, Some(&hash), false).await {
            Ok(Some(found)) => Some((hash, found.id)),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    target: "rwfw::streams",
                    error = %format!("{error:#}"),
                    "a socket could not load its session's user"
                );
                refuse_open(
                    socket,
                    Stop::Renew(0),
                    Some(random_ms(1_000, 10_000)),
                    write,
                )
                .await;
                return;
            }
        },
    };
    let given = user;
    let user = user.or(session.as_ref().map(|(_, id)| *id));
    let refused = match machine::unblocked(&state, given, "socket").await {
        Checked::Fine => None,
        Checked::Retry => Some((Stop::Renew(0), Some(random_ms(1_000, 10_000)))),
        Checked::Stop(stop) => Some((stop, None)),
    };
    if let Some((stop, retry)) = refused {
        refuse_open(socket, stop, retry, write).await;
        return;
    }

    // 2. The rate of the key's opens, and its slot.
    let bucket = Bucket::Key(key.clone());
    if !registry.allow_open(&bucket) {
        tracing::debug!(target: "rwfw::streams", reason = "full", %key, "socket refused: too many opens");
        refuse_open(socket, Stop::Full, Some(random_ms(1_000, 5_000)), write).await;
        return;
    }
    let Some(slot) = registry.reserve(
        bucket,
        user,
        session.as_ref().map(|(hash, _)| hash.clone()),
        Some(key.clone()),
    ) else {
        tracing::debug!(target: "rwfw::streams", reason = "full", %key, "socket refused: streams.max_total reached");
        registry.refused("full: streams.max_total reached (a socket)".to_string());
        refuse_open(socket, Stop::Full, Some(random_ms(60_000, 300_000)), write).await;
        return;
    };

    // 3. The subscription, before the `open`: from then on nothing is lost without a resync.
    let subscription = if channels.is_empty() {
        None
    } else {
        match state.bus.subscribe(channels.clone()).await {
            Ok(subscription) => Some(subscription),
            Err(error) => {
                tracing::debug!(target: "rwfw::streams", reason = "renew", error = %error, "socket refused");
                refuse_open(
                    socket,
                    Stop::Renew(0),
                    Some(random_ms(1_000, 10_000)),
                    write,
                )
                .await;
                return;
            }
        }
    };
    let now = now_ms();
    let due = match &subscription {
        None => None,
        Some(_) => since.map(|since| since.min(now)).and_then(|since| {
            match state
                .bus
                .freshness(channels.iter().map(String::as_str), since, now)
            {
                Freshness::Fresh => None,
                Freshness::Changed | Freshness::Unknown { .. } => Some(Duration::ZERO),
            }
        }),
    };

    // 4. The tasks: the reader, the writer and the calls.
    let tick = Duration::from_secs(config.tick_secs);
    let link = Arc::new(Link::new(tick));
    let key: Arc<str> = Arc::from(key);
    let (sink, stream) = socket.split();
    let (frames, frames_out) = mpsc::channel(FRAMES);
    let (queue, queued) = mpsc::channel(config.socket_queue as usize);
    let mut writer = tokio::spawn(writer(sink, frames_out, link.clone(), tick, write));
    let mut reader = tokio::spawn(reader(
        stream,
        ReaderCtx {
            link: link.clone(),
            frames: frames.clone(),
            queue,
            state: state.clone(),
            key: key.clone(),
        },
    ));
    let check = Arc::new(SocketCheck {
        recheck,
        session,
        user: given,
        link: link.clone(),
    });
    let ticket = presence.map(|channels| state.streams.presence().ticket(key.clone(), channels));
    let clock = state.clock.clone();
    let calls_task = tokio::spawn(
        clock.scope(
            Calls {
                state: state.clone(),
                link: link.clone(),
                frames: frames.clone(),
                handlers: calls,
                check: check.clone(),
                who,
                user,
                key: key.clone(),
                scope,
                presence: ticket
                    .as_ref()
                    .map(|ticket| (ticket.presence().clone(), ticket.id())),
            }
            .run(queued),
        ),
    );

    tracing::debug!(
        target: "rwfw::streams",
        kind = "socket", key = %key, %instance, ip = %address, channels = channels.len(),
        "stream opened"
    );
    let opened = Instant::now();
    let live = Live {
        state: state.clone(),
        subscription,
        slot,
        due,
        check: Check::Socket(check),
        channels: channels.len(),
        presence: ticket,
    };
    let transport = Transport::Socket(SocketOut {
        frames,
        link: link.clone(),
        drain: Duration::from_secs(config.socket_drain_secs),
    });
    let reason = machine::run(live, transport).await;

    // 5. The end: no new call; after a Close, the writer sends it and the client has 2 s for
    // its own.
    link.closing.store(true, Ordering::Release);
    if link.is_close_sent() {
        let _ = tokio::time::timeout(write + Duration::from_secs(1), &mut writer).await;
        let _ = tokio::time::timeout(CLOSE_WAIT, &mut reader).await;
    }
    reader.abort();
    writer.abort();
    // A call in flight goes on by itself, counted until it ends.
    calls_task.abort();
    tracing::debug!(
        target: "rwfw::streams",
        kind = "socket", key = %key, %instance, ip = %address, reason,
        secs = opened.elapsed().as_secs(),
        messages = link.messages.load(Ordering::Relaxed),
        calls = link.calls.load(Ordering::Relaxed),
        busy = link.busy.load(Ordering::Relaxed),
        limited = link.limited.load(Ordering::Relaxed),
        "stream ended"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_a_ping_or_a_call_with_its_ref() {
        assert!(matches!(read_frame(r#"{"t":"ping"}"#), Some(Read::Ping)));
        let Some(Read::Call {
            name,
            reference,
            data,
        }) = read_frame(r#"{"call":"demo.hello","ref":7,"data":{"a":1}}"#)
        else {
            panic!("not a call");
        };
        assert_eq!((name.as_str(), reference), ("demo.hello", 7));
        assert_eq!(data, serde_json::json!({ "a": 1 }));
        let Some(Read::Call { data, .. }) = read_frame(r#"{"call":"demo.pending","ref":1}"#) else {
            panic!("not a call");
        };
        assert_eq!(data, serde_json::Value::Null);
        for invalid in [
            "not json",
            r#"{"t":"pong"}"#,
            r#"{"call":"demo.hello"}"#,
            r#"{"call":"demo.hello","ref":0}"#,
            r#"{"call":"demo.hello","ref":-1}"#,
            r#"{"call":"demo.hello","ref":1.5}"#,
            r#"{"call":"demo.hello","ref":9007199254740992}"#,
            r#"{"t":"ping","call":"demo.hello","ref":1}"#,
            "[]",
        ] {
            assert!(read_frame(invalid).is_none(), "{invalid}");
        }
        assert!(read_frame(r#"{"call":"x","ref":9007199254740991}"#).is_some());
    }

    #[test]
    fn the_server_frames_put_their_type_first() {
        assert_eq!(
            ServerFrame::Open { v: 1, at: Some(5) }.text(),
            r#"{"t":"open","v":1,"at":5}"#
        );
        assert_eq!(
            ServerFrame::Message {
                channel: "demo.devices.7",
                id: "981",
                at: None
            }
            .text(),
            r#"{"t":"message","channel":"demo.devices.7","id":"981","at":null}"#
        );
        assert_eq!(
            ServerFrame::Stop {
                reason: "denied",
                retry: None
            }
            .text(),
            r#"{"t":"stop","reason":"denied"}"#
        );
        assert_eq!(
            serde_json::to_string(&Reply {
                t: "reply",
                reference: 7,
                data: &serde_json::Value::Null
            })
            .unwrap(),
            r#"{"t":"reply","ref":7,"data":null}"#
        );
        let error = error_reply(
            7,
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({ "error": "too many calls" }),
            Some(Duration::from_millis(1500)),
        );
        assert_eq!(
            error,
            r#"{"t":"reply","ref":7,"status":429,"error":"too many calls","retry":1500}"#
        );
    }

    #[test]
    fn names_and_keys_have_a_shape() {
        assert!(call_name_problem("wired.hello").is_none());
        assert!(call_name_problem("a:b-c_d.9").is_none());
        assert!(call_name_problem("").is_some());
        assert!(call_name_problem("Wired.Hello").is_some());
        assert!(call_name_problem(&"a".repeat(101)).is_some());
        assert!(call_name_problem("rwfw.ping").is_some());
        assert!(key_problem(Some("device:7")).is_none());
        assert!(key_problem(None).is_some());
        assert!(key_problem(Some("")).is_some());
        assert!(key_problem(Some(&"k".repeat(191))).is_some());
        assert!(key_problem(Some("device\n7")).is_some());
    }

    #[test]
    fn the_data_error_says_where_and_what() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct Hello {
            machine: String,
            workspace: Workspace,
        }
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        struct Workspace {
            id: u64,
        }
        let read = |value: serde_json::Value| {
            serde_path_to_error::deserialize::<_, Hello>(value)
                .map_err(|error| DataError::of(&error))
                .unwrap_err()
        };
        let error = read(serde_json::json!({ "machine": "m1", "workspace": { "id": "x" } }));
        assert_eq!(
            (error.field.as_deref(), error.kind),
            (Some("workspace.id"), "type")
        );
        let error = read(serde_json::json!({ "workspace": { "id": 1 } }));
        assert_eq!((error.field, error.kind), (None, "missing"));
        let error = read(serde_json::json!({ "machine": "m", "workspace": { "id": 1 }, "x": 1 }));
        assert_eq!(error.kind, "unknown");
    }
}
