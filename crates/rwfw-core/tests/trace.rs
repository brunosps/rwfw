//! R32: the count of the queries, the trace that follows the jobs, and what leaves the process.
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use futures_util::StreamExt;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::jobs::{Batch, Chain, Enqueue, Failure, Job, JobContext, JobError};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{self, ScopedDb};
use rwfw_core::sql::sql;
use rwfw_core::testing::TestApp;
use rwfw_core::trace;
use rwfw_macros::job;
use sea_orm::{ConnectionTrait, Statement, StreamTrait, TransactionTrait};
use serde::{Deserialize, Serialize};
use serde_json::Value;

struct Shop;

#[async_trait::async_trait]
impl Module for Shop {
    fn name(&self) -> &str {
        "shop"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::new(
            "202612280001",
            "create_trace_tests",
            "CREATE TABLE trace_log (label TEXT NOT NULL, trace TEXT NOT NULL);
             CREATE TABLE trace_people (email TEXT PRIMARY KEY);",
        )]
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/queries/{count}", get(queries))
            .route("/way/{way}", get(way))
            .route("/literals", get(literals))
            .route("/spawned", get(spawned))
            .route("/none", get(|| async { "none" }))
            .route("/link/{token}", get(link))
            .route("/people/{email}", post(person))
            .route("/enqueue/{kind}", post(enqueue))
            .route("/trace", get(show_trace))
            .route("/boom", get(boom))
    }
}

async fn queries(
    State(state): State<AppState>,
    Path(count): Path<i64>,
) -> Result<String, AppError> {
    for n in 0..count {
        sql!("SELECT {n} AS n").one(&state.db).await?;
        // The others of a test run between two statements of this one.
        tokio::task::yield_now().await;
    }
    Ok(count.to_string())
}

/// One statement through one way to the database.
async fn way(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(way): Path<String>,
) -> Result<&'static str, AppError> {
    let statement = Statement::from_string(state.db.get_database_backend(), "SELECT 1 AS one");
    match way.as_str() {
        "sql" => {
            sql!("SELECT 1 AS one").one(&state.db).await?;
        }
        "sea" => {
            state.db.query_all(statement).await?;
        }
        "scoped" => {
            sql!("SELECT 1 AS one").one(&db).await?;
        }
        "transaction" => {
            let tx = state.db.begin().await?;
            sql!("SELECT 1 AS one").one(&tx).await?;
            tx.commit().await?;
        }
        "stream" => {
            let mut rows = state.db.stream(statement).await?;
            while let Some(row) = rows.next().await {
                row?;
            }
        }
        other => return Err(AppError::BadRequest(other.to_string())),
    }
    Ok("ok")
}

/// The same statement with its value in the text, in every form of the database's.
async fn literals(State(state): State<AppState>) -> Result<&'static str, AppError> {
    let backend = state.db.get_database_backend();
    let postgres = backend == sea_orm::DatabaseBackend::Postgres;
    for n in 0..6 {
        let text = if postgres {
            format!(
                "SELECT '{n}hunter2' AS a, E'{n}\\'hunter2' AS b, $${n}'hunter2$$ AS c, \
                 $x$hunter2$x$ AS d /* hunter2 */ -- hunter2"
            )
        } else {
            format!(
                "SELECT '{n}''hunter2' AS a, lower(\"hunter2\") AS b, \
                 1 IN (\"hunter2\") AS c /* hunter2 */ -- hunter2"
            )
        };
        state
            .db
            .query_all(Statement::from_string(backend, text))
            .await?;
    }
    Ok("ok")
}

async fn spawned(State(state): State<AppState>) -> Result<&'static str, AppError> {
    let db = state.db.clone();
    tokio::spawn(async move { sql!("SELECT 1 AS n").one(&db).await.map(|_| ()) })
        .await
        .map_err(|error| AppError::Internal(error.into()))??;
    Ok("ok")
}

/// As a login link: the path has a secret, and the statement gets it as a value.
async fn link(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<&'static str, AppError> {
    sql!("SELECT {token} AS token").one(&state.db).await?;
    Ok("in")
}

/// Twice, so the database's error names the value.
async fn person(
    State(state): State<AppState>,
    Path(email): Path<String>,
) -> Result<&'static str, AppError> {
    sql!("INSERT INTO trace_people (email) VALUES ({email})")
        .execute(&state.db)
        .await?;
    Ok("created")
}

async fn boom() -> Result<&'static str, AppError> {
    Err(AppError::Internal(anyhow::anyhow!("hunter2 in the error")))
}

async fn show_trace() -> String {
    trace::current()
        .map(|trace| trace.traceparent())
        .unwrap_or_default()
}

async fn enqueue(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(kind): Path<String>,
) -> Result<String, AppError> {
    let note = |label: &str| Note {
        label: label.to_string(),
        then: None,
    };
    match kind.as_str() {
        "one" => {
            state.jobs.enqueue_in(&db, note("one")).await?;
        }
        "nested" => {
            let job = Note {
                label: "outer".into(),
                then: Some("inner".into()),
            };
            state.jobs.enqueue_in(&db, job).await?;
        }
        "flaky" => {
            state.jobs.enqueue_in(&db, Flaky).await?;
        }
        "doomed" => {
            state.jobs.enqueue_in(&db, Doomed).await?;
        }
        "settled" => {
            state
                .jobs
                .enqueue_in(&db, Settled { key: "one".into() })
                .await?;
        }
        "chain" => {
            let chain = Chain::new().then(note("a")).then(note("b")).then(note("c"));
            state.jobs.chain_in(&db, chain).await?;
        }
        // Its first step expires while it waits, and the maintenance enqueues the `catch`.
        "expiring-chain" => {
            let first = Enqueue::new(note("never")).expire_after(Duration::from_secs(60));
            let chain = Chain::new().then(first).catch(note("catch"));
            state.jobs.chain_in(&db, chain).await?;
        }
        "expiring-batch" => {
            let member = Enqueue::new(note("never")).expire_after(Duration::from_secs(60));
            let batch = Batch::new("notes").add(member).finally(note("finally"));
            state.jobs.batch_in(&db, batch).await?;
        }
        "batch" => {
            let batch = Batch::new("notes")
                .add(note("m1"))
                .add(note("m2"))
                .then(note("then"));
            state.jobs.batch_in(&db, batch).await?;
        }
        other => return Err(AppError::BadRequest(other.to_string())),
    }
    Ok(trace::current().map(|trace| trace.id()).unwrap_or_default())
}

async fn log(ctx: &JobContext, label: &str) -> Result<(), JobError> {
    let label = label.to_string();
    let id = trace::current().map(|trace| trace.id()).unwrap_or_default();
    let blocking = ctx.spawn_blocking(|_| trace::current()).await;
    if blocking.map(|trace| trace.id()).unwrap_or_default() != id {
        return Err(JobError::msg("spawn_blocking lost the trace"));
    }
    sql!("INSERT INTO trace_log (label, trace) VALUES ({label}, {id})")
        .execute(ctx.db())
        .await?;
    Ok(())
}

/// Writes the trace it runs in, and enqueues another with `then`.
#[derive(Debug, Serialize, Deserialize)]
struct Note {
    label: String,
    then: Option<String>,
}

#[job(name = "test.note")]
impl Job for Note {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, &self.label).await?;
        if let Some(label) = self.then {
            let job = Note { label, then: None };
            ctx.state().jobs.enqueue_in(ctx.db(), job).await?;
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Flaky;

#[job(name = "test.flaky", attempts = 2, backoff = "10s")]
impl Job for Flaky {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        if ctx.attempt() == 1 {
            return Err(JobError::msg("hunter2 in the job's error"));
        }
        log(&ctx, "flaky").await
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Doomed;

#[job(name = "test.doomed")]
impl Job for Doomed {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::fatal(anyhow::anyhow!("never works")))
    }

    async fn on_dead(self, ctx: JobContext, _failure: Failure) -> Result<(), JobError> {
        log(&ctx, "on_dead").await
    }
}

/// The last request of a burst owns the job.
#[derive(Debug, Serialize, Deserialize)]
struct Settled {
    key: String,
}

#[job(name = "test.settled", debounce = "1m", key = "{key}")]
impl Job for Settled {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        log(&ctx, "settled").await
    }
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config)
        .module(Box::new(Shop))
        .host(
            "files.example.com",
            Router::new().route("/queries/{count}", get(queries)),
        )
        .build()
        .await
}

async fn build_with_tenant(config: AppConfig) -> anyhow::Result<Router> {
    let resolver = scope::from_header::<String>("x-tenant").check(async |_| Ok(true));
    RwfwApp::new(config)
        .module(Box::new(Shop))
        .scope(resolver)
        .build()
        .await
}

async fn migrate(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Shop)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn boot() -> TestApp {
    TestApp::boot(build, migrate).await
}

/// `(label, trace)` of each job that ran, in order.
async fn logged(app: &TestApp) -> Vec<(String, String)> {
    sql!("SELECT label, trace FROM trace_log")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| {
            (
                row.try_get("", "label").unwrap(),
                row.try_get("", "trace").unwrap(),
            )
        })
        .collect()
}

// --- the count -----------------------------------------------------------------------------

#[rwfw_macros::test(app = boot)]
async fn a_request_counts_its_own_queries(app: TestApp) {
    let none = app.get("/shop/none").await.assert_ok();
    let base = none.queries();
    let three = app.get("/shop/queries/3").await.assert_ok();
    assert_eq!(three.queries(), base + 3);
    let three = three.assert_queries_at_most(base + 3);
    let _ = three.assert_no_repeated_queries();
}

#[rwfw_macros::test(app = boot)]
async fn two_requests_at_once_do_not_mix(app: TestApp) {
    let base = app.get("/shop/none").await.queries();
    let (four, nine) = tokio::join!(app.get("/shop/queries/4"), app.get("/shop/queries/9"));
    assert_eq!(four.queries(), base + 4);
    assert_eq!(nine.queries(), base + 9);
}

#[rwfw_macros::test(app = boot)]
async fn every_way_to_the_database_counts(app: TestApp) {
    let base = app.get("/shop/none").await.queries();
    for way in ["sql", "sea", "transaction", "stream"] {
        let answer = app.get(&format!("/shop/way/{way}")).await.assert_ok();
        assert_eq!(answer.queries(), base + 1, "{way}");
    }
    // On Postgres the scope's transaction sets the tenant with a statement of its own.
    let own = u32::from(app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres);
    let answer = app.get("/shop/way/scoped").await.assert_ok();
    assert_eq!(answer.queries(), base + 1 + own);
}

#[rwfw_macros::test(app = boot)]
async fn a_task_the_app_spawned_is_nobodys(app: TestApp) {
    let base = app.get("/shop/none").await.queries();
    let spawned = app.get("/shop/spawned").await.assert_ok();
    assert_eq!(spawned.queries(), base);
}

#[rwfw_macros::test(app = boot)]
async fn a_router_of_another_host_counts_too(app: TestApp) {
    let answer = app
        .get("http://files.example.com/queries/2")
        .await
        .assert_ok();
    assert_eq!(answer.queries(), 2);
}

#[rwfw_macros::test(app = boot)]
#[should_panic(expected = "9 queries, more than 2")]
async fn the_failure_says_how_many(app: TestApp) {
    app.get("http://files.example.com/queries/9")
        .await
        .assert_queries_at_most(2);
}

#[rwfw_macros::test(app = boot)]
#[should_panic(expected = "the same statement ran 5 times")]
async fn five_equal_statements_are_repeated(app: TestApp) {
    app.get("/shop/queries/5")
        .await
        .assert_no_repeated_queries();
}

#[rwfw_macros::test(app = boot)]
#[should_panic(expected = "the same statement ran 6 times")]
async fn a_value_in_the_text_does_not_hide_the_repetition(app: TestApp) {
    app.get("/shop/literals").await.assert_no_repeated_queries();
}

#[rwfw_macros::test(app = boot)]
#[should_panic(expected = "are not measured")]
async fn the_health_check_is_not_measured(app: TestApp) {
    app.get("/health").await.queries();
}

// --- the trace -----------------------------------------------------------------------------

#[rwfw_macros::test(app = boot)]
async fn each_request_has_a_trace_and_ignores_the_one_it_gets(app: TestApp) {
    let theirs = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let first = app
        .get("/shop/trace")
        .header("traceparent", theirs)
        .await
        .text();
    let second = app.get("/shop/trace").await.text();
    assert_eq!(first.len(), 55, "{first}");
    assert!(!first.contains("4bf92f3577b34da6a3ce929d0e0e4736"));
    // Nothing is sent, so nothing is sampled.
    assert!(first.ends_with("-00"), "{first}");
    assert_ne!(first[..35], second[..35]);
}

#[rwfw_macros::test(app = boot)]
async fn the_jobs_keep_the_trace_of_the_request(app: TestApp) {
    app.freeze();
    for (kind, labels) in [
        ("one", vec!["one"]),
        ("nested", vec!["outer", "inner"]),
        ("flaky", vec!["flaky"]),
        ("doomed", vec!["on_dead"]),
        ("chain", vec!["a", "b", "c"]),
        ("batch", vec!["m1", "m2", "then"]),
    ] {
        let id = app
            .post(&format!("/shop/enqueue/{kind}"))
            .await
            .assert_ok()
            .text();
        assert_eq!(id.len(), 32, "{kind}: {id}");
        app.jobs().drain().await;
        // The second attempt of `flaky`.
        app.travel(chrono::Duration::minutes(1));
        app.jobs().drain().await;
        let logged = logged(&app).await;
        assert_eq!(
            logged
                .iter()
                .map(|(label, _)| label.as_str())
                .collect::<Vec<_>>(),
            labels,
            "{kind}"
        );
        for (label, trace) in &logged {
            assert_eq!(trace, &id, "{kind}: {label}");
        }
        sql!("DELETE FROM trace_log")
            .execute(app.db())
            .await
            .unwrap();
    }
}

#[rwfw_macros::test(app = boot)]
async fn what_the_maintenance_enqueues_keeps_the_trace(app: TestApp) {
    app.freeze();
    for (kind, label) in [("expiring-chain", "catch"), ("expiring-batch", "finally")] {
        let id = app
            .post(&format!("/shop/enqueue/{kind}"))
            .await
            .assert_ok()
            .text();
        app.travel(chrono::Duration::minutes(2));
        app.jobs().maintain().await;
        app.jobs().drain().await;
        assert_eq!(logged(&app).await, [(label.to_string(), id)], "{kind}");
        sql!("DELETE FROM trace_log")
            .execute(app.db())
            .await
            .unwrap();
    }
}

#[rwfw_macros::test(app = boot)]
async fn a_debounced_job_belongs_to_the_last_request(app: TestApp) {
    app.freeze();
    app.post("/shop/enqueue/settled").await.assert_ok();
    let last = app.post("/shop/enqueue/settled").await.assert_ok().text();
    app.travel(chrono::Duration::minutes(2));
    app.jobs().drain().await.assert_ran(1);
    assert_eq!(logged(&app).await, [("settled".to_string(), last)]);
}

#[rwfw_macros::test(app = boot)]
async fn a_job_without_a_trace_starts_one(app: TestApp) {
    // As a row of an older version, or one a command enqueued; and one with something else in it.
    for stored in [None, Some("not a trace".to_string())] {
        app.post("/shop/enqueue/one").await.assert_ok();
        sql!("UPDATE rwfw_jobs SET trace = {stored}")
            .execute(app.db())
            .await
            .unwrap();
        app.jobs().drain().await.assert_all_completed();
        let logged = logged(&app).await;
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0].1.len(), 32, "{logged:?}");
        sql!("DELETE FROM trace_log")
            .execute(app.db())
            .await
            .unwrap();
    }
}

/// As the scheduler does: no request, so the first attempt gives the row its trace.
#[rwfw_macros::test(app = boot)]
async fn the_attempts_of_a_job_without_a_trace_share_one(app: TestApp) {
    app.freeze();
    app.state().jobs.enqueue_in(app.db(), Flaky).await.unwrap();
    app.jobs().drain().await;
    let row = sql!("SELECT trace FROM rwfw_jobs WHERE name = 'test.flaky'")
        .one(app.db())
        .await
        .unwrap();
    let kept: String = row.try_get("", "trace").unwrap();
    app.travel(chrono::Duration::minutes(1));
    app.jobs().drain().await;
    assert_eq!(
        logged(&app).await,
        [("flaky".to_string(), kept[3..35].to_string())]
    );
    app.state().jobs.enqueue_in(app.db(), Doomed).await.unwrap();
    app.jobs().drain().await;
    let row = sql!("SELECT trace FROM rwfw_jobs WHERE name = 'test.doomed'")
        .one(app.db())
        .await
        .unwrap();
    let kept: String = row.try_get("", "trace").unwrap();
    assert!(
        logged(&app)
            .await
            .contains(&("on_dead".to_string(), kept[3..35].to_string()))
    );
}

// --- what leaves ---------------------------------------------------------------------------

/// A collector on a free port: every body it got.
#[derive(Clone, Default)]
struct Collector(Arc<Mutex<Vec<Value>>>);

impl Collector {
    async fn start() -> (Self, String) {
        let collector = Self::default();
        let router = Router::new()
            .route(
                "/v1/traces",
                post(
                    |State(collector): State<Collector>, body: axum::Json<Value>| async move {
                        collector.0.lock().unwrap().push(body.0);
                        axum::Json(serde_json::json!({}))
                    },
                ),
            )
            .with_state(collector.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (collector, url)
    }

    fn text(&self) -> String {
        serde_json::to_string(&*self.0.lock().unwrap()).unwrap()
    }

    fn spans(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|body| body["resourceSpans"].as_array().unwrap().clone())
            .flat_map(|resource| resource["scopeSpans"].as_array().unwrap().clone())
            .flat_map(|scope| scope["spans"].as_array().unwrap().clone())
            .collect()
    }

    /// The span `name`, waited for.
    async fn span(&self, name: &str) -> Value {
        for _ in 0..200 {
            if let Some(span) = self.spans().into_iter().find(|span| span["name"] == name) {
                return span;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no span `{name}` in {}", self.text());
    }
}

fn attribute<'a>(span: &'a Value, key: &str) -> &'a Value {
    span["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|attribute| attribute["key"] == key)
        .map_or(&Value::Null, |attribute| &attribute["value"])
}

#[rwfw_macros::test]
async fn a_request_its_queries_and_its_job_are_one_trace() {
    let (collector, url) = Collector::start().await;
    let app = TestApp::builder()
        .config("trace.endpoint", url.as_str())
        .config("trace.service", "trace-tests")
        .boot(build, migrate)
        .await;
    let id = app.post("/shop/enqueue/one").await.assert_ok().text();
    app.jobs().drain().await.assert_all_completed();
    let request = collector.span("POST /shop/enqueue/{kind}").await;
    let job = collector.span("job test.note").await;
    assert_eq!(request["traceId"], id.as_str());
    assert_eq!(request["kind"], 2);
    assert_eq!(
        attribute(&request, "http.response.status_code")["intValue"],
        "200"
    );
    assert_eq!(job["traceId"], id.as_str());
    assert_eq!(job["parentSpanId"], request["spanId"]);
    assert_eq!(
        attribute(&job, "rwfw.job.outcome")["stringValue"],
        "completed"
    );
    let inserted = collector
        .spans()
        .into_iter()
        .find(|span| {
            span["parentSpanId"] == request["spanId"]
                && attribute(span, "db.query.text")["stringValue"]
                    .as_str()
                    .is_some_and(|text| text.contains("INSERT INTO") && text.contains("rwfw_jobs"))
        })
        .expect("the insert of the job, under the request");
    assert_eq!(inserted["kind"], 3);
    assert!(collector.text().contains("trace-tests"));
    // A job without steps (R29) touches its row once in its attempt, to complete.
    let on_its_row: Vec<String> = collector
        .spans()
        .into_iter()
        .filter(|span| span["parentSpanId"] == job["spanId"])
        .filter_map(|span| {
            let text = attribute(&span, "db.query.text")["stringValue"].as_str()?;
            text.contains("rwfw_jobs").then(|| text.to_string())
        })
        .collect();
    assert_eq!(on_its_row.len(), 1, "{on_its_row:?}");
    assert!(
        on_its_row[0].contains("SET state = ?, finished_at"),
        "{on_its_row:?}"
    );
}

#[rwfw_macros::test]
async fn no_secret_leaves_the_process() {
    let (collector, url) = Collector::start().await;
    let app = TestApp::builder()
        .config("trace.endpoint", url.as_str())
        .boot(build, migrate)
        .await;
    app.get("/shop/link/hunter2?next=hunter2").await.assert_ok();
    app.get("/shop/hunter2").await.assert_not_found();
    app.get("/shop/boom").await.assert_status(500);
    app.get("/shop/literals").await.assert_ok();
    let ana = "/shop/people/hunter2@example.com";
    app.post(ana).await.assert_ok();
    let again = app.post(ana).await;
    assert!(!again.status().is_success());
    app.post("/shop/enqueue/flaky").await.assert_ok();
    app.jobs().drain().await;
    // The last thing offered: what came before it is there too.
    app.get("/shop/none").await.assert_ok();
    collector.span("GET /shop/none").await;
    let sent = collector.text();
    assert!(sent.contains("/shop/link/{token}"), "{sent}");
    assert!(sent.contains("job test.flaky"), "{sent}");
    assert!(!sent.contains("hunter2"), "{sent}");
    let failed = collector.span("job test.flaky").await;
    assert_eq!(failed["status"], serde_json::json!({ "code": 2 }));
    let boom = collector.span("GET /shop/boom").await;
    assert_eq!(boom["status"], serde_json::json!({ "code": 2 }));
}

#[rwfw_macros::test]
async fn the_tenant_leaves_only_when_the_app_says_so() {
    for on in [false, true] {
        let (collector, url) = Collector::start().await;
        let app = TestApp::builder()
            .config("trace.endpoint", url.as_str())
            .config("trace.tenant", on)
            .boot(build_with_tenant, migrate)
            .await;
        app.post("/shop/enqueue/one")
            .header("x-tenant", "acme-corp")
            .await
            .assert_ok();
        app.jobs().drain().await.assert_all_completed();
        let request = collector.span("POST /shop/enqueue/{kind}").await;
        let job = collector.span("job test.note").await;
        for span in [&request, &job] {
            let tenant = attribute(span, "rwfw.tenant");
            if on {
                assert_eq!(tenant["stringValue"], "acme-corp");
            } else {
                assert_eq!(tenant, &Value::Null);
            }
        }
        assert_eq!(collector.text().contains("acme-corp"), on);
    }
}

/// The second app sends after the first one had its time: what it sent would be there too.
#[rwfw_macros::test]
async fn a_sample_of_zero_sends_nothing_and_the_job_follows() {
    let (collector, url) = Collector::start().await;
    for (sample, service) in [(0.0, "quiet"), (1.0, "loud")] {
        let app = TestApp::builder()
            .config("trace.endpoint", url.as_str())
            .config("trace.service", service)
            .config("trace.sample", sample)
            .boot(build, migrate)
            .await;
        app.post("/shop/enqueue/one").await.assert_ok();
        app.jobs().drain().await.assert_all_completed();
        rwfw_core::trace::flush(app.state(), Duration::from_secs(5)).await;
    }
    collector.span("job test.note").await;
    let sent = collector.text();
    assert!(sent.contains("loud"), "{sent}");
    assert!(!sent.contains("quiet"), "{sent}");
}

#[rwfw_macros::test]
async fn a_section_that_does_not_read_stops_the_boot() {
    for (key, value) in [("trace.endpoint", "ftp://collector"), ("trace.sample", "2")] {
        let Err(error) = TestApp::builder()
            .config(key, value)
            .try_boot(build, migrate)
            .await
        else {
            panic!("{key} = {value} booted");
        };
        let error = format!("{error:#}");
        assert!(error.contains(key.trim_start_matches("trace.")), "{error}");
    }
}
