//! The sender: OTLP/HTTP in JSON, in batches, from a task of its own.
//!
//! A request never waits for it and never fails by it. What cannot go is dropped, counted and
//! told to the log once a minute.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use axum::body::Bytes;
use axum::http::{HeaderValue, header::CONTENT_TYPE};
use serde_json::{Value as Json, json};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::Instant;

use super::config::TraceConfig;
use super::record::{Query, Trace, hex, random};

/// The spans of one POST.
const MAX_BATCH: usize = 512;
/// How long the first record of a batch waits for the others.
const MAX_WAIT: Duration = Duration::from_secs(5);
/// The estimated bytes that may wait to go out.
const MAX_QUEUED: usize = 16 * 1024 * 1024;
/// The estimate of a span besides its texts.
const SPAN_BYTES: usize = 300;
/// The time of one attempt.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The waits before the second and the third attempt.
const BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];
/// The longest wait a `Retry-After` gets. What does not fit in the queue meanwhile is dropped.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// How much of a 2xx answer is read.
const MAX_ANSWER: usize = 64 * 1024;
/// The time between two warnings of a loss.
const WARN_EVERY: Duration = Duration::from_secs(60);

/// The value of an attribute.
pub(crate) enum Value {
    Text(String),
    Int(i64),
    Float(f64),
}

/// The kind of a record's span.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Server,
    Consumer,
}

/// A record that ended: its span, and the queries that become its children.
pub(crate) struct Finished {
    pub ids: Trace,
    pub parent: Option<[u8; 8]>,
    pub name: String,
    pub kind: Kind,
    pub begun: SystemTime,
    pub elapsed: Duration,
    pub failed: bool,
    pub attributes: Vec<(&'static str, Value)>,
    pub queries: Vec<Query>,
}

impl Finished {
    fn spans(&self) -> usize {
        1 + self.queries.len()
    }

    /// The estimate of what it holds in the queue.
    fn bytes(&self) -> usize {
        let attributes: usize = self
            .attributes
            .iter()
            .map(|(_, value)| match value {
                Value::Text(text) => text.len(),
                Value::Int(_) | Value::Float(_) => 0,
            })
            .sum();
        let queries: usize = self.queries.iter().map(|query| query.sql.len()).sum();
        self.name.len() + attributes + queries + SPAN_BYTES * self.spans()
    }
}

struct Queued {
    finished: Finished,
    bytes: usize,
    at: Instant,
}

enum Message {
    Finished(Box<Queued>),
    Flush(oneshot::Sender<()>),
}

/// The spans lost and not yet told.
#[derive(Default)]
struct Loss {
    lost: AtomicU64,
    reason: Mutex<Cow<'static, str>>,
    news: Notify,
    #[cfg(test)]
    all: Mutex<Vec<(u64, String)>>,
}

impl Loss {
    fn add(&self, spans: u64, reason: impl Into<Cow<'static, str>>) {
        let reason = reason.into();
        #[cfg(test)]
        self.all.lock().unwrap().push((spans, reason.to_string()));
        *self.reason.lock().unwrap_or_else(|e| e.into_inner()) = reason;
        self.lost.fetch_add(spans, Ordering::Relaxed);
        self.news.notify_one();
    }

    fn warn(&self) -> bool {
        let lost = self.lost.swap(0, Ordering::Relaxed);
        if lost == 0 {
            return false;
        }
        let reason = self
            .reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        tracing::warn!(
            target: "rwfw::trace",
            lost,
            reason = %reason,
            "spans were not sent to the collector"
        );
        true
    }

    /// Warn at most once every [`WARN_EVERY`], until the sender ends.
    async fn report(self: Arc<Self>, mut ended: oneshot::Receiver<()>) {
        loop {
            tokio::select! {
                _ = self.news.notified() => {}
                _ = &mut ended => break,
            }
            if self.warn() {
                tokio::select! {
                    _ = tokio::time::sleep(WARN_EVERY) => {}
                    _ = &mut ended => break,
                }
            }
        }
        self.warn();
    }
}

struct Shared {
    /// The estimate of what is queued and not yet out.
    bytes: AtomicUsize,
    /// How many flushes wait: while any does, nothing waits.
    flushes: watch::Sender<usize>,
    loss: Arc<Loss>,
}

/// The way into the sender's task, which ends when the last clone is gone.
#[derive(Clone)]
pub(crate) struct Exporter {
    queue: mpsc::UnboundedSender<Message>,
    shared: Arc<Shared>,
    /// [`MAX_QUEUED`]; the tests lower it.
    cap: usize,
}

impl Exporter {
    /// `system`: "postgresql" or "sqlite", the `db.system.name` of the queries.
    pub(crate) fn start(
        config: &TraceConfig,
        service: String,
        system: &'static str,
    ) -> anyhow::Result<Self> {
        let endpoint = config
            .endpoint
            .as_deref()
            .context("trace.endpoint is missing")?;
        let mut headers = config.header_map()?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let mut client = reqwest::Client::builder()
            // A redirect would take the headers to another place.
            .redirect(reqwest::redirect::Policy::none())
            .default_headers(headers)
            .timeout(TIMEOUT);
        if config.is_local() {
            // `HTTP_PROXY` would take them, in plain text, to another machine.
            client = client.no_proxy();
        }
        let client = client.build()?;
        let shared = Arc::new(Shared {
            bytes: AtomicUsize::new(0),
            flushes: watch::Sender::new(0),
            loss: Arc::default(),
        });
        let (queue, messages) = mpsc::unbounded_channel();
        let sender = Sender {
            client,
            url: format!("{}/v1/traces", endpoint.trim().trim_end_matches('/')),
            service,
            system,
            shared: shared.clone(),
        };
        let (alive, ended) = oneshot::channel();
        tokio::spawn(shared.loss.clone().report(ended));
        tokio::spawn(sender.run(messages, alive));
        Ok(Self {
            queue,
            shared,
            cap: MAX_QUEUED,
        })
    }

    /// Never waits and never fails.
    pub(crate) fn offer(&self, finished: Finished) {
        let (spans, bytes) = (finished.spans() as u64, finished.bytes());
        let queued = self.shared.bytes.fetch_add(bytes, Ordering::Relaxed);
        if queued.saturating_add(bytes) > self.cap {
            self.shared.bytes.fetch_sub(bytes, Ordering::Relaxed);
            self.shared.loss.add(spans, "queue full");
            return;
        }
        let message = Message::Finished(Box::new(Queued {
            finished,
            bytes,
            at: Instant::now(),
        }));
        if self.queue.send(message).is_err() {
            // The runtime is shutting down.
            self.shared.bytes.fetch_sub(bytes, Ordering::Relaxed);
        }
    }

    /// Send what is queued, one attempt a batch, for up to `limit`, and tell the log what was lost:
    /// the process may end right after.
    pub(crate) async fn flush(&self, limit: Duration) {
        let (done, waited) = oneshot::channel();
        // Counted first: the task takes one off when it reads the message.
        self.shared.flushes.send_modify(|flushes| *flushes += 1);
        if self.queue.send(Message::Flush(done)).is_ok()
            && tokio::time::timeout(limit, waited).await.is_err()
        {
            tracing::warn!(
                target: "rwfw::trace",
                "the collector did not take the last spans in {} s",
                limit.as_secs()
            );
        }
        self.shared.loss.warn();
    }
}

/// What to do after one attempt.
enum Attempt {
    Done,
    Drop(Cow<'static, str>),
    Retry(Cow<'static, str>, Option<Duration>),
}

struct Sender {
    client: reqwest::Client,
    url: String,
    service: String,
    system: &'static str,
    shared: Arc<Shared>,
}

impl Sender {
    /// `_alive` ends the reporter of the losses when it is dropped.
    async fn run(
        self,
        mut messages: mpsc::UnboundedReceiver<Message>,
        _alive: oneshot::Sender<()>,
    ) {
        // The record that did not fit in the last batch.
        let mut held: Option<Box<Queued>> = None;
        // Until when the collector asked not to be called.
        let mut closed_until = None;
        loop {
            let first = match held.take() {
                Some(queued) => queued,
                None => match messages.recv().await {
                    Some(Message::Finished(queued)) => queued,
                    Some(Message::Flush(done)) => {
                        self.flushed(done);
                        continue;
                    }
                    None => break,
                },
            };
            let deadline = first.at + MAX_WAIT;
            let mut spans = first.finished.spans();
            let mut batch = vec![*first];
            let mut flush = None;
            while spans < MAX_BATCH {
                let message = tokio::select! {
                    // What is already queued goes along, even past the deadline.
                    biased;
                    message = messages.recv() => message,
                    _ = tokio::time::sleep_until(deadline) => break,
                };
                match message {
                    Some(Message::Finished(queued)) => {
                        if spans + queued.finished.spans() > MAX_BATCH {
                            held = Some(queued);
                            break;
                        }
                        spans += queued.finished.spans();
                        batch.push(*queued);
                    }
                    Some(Message::Flush(done)) => {
                        flush = Some(done);
                        break;
                    }
                    None => break,
                }
            }
            let bytes: usize = batch.iter().map(|queued| queued.bytes).sum();
            self.send(batch, &mut closed_until).await;
            self.shared.bytes.fetch_sub(bytes, Ordering::Relaxed);
            if let Some(done) = flush {
                self.flushed(done);
            }
        }
    }

    fn flushed(&self, done: oneshot::Sender<()>) {
        self.shared.flushes.send_modify(|flushes| *flushes -= 1);
        // The caller may have given up.
        let _ = done.send(());
    }

    async fn send(&self, batch: Vec<Queued>, closed_until: &mut Option<Instant>) {
        let mut spans = Vec::new();
        for queued in batch {
            self.spans(queued.finished, &mut spans);
        }
        let count = spans.len() as u64;
        let body = Bytes::from(self.body(spans).to_string());
        let mut flushes = self.shared.flushes.subscribe();
        let mut attempt = 0;
        loop {
            if let Some(until) = closed_until.take() {
                tokio::select! {
                    _ = tokio::time::sleep_until(until) => {}
                    // The guard it gives back stays in the block: it cannot cross an await.
                    _ = async { let _ = flushes.wait_for(|flushes| *flushes > 0).await; } => {}
                }
            }
            let last = *flushes.borrow() > 0 || attempt == BACKOFF.len();
            let (reason, after) = match self.post(body.clone(), count).await {
                Attempt::Done => return,
                Attempt::Drop(reason) => return self.shared.loss.add(count, reason),
                Attempt::Retry(reason, after) => (reason, after),
            };
            // What the collector asked holds the next batch too.
            *closed_until = after.map(|after| Instant::now() + after.min(MAX_RETRY_AFTER));
            if last {
                return self.shared.loss.add(count, reason);
            }
            if closed_until.is_none() {
                *closed_until = Some(Instant::now() + BACKOFF[attempt]);
            }
            attempt += 1;
        }
    }

    async fn post(&self, body: Bytes, count: u64) -> Attempt {
        let Ok(mut response) = self.client.post(&self.url).body(body).send().await else {
            // The error quotes the URL: it stays here.
            return Attempt::Retry("network".into(), None);
        };
        let status = response.status();
        if !status.is_success() {
            let reason = format!("status {}", status.as_u16()).into();
            return match status.as_u16() {
                408 | 429 | 502 | 503 | 504 => {
                    Attempt::Retry(reason, crate::budget::retry_after(response.headers()))
                }
                _ => Attempt::Drop(reason),
            };
        }
        let mut answer = Vec::new();
        while answer.len() < MAX_ANSWER
            && let Ok(Some(chunk)) = response.chunk().await
        {
            answer.extend_from_slice(&chunk[..chunk.len().min(MAX_ANSWER - answer.len())]);
        }
        let rejected = rejected(&answer).min(count);
        if rejected > 0 {
            self.shared.loss.add(rejected, "rejected");
        }
        Attempt::Done
    }

    /// The span of a record and one for each of its queries.
    fn spans(&self, finished: Finished, spans: &mut Vec<Json>) {
        let trace = hex(&finished.ids.trace);
        let parent = hex(&finished.ids.span);
        let kind = match finished.kind {
            Kind::Server => 2,
            Kind::Consumer => 5,
        };
        let attributes = finished
            .attributes
            .iter()
            .map(|(key, value)| attribute(key, value))
            .collect();
        spans.push(span(
            &trace,
            &parent,
            finished.parent.map(|parent| hex(&parent)),
            &finished.name,
            kind,
            (finished.begun, finished.elapsed),
            finished.failed,
            attributes,
        ));
        for query in finished.queries {
            let clean = super::text::clean(&query.sql, self.system == "sqlite");
            let name = match &clean.table {
                Some(table) => format!("{} {table}", clean.verb),
                None => clean.verb.clone(),
            };
            let mut attributes = vec![
                text_attribute("db.system.name", self.system),
                text_attribute("db.operation.name", &clean.verb),
            ];
            if let Some(text) = &clean.text {
                attributes.push(text_attribute("db.query.text", text));
            }
            spans.push(span(
                &trace,
                &hex(&random::<8>()),
                Some(parent.clone()),
                &name,
                3,
                (query.begun, query.elapsed),
                query.failed,
                attributes,
            ));
        }
    }

    fn body(&self, spans: Vec<Json>) -> Json {
        let version = env!("CARGO_PKG_VERSION");
        json!({
            "resourceSpans": [{
                "resource": { "attributes": [
                    text_attribute("service.name", &self.service),
                    text_attribute("telemetry.sdk.name", "rwfw"),
                    text_attribute("telemetry.sdk.language", "rust"),
                    text_attribute("telemetry.sdk.version", version),
                ]},
                "scopeSpans": [{
                    "scope": { "name": "rwfw", "version": version },
                    "spans": spans,
                }],
            }]
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn span(
    trace: &str,
    id: &str,
    parent: Option<String>,
    name: &str,
    kind: u8,
    (begun, elapsed): (SystemTime, Duration),
    failed: bool,
    attributes: Vec<Json>,
) -> Json {
    let nanos = |time: Duration| time.as_nanos().to_string();
    let start = begun.duration_since(UNIX_EPOCH).unwrap_or_default();
    let mut span = json!({
        "traceId": trace,
        "spanId": id,
        "name": name,
        "kind": kind,
        "startTimeUnixNano": nanos(start),
        "endTimeUnixNano": nanos(start.saturating_add(elapsed)),
        "attributes": attributes,
        "flags": 1,
    });
    if let Some(parent) = parent {
        span["parentSpanId"] = parent.into();
    }
    if failed {
        span["status"] = json!({ "code": 2 });
    }
    span
}

fn attribute(key: &str, value: &Value) -> Json {
    let value = match value {
        Value::Text(text) => json!({ "stringValue": text }),
        // 64 bits do not fit in a JSON number everywhere: OTLP writes them as text.
        Value::Int(number) => json!({ "intValue": number.to_string() }),
        Value::Float(number) => json!({ "doubleValue": number }),
    };
    json!({ "key": key, "value": value })
}

fn text_attribute(key: &str, text: &str) -> Json {
    json!({ "key": key, "value": { "stringValue": text } })
}

/// `partialSuccess.rejectedSpans` of an answer, a number or a text; zero without it.
fn rejected(answer: &[u8]) -> u64 {
    let Ok(answer) = serde_json::from_slice::<Json>(answer) else {
        return 0;
    };
    let rejected = &answer["partialSuccess"]["rejectedSpans"];
    rejected
        .as_u64()
        .or_else(|| rejected.as_str().and_then(|text| text.parse().ok()))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderMap, StatusCode, Uri};

    use super::*;

    type Answer = (u16, Vec<(&'static str, &'static str)>, &'static str);

    #[derive(Default)]
    struct Collector {
        /// The path, the headers and the body of each request.
        seen: Mutex<Vec<(String, HeaderMap, Json)>>,
        /// What to answer, in order; 200 when it runs out.
        answers: Mutex<VecDeque<Answer>>,
    }

    impl Collector {
        fn hits(&self) -> usize {
            self.seen.lock().unwrap().len()
        }

        fn spans(&self, hit: usize) -> Vec<Json> {
            self.seen.lock().unwrap()[hit].2["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .unwrap()
                .clone()
        }

        async fn wait_hits(&self, hits: usize) {
            tokio::time::timeout(Duration::from_secs(8), async {
                while self.hits() < hits {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the collector was not called");
        }
    }

    fn to(endpoint: String) -> TraceConfig {
        TraceConfig {
            endpoint: Some(endpoint),
            ..TraceConfig::default()
        }
    }

    async fn collector(answers: Vec<Answer>) -> (Arc<Collector>, TraceConfig) {
        let collector = Arc::new(Collector::default());
        collector.answers.lock().unwrap().extend(answers);
        let state = collector.clone();
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let state = state.clone();
            async move {
                let body = serde_json::from_slice(&body).unwrap_or_default();
                state
                    .seen
                    .lock()
                    .unwrap()
                    .push((uri.path().to_string(), headers, body));
                let (status, headers, body) = state
                    .answers
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or((200, Vec::new(), "{}"));
                let mut map = HeaderMap::new();
                for (name, value) in headers {
                    map.insert(name, HeaderValue::from_static(value));
                }
                (StatusCode::from_u16(status).unwrap(), map, body)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (collector, to(format!("http://{address}/otlp/")))
    }

    fn exporter(config: &TraceConfig) -> Exporter {
        Exporter::start(config, "my-app".to_string(), "sqlite").unwrap()
    }

    fn finished(queries: usize) -> Finished {
        let begun = UNIX_EPOCH + Duration::from_secs(1);
        Finished {
            ids: Trace {
                trace: [0xab; 16],
                span: [0xcd; 8],
                sampled: true,
            },
            parent: None,
            name: "GET /x".to_string(),
            kind: Kind::Server,
            begun,
            elapsed: Duration::from_millis(5),
            failed: false,
            attributes: Vec::new(),
            queries: (0..queries)
                .map(|_| Query {
                    sql: "SELECT * FROM \"t\" WHERE a = 's3cret'".to_string(),
                    begun,
                    elapsed: Duration::from_millis(1),
                    failed: false,
                })
                .collect(),
        }
    }

    /// Drop the exporter, which sends at once with its retries, and wait for the task to end.
    async fn finish(exporter: Exporter) -> Vec<(u64, String)> {
        let shared = exporter.shared.clone();
        drop(exporter);
        tokio::time::timeout(Duration::from_secs(8), async {
            while Arc::strong_count(&shared) > 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the task did not end");
        shared.loss.all.lock().unwrap().clone()
    }

    const FIVE: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn the_json_and_the_headers() {
        let (collector, mut config) = collector(Vec::new()).await;
        config
            .headers
            .insert("x_api_key".to_string(), "k".to_string());
        let exporter = exporter(&config);
        let mut record = finished(1);
        record.parent = Some([0x11; 8]);
        record.kind = Kind::Consumer;
        record.failed = true;
        record.attributes = vec![
            ("a", Value::Text("x".to_string())),
            ("b", Value::Int(7)),
            ("c", Value::Float(0.5)),
        ];
        exporter.offer(record);
        exporter.flush(FIVE).await;

        assert_eq!(collector.hits(), 1);
        let (path, headers, mut body) = collector.seen.lock().unwrap()[0].clone();
        assert_eq!(path, "/otlp/v1/traces");
        assert_eq!(headers["x-api-key"], "k");
        assert_eq!(headers["content-type"], "application/json");

        let child = &mut body["resourceSpans"][0]["scopeSpans"][0]["spans"][1]["spanId"];
        let id = child.as_str().unwrap().to_string();
        assert_eq!(id.len(), 16);
        assert_ne!(id, "cdcdcdcdcdcdcdcd");
        *child = "child".into();

        let version = env!("CARGO_PKG_VERSION");
        let text = |key: &str, value: &str| json!({"key": key, "value": {"stringValue": value}});
        let trace = "ab".repeat(16);
        assert_eq!(
            body,
            json!({"resourceSpans": [{
                "resource": {"attributes": [
                    text("service.name", "my-app"),
                    text("telemetry.sdk.name", "rwfw"),
                    text("telemetry.sdk.language", "rust"),
                    text("telemetry.sdk.version", version),
                ]},
                "scopeSpans": [{
                    "scope": {"name": "rwfw", "version": version},
                    "spans": [{
                        "traceId": trace,
                        "spanId": "cdcdcdcdcdcdcdcd",
                        "parentSpanId": "1111111111111111",
                        "name": "GET /x",
                        "kind": 5,
                        "startTimeUnixNano": "1000000000",
                        "endTimeUnixNano": "1005000000",
                        "attributes": [
                            text("a", "x"),
                            {"key": "b", "value": {"intValue": "7"}},
                            {"key": "c", "value": {"doubleValue": 0.5}},
                        ],
                        "flags": 1,
                        "status": {"code": 2},
                    }, {
                        "traceId": trace,
                        "spanId": "child",
                        "parentSpanId": "cdcdcdcdcdcdcdcd",
                        "name": "SELECT t",
                        "kind": 3,
                        "startTimeUnixNano": "1000000000",
                        "endTimeUnixNano": "1001000000",
                        "attributes": [
                            text("db.system.name", "sqlite"),
                            text("db.operation.name", "SELECT"),
                            text("db.query.text", "SELECT * FROM \"t\" WHERE a = ?"),
                        ],
                        "flags": 1,
                    }],
                }],
            }]})
        );
    }

    #[tokio::test]
    async fn a_query_without_a_clean_text_goes_by_its_verb() {
        let (collector, config) = collector(Vec::new()).await;
        let exporter = exporter(&config);
        let mut record = finished(1);
        record.queries[0].sql = "SELECT 's3cret".to_string();
        exporter.offer(record);
        exporter.flush(FIVE).await;
        let spans = collector.spans(0);
        assert!(spans[0].get("parentSpanId").is_none());
        assert_eq!(spans[1]["name"], "SELECT");
        assert_eq!(spans[1]["attributes"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_refusal_is_not_repeated() {
        let (collector, config) = collector(vec![(400, Vec::new(), "no")]).await;
        let exporter = exporter(&config);
        exporter.offer(finished(1));
        let lost = finish(exporter).await;
        assert_eq!(collector.hits(), 1);
        assert_eq!(lost, [(2, "status 400".to_string())]);
    }

    #[tokio::test]
    async fn an_unavailable_collector_is_tried_again() {
        let (collector, config) = collector(vec![(503, Vec::new(), "")]).await;
        let exporter = exporter(&config);
        exporter.offer(finished(0));
        let begun = Instant::now();
        let lost = finish(exporter).await;
        assert_eq!(collector.hits(), 2);
        assert!(begun.elapsed() >= BACKOFF[0]);
        assert!(lost.is_empty());
    }

    #[tokio::test]
    async fn retry_after_sets_the_wait_and_the_attempts_end() {
        let busy: Answer = (429, vec![("retry-after", "0")], "");
        let (collector, config) = collector(vec![busy.clone(), busy.clone(), busy]).await;
        let exporter = exporter(&config);
        exporter.offer(finished(0));
        let begun = Instant::now();
        let lost = finish(exporter).await;
        assert_eq!(collector.hits(), 3);
        assert!(begun.elapsed() < BACKOFF[0]);
        assert_eq!(lost, [(1, "status 429".to_string())]);
    }

    #[tokio::test]
    async fn what_the_collector_asks_holds_the_next_batch() {
        let busy: Answer = (429, vec![("retry-after", "1")], "");
        let none: Answer = (429, vec![("retry-after", "0")], "");
        let (collector, config) = collector(vec![none.clone(), none, busy]).await;
        let exporter = exporter(&config);
        exporter.offer(finished(MAX_BATCH - 1));
        collector.wait_hits(3).await;
        let begun = Instant::now();
        exporter.offer(finished(MAX_BATCH - 1));
        collector.wait_hits(4).await;
        assert!(begun.elapsed() > Duration::from_millis(800));
        let lost = finish(exporter).await;
        assert_eq!(lost, [(MAX_BATCH as u64, "status 429".to_string())]);
    }

    #[tokio::test]
    async fn rejected_spans_are_counted() {
        let (_collector, config) = collector(vec![
            (
                200,
                Vec::new(),
                r#"{"partialSuccess":{"rejectedSpans":"2"}}"#,
            ),
            (200, Vec::new(), r#"{"partialSuccess":{"rejectedSpans":1}}"#),
        ])
        .await;
        let exporter = exporter(&config);
        exporter.offer(finished(3));
        exporter.flush(FIVE).await;
        exporter.offer(finished(3));
        let lost = finish(exporter).await;
        assert_eq!(
            lost,
            [(2, "rejected".to_string()), (1, "rejected".to_string())]
        );
    }

    #[tokio::test]
    async fn a_full_queue_drops_and_counts() {
        let (collector, config) = collector(Vec::new()).await;
        let mut exporter = exporter(&config);
        exporter.cap = 700;
        // The task does not run before the flush: two fit, the third does not.
        for _ in 0..3 {
            exporter.offer(finished(0));
        }
        exporter.flush(FIVE).await;
        assert_eq!(collector.spans(0).len(), 2);
        assert_eq!(exporter.shared.bytes.load(Ordering::Relaxed), 0);
        assert_eq!(
            *exporter.shared.loss.all.lock().unwrap(),
            [(1, "queue full".to_string())]
        );
        exporter.offer(finished(0));
        exporter.flush(FIVE).await;
        assert_eq!(collector.hits(), 2);
    }

    #[tokio::test]
    async fn flush_sends_what_waits_in_batches() {
        let (collector, config) = collector(Vec::new()).await;
        let exporter = exporter(&config);
        exporter.flush(FIVE).await;
        assert_eq!(collector.hits(), 0);
        for _ in 0..3 {
            exporter.offer(finished(200));
        }
        exporter.flush(FIVE).await;
        assert_eq!(collector.hits(), 2);
        assert_eq!(collector.spans(0).len(), 402);
        assert_eq!(collector.spans(1).len(), 201);
    }

    #[tokio::test]
    async fn flush_cuts_a_wait_short_and_tries_once() {
        let busy: Answer = (503, vec![("retry-after", "30")], "");
        let (collector, config) = collector(vec![busy.clone(), busy]).await;
        let exporter = exporter(&config);
        // A full batch goes at once, with its retries.
        exporter.offer(finished(MAX_BATCH - 1));
        collector.wait_hits(1).await;
        let begun = Instant::now();
        exporter.flush(FIVE).await;
        assert!(begun.elapsed() < FIVE);
        assert_eq!(collector.hits(), 2);
        assert_eq!(
            *exporter.shared.loss.all.lock().unwrap(),
            [(MAX_BATCH as u64, "status 503".to_string())]
        );
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let (collector, config) =
            collector(vec![(307, vec![("location", "/elsewhere")], "")]).await;
        let exporter = exporter(&config);
        exporter.offer(finished(0));
        let lost = finish(exporter).await;
        assert_eq!(collector.hits(), 1);
        assert_eq!(lost, [(1, "status 307".to_string())]);
    }

    #[tokio::test]
    async fn no_collector_is_a_network_loss() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = to(format!("http://{}", listener.local_addr().unwrap()));
        drop(listener);
        let exporter = exporter(&config);
        exporter.offer(finished(0));
        exporter.flush(FIVE).await;
        assert_eq!(
            *exporter.shared.loss.all.lock().unwrap(),
            [(1, "network".to_string())]
        );
    }
}
