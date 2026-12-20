//! The live pages in a test: a stream of `/__rwfw/stream` on the served app, with the session of
//! the jar, read event by event (docs/STREAMS.md, "Testing").
//!
//! ```ignore
//! let token = app.channel_token("shop.orders.{id}", &[("id", "42")], Some(user.id));
//! let mut stream = app.stream(&[&token]).open().await;
//! stream.wait_for("rwfw-open").await;
//! // publish on shop.orders.42 …
//! stream.assert_refresh().await;
//! ```

use std::collections::VecDeque;
use std::panic::Location;
use std::time::Duration;

use super::TestApp;

/// How long a read waits for the next event.
const WAIT: Duration = Duration::from_secs(5);

impl TestApp {
    /// A stream of the live pages with `tokens` ([`channel_token`](Self::channel_token), or
    /// the `channel` attribute of a page), on one server of this app ([`serve`](Self::serve)),
    /// with the session's cookie of the jar. The in-memory requests (`app.get`) read the whole
    /// body, so they cannot read a stream.
    pub fn stream<'a>(&'a self, tokens: &[&str]) -> StreamRequest<'a> {
        StreamRequest {
            app: self,
            path: "/__rwfw/stream".to_string(),
            tokens: tokens.iter().map(|token| token.to_string()).collect(),
            since: None,
            reopen: None,
            headers: Vec::new(),
            same_origin: false,
        }
    }

    /// A data stream ([`streams::Data`](crate::streams::Data)) of the app's route `path`, on one
    /// server of this app, with the session's cookie of the jar: give it the route's own
    /// credentials with [`header`](StreamRequest::header). Its messages come as unnamed events
    /// ([`TestStream::next_message`]).
    pub fn data_stream<'a>(&'a self, path: &str) -> StreamRequest<'a> {
        StreamRequest {
            app: self,
            path: path.to_string(),
            tokens: Vec::new(),
            since: None,
            reopen: None,
            headers: Vec::new(),
            same_origin: false,
        }
    }

    /// The token a page of the session of `user` gets from `channel('pattern', …)`, with the
    /// request arriving now.
    #[track_caller]
    pub fn channel_token(
        &self,
        pattern: &str,
        params: &[(&str, &str)],
        user: Option<uuid::Uuid>,
    ) -> String {
        let streams = &self.state().streams;
        let entry = streams
            .table()
            .get(pattern)
            .unwrap_or_else(|| panic!("channel_token: no channel {pattern:?} is declared"));
        let values = params
            .iter()
            .map(|(name, value)| {
                let encoded = crate::streams::channels::encode(value)
                    .unwrap_or_else(|problem| panic!("channel_token: {name} {problem}"));
                (*name, encoded)
            })
            .collect();
        let name = entry
            .pattern
            .name(&values)
            .unwrap_or_else(|| panic!("channel_token: {pattern:?} needs every parameter"));
        let key = streams
            .key()
            .expect("channel_token: the app has no key for the streams");
        let tag = crate::streams::token::user_tag(key, user);
        crate::streams::token::sign(key, crate::streams::now_ms(), &tag, &name)
    }
}

/// A stream about to open: [`TestApp::stream`].
#[must_use]
pub struct StreamRequest<'a> {
    app: &'a TestApp,
    path: String,
    tokens: Vec<String>,
    since: Option<u64>,
    reopen: Option<&'static str>,
    headers: Vec<(String, String)>,
    same_origin: bool,
}

impl StreamRequest<'_> {
    /// `?since=`: the page knows everything up to `ms` (of the system clock).
    pub fn since(mut self, ms: u64) -> Self {
        self.since = Some(ms);
        self
    }

    /// `r=back`: the tab came back.
    pub fn back(mut self) -> Self {
        self.reopen = Some("back");
        self
    }

    /// `r=retry`: the same tokens again, after an error or a stop.
    pub fn retry(mut self) -> Self {
        self.reopen = Some("retry");
        self
    }

    /// A header of the request, such as `Origin` or `Last-Event-ID`.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// `Origin` of the served app, as a page of it sends.
    pub fn same_origin(mut self) -> Self {
        self.same_origin = true;
        self
    }

    /// Open it; the headers come at once, the events as they go out.
    #[track_caller]
    pub fn open(self) -> impl Future<Output = TestStream> {
        let caller = Location::caller();
        async move {
            let app = self.app;
            let url = app.inner.served.get_or_init(|| app.serve()).await.clone();
            let mut query: Vec<(String, String)> = self
                .tokens
                .iter()
                .map(|token| ("c".to_string(), token.clone()))
                .collect();
            if let Some(since) = self.since {
                query.push(("since".into(), since.to_string()));
            }
            if let Some(reopen) = self.reopen {
                query.push(("r".into(), reopen.to_string()));
            }
            let mut request = reqwest::Client::new()
                .get(format!("{url}{}", self.path))
                .query(&query);
            if let Some(session) = app.cookie(crate::auth::SESSION_COOKIE) {
                request = request.header(
                    "cookie",
                    format!("{}={session}", crate::auth::SESSION_COOKIE),
                );
            }
            if self.same_origin {
                request = request.header("origin", &url);
            }
            for (name, value) in &self.headers {
                request = request.header(name, value);
            }
            let response = request
                .send()
                .await
                .unwrap_or_else(|error| panic!("{caller}: GET {}: {error}", self.path));
            TestStream {
                response,
                buffer: String::new(),
                events: VecDeque::new(),
                ended: false,
            }
        }
    }
}

/// One event of a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEvent {
    /// The `event:` line; `None` for an unnamed event (a data stream's message).
    pub name: Option<String>,
    pub id: Option<String>,
    pub retry: Option<u64>,
    pub data: String,
}

impl StreamEvent {
    /// The data, read as JSON.
    #[track_caller]
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.data)
            .unwrap_or_else(|error| panic!("the event's data is not JSON ({error}): {self:?}"))
    }

    /// The channels of a `rwfw-refresh`, by name, as the stream sent them; `None` for a
    /// refresh of everything (`data: 1`) and for any data that does not name channels.
    pub fn channels(&self) -> Option<Vec<String>> {
        let value: serde_json::Value = serde_json::from_str(&self.data).ok()?;
        value
            .get("c")?
            .as_array()?
            .iter()
            .map(|name| name.as_str().map(str::to_string))
            .collect()
    }
}

/// An open stream: [`StreamRequest::open`].
pub struct TestStream {
    response: reqwest::Response,
    buffer: String,
    events: VecDeque<StreamEvent>,
    ended: bool,
}

impl TestStream {
    pub fn status(&self) -> u16 {
        self.response.status().as_u16()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    }

    /// Move the complete events of the buffer to the queue.
    fn parse(&mut self) {
        while let Some(end) = self.buffer.find("\n\n") {
            let block: String = self.buffer.drain(..end + 2).collect();
            let mut event = StreamEvent {
                name: None,
                id: None,
                retry: None,
                data: String::new(),
            };
            let mut has_data = false;
            for line in block.lines() {
                if line.starts_with(':') || line.is_empty() {
                    continue;
                }
                let (field, value) = line.split_once(':').unwrap_or((line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match field {
                    "event" => event.name = Some(value.to_string()),
                    "id" => event.id = Some(value.to_string()),
                    "retry" => event.retry = value.parse().ok(),
                    "data" => {
                        if has_data {
                            event.data.push('\n');
                        }
                        event.data.push_str(value);
                        has_data = true;
                    }
                    _ => {}
                }
            }
            if has_data || event.name.is_some() {
                self.events.push_back(event);
            }
        }
    }

    /// The next event within `wait`; `None` when the stream ended or nothing came.
    pub async fn next_within(&mut self, wait: Duration) -> Option<StreamEvent> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            self.parse();
            if let Some(event) = self.events.pop_front() {
                return Some(event);
            }
            if self.ended {
                return None;
            }
            match tokio::time::timeout_at(deadline, self.response.chunk()).await {
                Err(_) => return None,
                Ok(Ok(Some(chunk))) => self.buffer.push_str(&String::from_utf8_lossy(&chunk)),
                Ok(Ok(None) | Err(_)) => self.ended = true,
            }
        }
    }

    /// The next event, waiting up to 5 s; `None` once the stream ended.
    #[track_caller]
    pub fn next_event(&mut self) -> impl Future<Output = Option<StreamEvent>> + '_ {
        let caller = Location::caller();
        async move {
            let event = self.next_within(WAIT).await;
            if event.is_none() && !self.ended {
                panic!("{caller}: no event on the stream in {}s", WAIT.as_secs());
            }
            event
        }
    }

    /// Skip events until one named `name`, within 5 s.
    #[track_caller]
    pub fn wait_for<'a>(&'a mut self, name: &'a str) -> impl Future<Output = StreamEvent> + 'a {
        let caller = Location::caller();
        async move {
            let deadline = tokio::time::Instant::now() + WAIT;
            let mut seen = Vec::new();
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                match self.next_within(left).await {
                    Some(event) if event.name.as_deref() == Some(name) => return event,
                    Some(event) => seen.push(event),
                    None => panic!(
                        "{caller}: no {name} on the stream in {}s{}; before it: {seen:?}",
                        WAIT.as_secs(),
                        if self.ended { " (it ended)" } else { "" }
                    ),
                }
            }
        }
    }

    /// The next message of a data stream (an unnamed event), within 5 s, skipping ticks; any other
    /// event before it fails.
    #[track_caller]
    pub fn next_message(&mut self) -> impl Future<Output = StreamEvent> + '_ {
        let caller = Location::caller();
        async move {
            let deadline = tokio::time::Instant::now() + WAIT;
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                match self.next_within(left).await {
                    Some(event) if event.name.is_none() => return event,
                    Some(event) if event.name.as_deref() == Some("rwfw-tick") => {}
                    Some(event) => panic!("{caller}: expected a message, got {event:?}"),
                    None => panic!(
                        "{caller}: no message on the stream in {}s{}",
                        WAIT.as_secs(),
                        if self.ended { " (it ended)" } else { "" }
                    ),
                }
            }
        }
    }

    /// The next `rwfw-refresh`, within 5 s.
    #[track_caller]
    pub fn assert_refresh(&mut self) -> impl Future<Output = StreamEvent> + '_ {
        self.wait_for("rwfw-refresh")
    }

    /// The next `rwfw-stop` has `reason`, within 5 s; the stream ends after it.
    #[track_caller]
    pub fn assert_stopped<'a>(
        &'a mut self,
        reason: &'a str,
    ) -> impl Future<Output = StreamEvent> + 'a {
        let caller = Location::caller();
        async move {
            let event = self.wait_for("rwfw-stop").await;
            assert_eq!(
                event.json()["reason"],
                reason,
                "{caller}: the stream stopped with another reason: {event:?}"
            );
            event
        }
    }

    /// Nothing but ticks comes for `wait`.
    #[track_caller]
    pub fn assert_quiet(&mut self, wait: Duration) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let deadline = tokio::time::Instant::now() + wait;
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    return;
                }
                match self.next_within(left).await {
                    None => return,
                    Some(event) if event.name.as_deref() == Some("rwfw-tick") => {}
                    Some(event) => panic!("{caller}: expected a quiet stream, got {event:?}"),
                }
            }
        }
    }
}
