//! What one request, or one attempt of a job, did: its ids, its queries and what it froze.
//!
//! The record travels in a task-local. A `tokio::spawn` of the app has none, so its queries are
//! nobody's (`docs/TRACING.md`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use sea_orm::DatabaseConnection;

/// How many queries of one record go out one by one; the total counts them all.
const MAX_QUERIES: usize = 200;
/// The most bytes kept of each of them: a bulk insert has hundreds of thousands.
const MAX_SQL: usize = 8 * 1024;
/// How many different statements the tests and `rwfw dev` keep apart.
const MAX_GROUPS: usize = 2_000;

tokio::task_local! {
    static CURRENT: Arc<Record>;
}

/// The number of the request (or of the job's attempt) that is running, in the W3C form. The
/// lines of the log carry [`id`](Self::id), and the jobs a request enqueues keep it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Trace {
    pub(crate) trace: [u8; 16],
    pub(crate) span: [u8; 8],
    pub(crate) sampled: bool,
}

/// The [`Trace`] of what is running: `None` outside a request and a job, in a task the app
/// spawned, and in `/health` and the static files, which are not traced.
///
/// ```ignore
/// let mut call = client.post(url);
/// if let Some(trace) = rwfw_core::trace::current() {
///     call = call.header("traceparent", trace.traceparent());
/// }
/// ```
pub fn current() -> Option<Trace> {
    CURRENT.try_with(|record| record.ids).ok()
}

impl Trace {
    /// 32 hexadecimal digits: what the log shows as `trace`.
    pub fn id(&self) -> String {
        hex(&self.trace)
    }

    /// The `traceparent` header of a call to another service.
    pub fn traceparent(&self) -> String {
        let flags = if self.sampled { "01" } else { "00" };
        format!("00-{}-{}-{flags}", hex(&self.trace), hex(&self.span))
    }

    /// The trace a job's row carries: `None` when it is not one of ours.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('-');
        let (version, trace, span, flags) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if version != "00" || parts.next().is_some() {
            return None;
        }
        let sampled = match flags {
            "00" => false,
            "01" => true,
            _ => return None,
        };
        let ids = Self {
            trace: unhex(trace)?,
            span: unhex(span)?,
            sampled,
        };
        (ids.trace != [0; 16] && ids.span != [0; 8]).then_some(ids)
    }
}

impl std::fmt::Display for Trace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.id())
    }
}

impl std::fmt::Debug for Trace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Trace({})", self.traceparent())
    }
}

/// Lower-case hexadecimal, as the W3C form and OTLP's JSON want it.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 15)] as char);
    }
    out
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digits = text.as_bytes();
    if digits.len() != N * 2 {
        return None;
    }
    let value = |digit: u8| match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    };
    let mut out = [0; N];
    for (byte, pair) in out.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = (value(pair[0])? << 4) | value(pair[1])?;
    }
    Some(out)
}

/// Random bytes, never all zero, which is "no id" in the W3C form.
pub(crate) fn random<const N: usize>() -> [u8; N] {
    use ring::rand::SecureRandom as _;
    let mut out = [0; N];
    if ring::rand::SystemRandom::new().fill(&mut out).is_err() {
        // The system has no randomness to give: an id is not a secret, so v4's will do.
        for (byte, random) in out.iter_mut().zip(uuid::Uuid::new_v4().into_bytes()) {
            *byte = random;
        }
    }
    if out == [0; N] {
        out[N - 1] = 1;
    }
    out
}

/// What a record keeps of each query, besides the total.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Keep {
    /// How often each statement ran: the tests and `rwfw dev`.
    pub groups: bool,
    /// Each query with its time, up to [`MAX_QUERIES`]: a sampled record of an app that sends.
    pub queries: bool,
}

/// One query of a record. `sql` is the statement as the app wrote it: whoever shows it outside the
/// process cleans it first ([`super::text::clean`]).
#[derive(Clone, Debug)]
pub(crate) struct Query {
    pub sql: String,
    pub begun: SystemTime,
    pub elapsed: Duration,
    pub failed: bool,
}

/// A statement of a record, and how often it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    pub sql: String,
    pub count: u32,
    pub elapsed: Duration,
}

#[derive(Default)]
struct Kept {
    groups: HashMap<String, (u32, Duration)>,
    queries: Vec<Query>,
}

pub(crate) struct Record {
    ids: Trace,
    /// The span that made this one: the request, for a job it enqueued.
    parent: Option<[u8; 8]>,
    begun: SystemTime,
    started: Instant,
    keep: Keep,
    total: AtomicU32,
    nanos: AtomicU64,
    kept: Mutex<Kept>,
    /// The pattern of the route, once the router matched one.
    route: OnceLock<String>,
    /// The tenant, kept only with `trace.tenant: true`.
    tenant: OnceLock<String>,
    keeps_tenant: bool,
    /// The app's features as the record first read them (R31).
    features: OnceLock<Arc<crate::features::Values>>,
}

impl Record {
    /// A record with a trace of its own, or one step of the trace `parent`.
    pub(crate) fn new(parent: Option<Trace>, sampled: bool, keep: Keep, tenant: bool) -> Self {
        Self {
            ids: Trace {
                trace: parent.map_or_else(random, |parent| parent.trace),
                span: random(),
                sampled,
            },
            parent: parent.map(|parent| parent.span),
            begun: SystemTime::now(),
            started: Instant::now(),
            keep,
            total: AtomicU32::new(0),
            nanos: AtomicU64::new(0),
            kept: Mutex::default(),
            route: OnceLock::new(),
            tenant: OnceLock::new(),
            keeps_tenant: tenant,
            features: OnceLock::new(),
        }
    }

    /// Run `future` with this record as the current one.
    pub(crate) async fn scope<F: Future>(self: Arc<Self>, future: F) -> F::Output {
        CURRENT.scope(self, future).await
    }

    pub(crate) fn ids(&self) -> Trace {
        self.ids
    }

    pub(crate) fn parent(&self) -> Option<[u8; 8]> {
        self.parent
    }

    pub(crate) fn begun(&self) -> SystemTime {
        self.begun
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// How many queries, and the time they took.
    pub(crate) fn total(&self) -> (u32, Duration) {
        (
            self.total.load(Ordering::Relaxed),
            Duration::from_nanos(self.nanos.load(Ordering::Relaxed)),
        )
    }

    /// The statements, the most run first; empty unless the record keeps them. A value written in
    /// the text does not make another statement.
    pub(crate) fn groups(&self) -> Vec<Group> {
        let mut shapes: HashMap<String, (u32, Duration)> = HashMap::new();
        for (sql, (count, elapsed)) in &self.kept().groups {
            let shape = super::text::shape(sql).unwrap_or_else(|| sql.clone());
            let shape = shapes.entry(shape).or_default();
            shape.0 += count;
            shape.1 += *elapsed;
        }
        let mut groups: Vec<Group> = shapes
            .into_iter()
            .map(|(sql, (count, elapsed))| Group {
                sql,
                count,
                elapsed,
            })
            .collect();
        groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.sql.cmp(&b.sql)));
        groups
    }

    /// Take the queries kept one by one.
    pub(crate) fn take_queries(&self) -> Vec<Query> {
        std::mem::take(&mut self.kept().queries)
    }

    pub(crate) fn route(&self) -> Option<&str> {
        self.route.get().map(String::as_str)
    }

    pub(crate) fn tenant(&self) -> Option<&str> {
        self.tenant.get().map(String::as_str)
    }

    pub(crate) fn set_tenant(&self, tenant: &str) {
        if self.keeps_tenant && !tenant.is_empty() {
            let _ = self.tenant.set(tenant.to_string());
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn count(&self, info: &sea_orm::metric::Info<'_>) {
        self.total.fetch_add(1, Ordering::Relaxed);
        let nanos = u64::try_from(info.elapsed.as_nanos()).unwrap_or(u64::MAX);
        self.nanos.fetch_add(nanos, Ordering::Relaxed);
        if self.keep == Keep::default() {
            return;
        }
        let sql = &info.statement.sql;
        let mut kept = self.kept();
        if self.keep.groups && !sql.starts_with(OWN) {
            if let Some((count, elapsed)) = kept.groups.get_mut(sql) {
                *count += 1;
                *elapsed += info.elapsed;
            } else if kept.groups.len() < MAX_GROUPS {
                kept.groups.insert(sql.clone(), (1, info.elapsed));
            }
        }
        if self.keep.queries && kept.queries.len() < MAX_QUERIES {
            let now = SystemTime::now();
            kept.queries.push(Query {
                sql: head(sql).to_string(),
                begun: now.checked_sub(info.elapsed).unwrap_or(now),
                elapsed: info.elapsed,
                failed: info.failed,
            });
        }
    }
}

/// How a statement of the framework begins when the app's code sets how often it runs, as the
/// record of a job's step does: it counts, and is never a repeated one.
pub(crate) const OWN: &str = "/* rwfw */";

/// The start of a statement, up to [`MAX_SQL`]. The cleaning copes with one cut anywhere.
fn head(sql: &str) -> &str {
    if sql.len() <= MAX_SQL {
        return sql;
    }
    let mut end = MAX_SQL;
    while !sql.is_char_boundary(end) {
        end -= 1;
    }
    &sql[..end]
}

/// Run `f`, which blocks its thread, with `record` as the current one.
pub(crate) fn sync_scope<R>(record: Option<Arc<Record>>, f: impl FnOnce() -> R) -> R {
    match record {
        Some(record) => CURRENT.sync_scope(record, f),
        None => f(),
    }
}

/// Count the queries of `db`, and of every clone made after this, in the record that runs them.
/// Every pool that carries the app's work goes through here when it opens.
pub(crate) fn watch(mut db: DatabaseConnection) -> DatabaseConnection {
    db.set_metric_callback(|info| {
        let _ = CURRENT.try_with(|record| record.count(info));
    });
    db
}

/// The record of the code that calls this.
pub(crate) fn here() -> Option<Arc<Record>> {
    CURRENT.try_with(Clone::clone).ok()
}

/// The router matched `pattern`: the record's route, and the `route` of the request's span.
pub(crate) fn matched(pattern: &str) {
    let first = CURRENT
        .try_with(|record| record.route.set(pattern.to_string()).is_ok())
        .unwrap_or(false);
    if first {
        // No layer between the outermost one and the routes opens a span of its own.
        tracing::Span::current().record("route", pattern);
    }
}

/// The scope of the request is known.
pub(crate) fn tenant(tenant: Option<&str>) {
    if let Some(tenant) = tenant {
        let _ = CURRENT.try_with(|record| record.set_tenant(tenant));
    }
}

/// The app's features, the same for the whole record: `live` at the first reading. Outside a
/// record, `live` each time.
pub(crate) fn frozen_features(
    live: impl Fn() -> Arc<crate::features::Values>,
) -> Arc<crate::features::Values> {
    CURRENT
        .try_with(|record| record.features.get_or_init(&live).clone())
        .unwrap_or_else(|_| live())
}
