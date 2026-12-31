//! The trace of a request (R32): one number for everything it did, how many times it went to the
//! database, and, with `trace.endpoint`, its times in a tool that speaks OpenTelemetry. The guide
//! is `docs/TRACING.md`.
//!
//! - Every request, and every attempt of a job, has a [`Record`] in a task-local. The pools count
//!   their statements in it ([`record::watch`]).
//! - The lines of the log carry the number: `request{trace=..}` and `job{trace=..}`. A job keeps
//!   the number of whoever enqueued it, in `rwfw_jobs.trace`.
//! - Nothing leaves the process without `trace.endpoint`. What leaves has the route's pattern and
//!   the statements without their values, never a path, a parameter, an error's text, a user or an
//!   address: the path of a login link is a secret.

pub(crate) mod config;
mod otlp;
pub(crate) mod record;
mod text;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use sea_orm::DatabaseBackend;
use tracing::Instrument as _;

pub use config::TraceConfig;
pub(crate) use record::{Keep, OWN, Record};
pub use record::{Trace, current};

use crate::authz::Logged;
use crate::config::AppConfig;

/// From how many runs in one record a statement is a repeated one: the warning of `rwfw dev` and
/// `assert_no_repeated_queries`.
pub(crate) const REPEATED: u32 = 5;

/// How the process measures: read from the config at the boot, shared by every request and job.
pub(crate) struct Tracer {
    /// The tests read the statements of each answer.
    under_test: bool,
    /// The declared development: the warning of the repeated statements, and `Server-Timing`.
    development: bool,
    sample: f64,
    tenant: bool,
    exporter: Option<otlp::Exporter>,
    warned: Logged,
}

impl Tracer {
    pub(crate) fn start(config: &AppConfig, backend: DatabaseBackend) -> anyhow::Result<Self> {
        let trace = config.trace()?;
        let exporter = match &trace.endpoint {
            Some(_) => {
                if let Some(warning) = trace.warnings() {
                    tracing::warn!(target: "rwfw::trace", "{warning}");
                }
                let service = trace.service.clone().unwrap_or_else(crate::process::name);
                let system = match backend {
                    DatabaseBackend::Sqlite => "sqlite",
                    _ => "postgresql",
                };
                Some(otlp::Exporter::start(&trace, service, system)?)
            }
            None => None,
        };
        Ok(Self {
            under_test: config.is_test_harness(),
            development: config.is_development_declared() && !config.is_test_harness(),
            sample: trace.sample,
            tenant: trace.tenant,
            exporter,
            warned: Logged::default(),
        })
    }

    /// A record for a request (`parent` is `None`) or for the attempt of a job enqueued with
    /// `parent`. The sample is taken once, where the trace begins.
    fn record(&self, parent: Option<Trace>) -> Arc<Record> {
        let sampled =
            self.exporter.is_some() && parent.map_or_else(|| self.takes(), |parent| parent.sampled);
        let keep = Keep {
            groups: self.under_test || self.development,
            queries: sampled,
        };
        Arc::new(Record::new(parent, sampled, keep, self.tenant))
    }

    fn takes(&self) -> bool {
        // 53 random bits make every fraction an `f64` can say between 0 and 1.
        let bits = u64::from_be_bytes(record::random()) >> 11;
        (bits as f64) / ((1_u64 << 53) as f64) < self.sample
    }

    /// Warn once for each route of a statement that ran [`REPEATED`] times or more.
    fn warn_repeated(&self, record: &Record, what: &str) {
        for group in record.groups() {
            if group.count < REPEATED {
                break;
            }
            if self.warned.first(&format!("{what}\n{}", group.sql)) {
                tracing::warn!(
                    target: "rwfw::queries",
                    count = group.count,
                    ms = millis(group.elapsed),
                    "{what} ran the same statement {} times; one query with a join or an IN (..) \
                     does it once (docs/TRACING.md): {}",
                    group.count,
                    one_line(&group.sql)
                );
            }
        }
    }

    /// Send what is still waiting, for up to `limit`: the last step before the process ends.
    pub(crate) async fn flush(&self, limit: Duration) {
        if let Some(exporter) = &self.exporter {
            exporter.flush(limit).await;
        }
    }
}

/// The statements of an answer, for the asserts of the test harness.
#[cfg(feature = "testing")]
#[derive(Clone)]
pub(crate) struct Measured(pub(crate) Arc<Record>);

/// Ends the record of a request, also when the client left before the answer: the future is
/// dropped, and that request is one worth seeing.
struct Ending {
    tracer: Arc<Tracer>,
    record: Arc<Record>,
    method: Method,
    status: Option<StatusCode>,
}

impl Drop for Ending {
    fn drop(&mut self) {
        let sampled = self.record.ids().sampled;
        let exporter = self.tracer.exporter.as_ref().filter(|_| sampled);
        // An app that sends nothing pays for no text in production.
        if exporter.is_none() && !self.tracer.development {
            return;
        }
        let method = method_name(&self.method);
        let name = match self.record.route() {
            Some(route) => format!("{method} {route}"),
            None => method.to_string(),
        };
        if self.tracer.development {
            self.tracer.warn_repeated(&self.record, &name);
        }
        let Some(exporter) = exporter else {
            return;
        };
        let failed = self.status.is_none_or(|status| status.is_server_error());
        let mut attributes = vec![("http.request.method", otlp::Value::Text(method.to_string()))];
        if let Some(route) = self.record.route() {
            attributes.push(("http.route", otlp::Value::Text(route.to_string())));
        }
        match self.status {
            Some(status) => {
                attributes.push((
                    "http.response.status_code",
                    otlp::Value::Int(i64::from(status.as_u16())),
                ));
                if failed {
                    let code = status.as_str().to_string();
                    attributes.push(("error.type", otlp::Value::Text(code)));
                }
            }
            None => attributes.push(("error.type", otlp::Value::Text("cancelled".into()))),
        }
        exporter.offer(finished(
            &self.record,
            name,
            otlp::Kind::Server,
            failed,
            attributes,
        ));
    }
}

fn finished(
    record: &Record,
    name: String,
    kind: otlp::Kind,
    failed: bool,
    mut attributes: Vec<(&'static str, otlp::Value)>,
) -> otlp::Finished {
    let (count, elapsed) = record.total();
    attributes.push(("rwfw.db.queries", otlp::Value::Int(i64::from(count))));
    attributes.push(("rwfw.db.ms", otlp::Value::Float(millis(elapsed))));
    if let Some(tenant) = record.tenant() {
        attributes.push(("rwfw.tenant", otlp::Value::Text(tenant.to_string())));
    }
    otlp::Finished {
        ids: record.ids(),
        parent: record.parent(),
        name,
        kind,
        begun: record.begun(),
        elapsed: record.elapsed(),
        failed,
        attributes,
        queries: record.take_queries(),
    }
}

/// The outermost layer of every host: the record, and the span the log lines carry.
///
/// The span is at `ERROR` so that a level of `warn` keeps the number on the lines it lets through.
pub(crate) async fn layer(
    State(tracer): State<Arc<Tracer>>,
    request: Request,
    next: Next,
) -> Response {
    if is_skipped(request.uri().path()) {
        return next.run(request).await;
    }
    let record = tracer.record(None);
    let span = tracing::error_span!(
        target: "rwfw::request",
        "request",
        trace = %record.ids(),
        method = method_name(request.method()),
        route = tracing::field::Empty,
    );
    let mut ending = Ending {
        method: request.method().clone(),
        status: None,
        record: record.clone(),
        tracer,
    };
    // The end warns inside the span too, whatever way it comes.
    let work = async move {
        let mut response = record.clone().scope(next.run(request)).await;
        ending.status = Some(response.status());
        if ending.tracer.development {
            server_timing(&record, &mut response);
        }
        #[cfg(feature = "testing")]
        if ending.tracer.under_test {
            response.extensions_mut().insert(Measured(record));
        }
        response
    };
    work.instrument(span).await
}

/// Inside the routes, where the pattern is known.
pub(crate) async fn note_route(request: Request, next: Next) -> Response {
    if let Some(matched) = request.extensions().get::<MatchedPath>() {
        record::matched(matched.as_str());
    }
    next.run(request).await
}

/// `Server-Timing: db;dur=12.4;desc="8 queries"`: the browser shows it with the request.
fn server_timing(record: &Record, response: &mut Response) {
    let (count, elapsed) = record.total();
    let noun = if count == 1 { "query" } else { "queries" };
    let value = format!("db;dur={:.1};desc=\"{count} {noun}\"", millis(elapsed));
    if let Ok(value) = HeaderValue::from_str(&value) {
        response.headers_mut().append("server-timing", value);
    }
}

/// The attempt of a job, with the trace of its row: `parent` as the row has it.
pub(crate) struct Attempt {
    tracer: Arc<Tracer>,
    record: Arc<Record>,
}

impl Tracer {
    pub(crate) fn attempt(self: &Arc<Self>, parent: Option<&str>, tenant: &str) -> Attempt {
        let record = self.record(parent.and_then(Trace::parse));
        record.set_tenant(tenant);
        Attempt {
            tracer: self.clone(),
            record,
        }
    }
}

impl Attempt {
    pub(crate) fn id(&self) -> String {
        self.record.ids().id()
    }

    /// What the row of a job without a trace gets, so its next attempts follow this one.
    pub(crate) fn traceparent(&self) -> String {
        self.record.ids().traceparent()
    }

    /// Whether the job came with a trace.
    pub(crate) fn follows(&self) -> bool {
        self.record.parent().is_some()
    }

    /// Run the attempt, its row's transitions included: the next step of a chain is enqueued there.
    pub(crate) async fn scope<F: Future>(&self, future: F) -> F::Output {
        self.record.clone().scope(future).await
    }

    /// `outcome` is the attempt's end in a word, never the text of its error.
    pub(crate) fn end(
        self,
        name: &str,
        queue: &str,
        id: i64,
        attempt: i32,
        outcome: &'static str,
        failed: bool,
    ) {
        if self.tracer.development {
            self.tracer
                .warn_repeated(&self.record, &format!("job {name}"));
        }
        let Some(exporter) = self.tracer.exporter.as_ref() else {
            return;
        };
        if !self.record.ids().sampled {
            return;
        }
        let attributes = vec![
            ("rwfw.job.name", otlp::Value::Text(name.to_string())),
            ("rwfw.job.queue", otlp::Value::Text(queue.to_string())),
            ("rwfw.job.id", otlp::Value::Int(id)),
            ("rwfw.job.attempt", otlp::Value::Int(i64::from(attempt))),
            ("rwfw.job.outcome", otlp::Value::Text(outcome.to_string())),
        ];
        exporter.offer(finished(
            &self.record,
            format!("job {name}"),
            otlp::Kind::Consumer,
            failed,
            attributes,
        ));
    }
}

/// `future` with the record of the code that calls this: for a task of the framework's own that
/// does the work of a request or of a job.
pub(crate) fn carry<F: Future>(future: F) -> impl Future<Output = F::Output> {
    let record = record::here();
    async move {
        match record {
            Some(record) => record.scope(future).await,
            None => future.await,
        }
    }
}

/// Send the traces that wait, for up to `limit`. `rwfw_core::process::run` does it at the
/// shutdown; this is for a host that ends the process itself.
pub async fn flush(state: &crate::app::AppState, limit: Duration) {
    state.tracer.flush(limit).await;
}

/// What a job enqueued now keeps in its row.
pub(crate) fn for_row() -> Option<String> {
    current().map(|trace| trace.traceparent())
}

/// The static files, the health check and the live reload: nothing to trace.
fn is_skipped(path: &str) -> bool {
    matches!(path, "/health" | "/favicon.ico" | "/__rwfw/livereload")
        || ["/assets/", "/vendor/", "/__rwfw/assets/"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

/// A method of the standard, or `_OTHER`: the text of the others is the client's.
fn method_name(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::HEAD => "HEAD",
        Method::OPTIONS => "OPTIONS",
        Method::CONNECT => "CONNECT",
        Method::TRACE => "TRACE",
        _ => "_OTHER",
    }
}

fn millis(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.0
}

/// A statement on one line, for the log and for the message of an assert.
pub(crate) fn one_line(sql: &str) -> String {
    const MAX: usize = 300;
    let line = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trace_goes_to_the_row_and_back() {
        let record = Record::new(None, true, Keep::default(), false);
        let text = record.ids().traceparent();
        assert_eq!(text.len(), 55, "{text}");
        assert_eq!(Trace::parse(&text), Some(record.ids()));
        let child = Record::new(Trace::parse(&text), true, Keep::default(), false);
        assert_eq!(child.ids().id(), record.ids().id());
        assert_eq!(child.parent(), Some(record.ids().span));
        assert_ne!(child.ids().span, record.ids().span);
    }

    #[test]
    fn what_is_not_a_trace_of_ours_is_none() {
        let good = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        assert!(Trace::parse(good).is_some());
        for bad in [
            "",
            "00",
            "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "00-4bf92f3577b34da6a3ce929d0e0e473-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-02",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-x",
            "00-4bf92f3577b34da6a3ce929d0e0e473é-00f067aa0ba902b7-01",
        ] {
            assert_eq!(Trace::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_files_and_the_health_check_are_not_traced() {
        for path in [
            "/health",
            "/favicon.ico",
            "/assets/app.css",
            "/vendor/turbo.js",
            "/__rwfw/assets/stream.js",
            "/__rwfw/livereload",
        ] {
            assert!(is_skipped(path), "{path}");
        }
        for path in [
            "/",
            "/healthy",
            "/assets",
            "/__rwfw/stream",
            "/admin/queues",
        ] {
            assert!(!is_skipped(path), "{path}");
        }
    }

    #[test]
    fn a_method_of_the_clients_own_does_not_leave() {
        assert_eq!(method_name(&Method::GET), "GET");
        let odd = Method::from_bytes(b"SECRET").unwrap();
        assert_eq!(method_name(&odd), "_OTHER");
    }

    #[test]
    fn a_long_statement_is_cut_at_a_character() {
        // rwfw: raw sql: a text to cut, never executed.
        let sql = format!("SELECT  '{}'\n FROM t", "é".repeat(400));
        let line = one_line(&sql);
        assert!(line.starts_with("SELECT 'é"), "{line}");
        assert!(line.ends_with('…'), "{line}");
        assert_eq!(line.chars().count(), 301);
    }

    #[tokio::test]
    async fn the_record_follows_carry_and_not_a_plain_spawn() {
        let record = Arc::new(Record::new(None, false, Keep::default(), false));
        let id = record.ids().id();
        record
            .scope(async move {
                let carried = tokio::spawn(carry(async { current().map(|trace| trace.id()) }));
                assert_eq!(carried.await.unwrap(), Some(id));
                let plain = tokio::spawn(async { current() });
                assert_eq!(plain.await.unwrap(), None);
            })
            .await;
        assert_eq!(current(), None);
        assert_eq!(for_row(), None);
    }

    /// The record of a step runs once for each step of a job: it counts, and it is not the app
    /// repeating itself.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_statement_of_the_framework_counts_and_is_never_a_repeated_one() {
        use sea_orm::ConnectionTrait as _;

        let db = record::watch(sea_orm::Database::connect("sqlite::memory:").await.unwrap());
        let keep = Keep {
            groups: true,
            queries: true,
        };
        let record = Arc::new(Record::new(None, true, keep, false));
        let run = async {
            // rwfw: raw sql: two constants of the test.
            for sql in [format!("{OWN} SELECT 1"), "SELECT 2".to_string()] {
                for _ in 0..5 {
                    let sql = sea_orm::Statement::from_string(db.get_database_backend(), &sql);
                    db.query_one(sql).await.unwrap();
                }
            }
        };
        record.clone().scope(run).await;
        assert_eq!(record.total().0, 10);
        assert_eq!(record.take_queries().len(), 10);
        let groups = record.groups();
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert_eq!(groups[0].count, REPEATED);
    }

    /// `rwfw dev`: the header on each answer, and the warning once for each route and statement.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn in_development_the_count_is_in_the_header_and_a_repetition_warns() {
        use axum::body::Body;
        use axum::routing::get;
        use sea_orm::ConnectionTrait as _;
        use tower::ServiceExt as _;

        let db = record::watch(sea_orm::Database::connect("sqlite::memory:").await.unwrap());
        let tracer = Arc::new(Tracer {
            under_test: false,
            development: true,
            sample: 1.0,
            tenant: false,
            exporter: None,
            warned: Logged::default(),
        });
        let app = axum::Router::new()
            .route(
                "/list/{id}",
                get(move || async move {
                    for n in 0..5 {
                        // rwfw: raw sql: the test is of a value written in the text.
                        let sql = format!("SELECT {n} AS n");
                        let backend = db.get_database_backend();
                        db.query_one(sea_orm::Statement::from_string(backend, sql))
                            .await
                            .unwrap();
                    }
                }),
            )
            .layer(axum::middleware::from_fn(note_route))
            .layer(axum::middleware::from_fn_with_state(tracer.clone(), layer));
        let request = Request::get("/list/7").body(Body::empty()).unwrap();
        let answer = app.oneshot(request).await.unwrap();
        let timing = answer.headers()["server-timing"].to_str().unwrap();
        assert!(timing.starts_with("db;dur="), "{timing}");
        assert!(timing.ends_with(";desc=\"5 queries\""), "{timing}");
        // It is there already, under the pattern of the route and not its path.
        assert!(!tracer.warned.first("GET /list/{id}\nSELECT ? AS n"));
        assert!(tracer.warned.first("GET /list/7\nSELECT ? AS n"));
    }
}
