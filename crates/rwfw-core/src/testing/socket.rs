//! A socket in a test (`streams::Socket`): the handshake with a WebSocket client on the served
//! app, then frame by frame (docs/SOCKETS.md, "Testing").
//!
//! ```ignore
//! let mut socket = app.socket("/api/demo/devices/socket")
//!     .header("authorization", &format!("Bearer {token}"))
//!     .open()
//!     .await;
//! socket.assert_open().await;
//! let reply: HelloReply = socket.call("demo.hello", json!({ "machine": "m1" })).await.unwrap();
//! socket.assert_message("demo.devices.7").await;
//! ```

use std::collections::VecDeque;
use std::panic::Location;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use super::TestApp;

/// How long a read waits for the next frame.
const WAIT: Duration = Duration::from_secs(5);

impl TestApp {
    /// A socket ([`streams::Socket`](crate::streams::Socket)) of the app's route `path`, on one
    /// server of this app ([`serve`](Self::serve)): give it the route's credentials with
    /// [`header`](SocketRequest::header). As a native client, it sends no cookie unless
    /// [`session`](SocketRequest::session) asks.
    pub fn socket<'a>(&'a self, path: &str) -> SocketRequest<'a> {
        SocketRequest {
            app: self,
            path: path.to_string(),
            headers: Vec::new(),
            since: None,
            session: false,
            same_origin: false,
        }
    }
}

/// A socket about to open: [`TestApp::socket`].
#[must_use]
pub struct SocketRequest<'a> {
    app: &'a TestApp,
    path: String,
    headers: Vec<(String, String)>,
    since: Option<u64>,
    session: bool,
    same_origin: bool,
}

/// What a refused handshake answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub body: String,
}

impl SocketRequest<'_> {
    /// A header of the handshake, such as `Authorization` or `Origin`.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// `?since=`: the client knows everything up to `ms` (of the system clock).
    pub fn since(mut self, ms: u64) -> Self {
        self.since = Some(ms);
        self
    }

    /// The session's cookie of the jar, with the `Origin` of the served app, as a page of it
    /// sends.
    pub fn session(mut self) -> Self {
        self.session = true;
        self.same_origin = true;
        self
    }

    /// The `Origin` of the served app.
    pub fn same_origin(mut self) -> Self {
        self.same_origin = true;
        self
    }

    async fn handshake(
        self,
    ) -> Result<WebSocketStream<TcpStream>, tokio_tungstenite::tungstenite::Error> {
        let app = self.app;
        let url = app.inner.served.get_or_init(|| app.serve()).await.clone();
        let address = url.trim_start_matches("http://").to_string();
        let mut path = self.path.clone();
        if let Some(since) = self.since {
            path.push(if path.contains('?') { '&' } else { '?' });
            path.push_str(&format!("since={since}"));
        }
        let mut request = format!("ws://{address}{path}")
            .into_client_request()
            .expect("a socket's URL");
        let headers = request.headers_mut();
        if self.session
            && let Some(session) = app.cookie(crate::auth::SESSION_COOKIE)
        {
            let cookie = format!("{}={session}", crate::auth::SESSION_COOKIE);
            headers.insert("cookie", HeaderValue::from_str(&cookie).expect("a cookie"));
        }
        if self.same_origin {
            headers.insert("origin", HeaderValue::from_str(&url).expect("an origin"));
        }
        for (name, value) in &self.headers {
            let name: tokio_tungstenite::tungstenite::http::HeaderName =
                name.parse().expect("a header's name");
            headers.append(
                name,
                HeaderValue::from_str(value).expect("a header's value"),
            );
        }
        let tcp = TcpStream::connect(&address)
            .await
            .expect("the served app's port");
        let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(64 << 20))
            .max_frame_size(Some(64 << 20));
        tokio_tungstenite::client_async_with_config(request, tcp, Some(config))
            .await
            .map(|(stream, _)| stream)
    }

    /// Open it: the handshake must give 101.
    #[track_caller]
    pub fn open(self) -> impl Future<Output = TestSocket> {
        let caller = Location::caller();
        async move {
            let path = self.path.clone();
            match self.handshake().await {
                Ok(stream) => TestSocket::new(stream),
                Err(tokio_tungstenite::tungstenite::Error::Http(response)) => panic!(
                    "{caller}: the socket {path} answered {} instead of 101: {}",
                    response.status(),
                    String::from_utf8_lossy(response.body().as_deref().unwrap_or_default())
                ),
                Err(error) => panic!("{caller}: the socket {path}: {error}"),
            }
        }
    }

    /// The handshake must be refused: its status and body.
    #[track_caller]
    pub fn refused(self) -> impl Future<Output = Refused> {
        let caller = Location::caller();
        async move {
            let path = self.path.clone();
            match self.handshake().await {
                Ok(_) => panic!("{caller}: the socket {path} opened"),
                Err(tokio_tungstenite::tungstenite::Error::Http(response)) => Refused {
                    status: response.status().as_u16(),
                    body: String::from_utf8_lossy(response.body().as_deref().unwrap_or_default())
                        .into_owned(),
                },
                Err(error) => panic!("{caller}: the socket {path}: {error}"),
            }
        }
    }
}

/// A call's error reply: its `status` and the rest of the frame (`error`, `field`, `kind`,
/// `retry`...).
#[derive(Debug, Clone, PartialEq)]
pub struct CallError {
    pub status: u16,
    pub body: Value,
}

impl CallError {
    /// The `error` of the reply.
    pub fn error(&self) -> &str {
        self.body["error"].as_str().unwrap_or("")
    }
}

/// How a socket ended, as the client saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    /// A Close frame with its code.
    Code(u16),
    /// The connection went without a Close (1006).
    Dropped,
}

/// An open socket: [`SocketRequest::open`].
pub struct TestSocket {
    stream: WebSocketStream<TcpStream>,
    next_ref: u64,
    /// Frames read while waiting for a reply.
    frames: VecDeque<Value>,
    closed: Option<Closed>,
    pings: u64,
}

impl TestSocket {
    fn new(stream: WebSocketStream<TcpStream>) -> Self {
        Self {
            stream,
            next_ref: 1,
            frames: VecDeque::new(),
            closed: None,
            pings: 0,
        }
    }

    /// The protocol Pings of the server read so far (the client answers them by itself).
    pub fn pings(&self) -> u64 {
        self.pings
    }

    /// The next frame from the wire within `wait`; `None` once closed or when nothing came.
    async fn read_within(&mut self, wait: Duration) -> Option<Value> {
        if self.closed.is_some() {
            return None;
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let next = match tokio::time::timeout_at(deadline, self.stream.next()).await {
                Err(_) => return None,
                Ok(next) => next,
            };
            match next {
                Some(Ok(Message::Text(text))) => {
                    return Some(serde_json::from_str(text.as_str()).unwrap_or_else(|error| {
                        panic!("a server frame that is not JSON ({error}): {text}")
                    }));
                }
                Some(Ok(Message::Close(frame))) => {
                    self.closed = Some(match frame {
                        Some(frame) => Closed::Code(frame.code.into()),
                        None => Closed::Code(1005),
                    });
                    return None;
                }
                Some(Ok(Message::Ping(_))) => self.pings += 1,
                Some(Ok(_)) => {}
                Some(Err(_)) | None => {
                    self.closed = Some(Closed::Dropped);
                    return None;
                }
            }
        }
    }

    /// The next frame, a buffered one first, within `wait`.
    pub async fn next_within(&mut self, wait: Duration) -> Option<Value> {
        if let Some(frame) = self.frames.pop_front() {
            return Some(frame);
        }
        self.read_within(wait).await
    }

    /// The next frame, ticks included, waiting up to 5 s; `None` once closed.
    #[track_caller]
    pub fn next_frame(&mut self) -> impl Future<Output = Option<Value>> + '_ {
        let caller = Location::caller();
        async move {
            let frame = self.next_within(WAIT).await;
            if frame.is_none() && self.closed.is_none() {
                panic!("{caller}: no frame on the socket in {}s", WAIT.as_secs());
            }
            frame
        }
    }

    /// Skip ticks until a frame of type `t`, within 5 s; any other frame before it fails.
    #[track_caller]
    pub fn expect<'a>(&'a mut self, t: &'a str) -> impl Future<Output = Value> + 'a {
        let caller = Location::caller();
        async move {
            let deadline = tokio::time::Instant::now() + WAIT;
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                match self.next_within(left).await {
                    Some(frame) if frame["t"] == t => return frame,
                    Some(frame) if frame["t"] == "tick" => {}
                    Some(frame) => panic!("{caller}: expected a {t} frame, got {frame}"),
                    None => panic!(
                        "{caller}: no {t} frame in {}s{}",
                        WAIT.as_secs(),
                        match self.closed {
                            Some(closed) => format!(" (closed: {closed:?})"),
                            None => String::new(),
                        }
                    ),
                }
            }
        }
    }

    /// The `open` frame: version 1.
    #[track_caller]
    pub fn assert_open(&mut self) -> impl Future<Output = Value> + '_ {
        let caller = Location::caller();
        async move {
            let frame = self.expect("open").await;
            assert_eq!(frame["v"], 1, "{caller}: {frame}");
            frame
        }
    }

    /// A `message` of `channel`, skipping ticks.
    #[track_caller]
    pub fn assert_message<'a>(&'a mut self, channel: &'a str) -> impl Future<Output = Value> + 'a {
        let caller = Location::caller();
        async move {
            let frame = self.expect("message").await;
            assert_eq!(frame["channel"], channel, "{caller}: {frame}");
            frame
        }
    }

    /// A `resync`, skipping ticks.
    #[track_caller]
    pub fn assert_resync(&mut self) -> impl Future<Output = Value> + '_ {
        self.expect("resync")
    }

    /// A `stop` with `reason`, skipping ticks.
    #[track_caller]
    pub fn assert_stop<'a>(&'a mut self, reason: &'a str) -> impl Future<Output = Value> + 'a {
        let caller = Location::caller();
        async move {
            let frame = self.expect("stop").await;
            assert_eq!(frame["reason"], reason, "{caller}: {frame}");
            frame
        }
    }

    /// The socket closes within 5 s with `code` (1006: without a Close); the frames before it
    /// are skipped.
    #[track_caller]
    pub fn assert_closed(&mut self, code: u16) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            self.frames.clear();
            let deadline = tokio::time::Instant::now() + WAIT;
            while self.closed.is_none() {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    panic!("{caller}: the socket did not close in {}s", WAIT.as_secs());
                }
                self.read_within(left).await;
            }
            let found = match self.closed {
                Some(Closed::Code(code)) => code,
                _ => 1006,
            };
            assert_eq!(found, code, "{caller}: closed with {:?}", self.closed);
        }
    }

    /// How it closed, if it did.
    pub fn closed(&self) -> Option<Closed> {
        self.closed
    }

    /// Send a text frame as it is: a malformed one, for instance.
    pub async fn send_raw(&mut self, text: &str) {
        let _ = self.stream.send(Message::Text(text.into())).await;
    }

    /// Send a binary frame.
    pub async fn send_binary(&mut self, bytes: &[u8]) {
        let _ = self
            .stream
            .send(Message::Binary(bytes.to_vec().into()))
            .await;
    }

    /// A text frame whose bytes are not UTF-8.
    pub async fn send_invalid_utf8(&mut self) {
        use tokio_tungstenite::tungstenite::protocol::frame::Frame;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::{Data, OpCode};
        let frame = Frame::message(vec![0xff, 0xfe, 0xfd], OpCode::Data(Data::Text), true);
        let _ = self.stream.send(Message::Frame(frame)).await;
    }

    /// Read what comes for `wait`, keeping the frames for later: to count the Pings, for
    /// instance.
    pub async fn listen(&mut self, wait: Duration) {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return;
            }
            match self.read_within(left).await {
                Some(frame) => self.frames.push_back(frame),
                None => return,
            }
        }
    }

    /// The client's sign of life.
    pub async fn ping(&mut self) {
        self.send_raw(r#"{"t":"ping"}"#).await;
    }

    /// Send a call without waiting for its reply: its `ref`.
    pub async fn send_call(&mut self, name: &str, data: Value) -> u64 {
        let reference = self.next_ref;
        self.next_ref += 1;
        let frame = serde_json::json!({ "call": name, "ref": reference, "data": data });
        self.send_raw(&frame.to_string()).await;
        reference
    }

    /// The reply of the call `reference`, within 5 s; the other frames stay for
    /// [`next_frame`](Self::next_frame).
    #[track_caller]
    pub fn reply(&mut self, reference: u64) -> impl Future<Output = Value> + '_ {
        let caller = Location::caller();
        async move {
            if let Some(at) = self
                .frames
                .iter()
                .position(|frame| frame["t"] == "reply" && frame["ref"] == reference)
            {
                return self.frames.remove(at).expect("found");
            }
            let deadline = tokio::time::Instant::now() + WAIT;
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                match self.read_within(left).await {
                    Some(frame) if frame["t"] == "reply" && frame["ref"] == reference => {
                        return frame;
                    }
                    Some(frame) => self.frames.push_back(frame),
                    None => panic!(
                        "{caller}: no reply to call {reference} in {}s{}",
                        WAIT.as_secs(),
                        match self.closed {
                            Some(closed) => format!(" (closed: {closed:?})"),
                            None => String::new(),
                        }
                    ),
                }
            }
        }
    }

    /// Call `name` with `data` and wait for its reply: its `data` as `T`, or the error.
    #[track_caller]
    pub fn call<'a, T: DeserializeOwned>(
        &'a mut self,
        name: &'a str,
        data: Value,
    ) -> impl Future<Output = Result<T, CallError>> + 'a {
        let caller = Location::caller();
        async move {
            let reference = self.send_call(name, data).await;
            let mut frame = self.reply(reference).await;
            match frame.get("status").and_then(Value::as_u64) {
                Some(status) => {
                    let body = frame.as_object_mut().expect("a reply is an object");
                    for key in ["t", "ref", "status"] {
                        body.remove(key);
                    }
                    Err(CallError {
                        status: status as u16,
                        body: Value::Object(body.clone()),
                    })
                }
                None => Ok(
                    serde_json::from_value(frame["data"].take()).unwrap_or_else(|error| {
                        panic!("{caller}: the reply's data of {name} is not the type: {error}")
                    }),
                ),
            }
        }
    }

    /// Close from the client's side, with 1000, and wait for the server's Close.
    pub async fn close(&mut self) {
        let _ = self.stream.close(None).await;
        let _ = tokio::time::timeout(WAIT, async {
            while let Some(Ok(_)) = self.stream.next().await {}
        })
        .await;
        self.closed.get_or_insert(Closed::Code(1000));
    }

    /// Drop the connection without a Close: a client that died.
    pub fn drop_connection(self) {
        drop(self);
    }
}
