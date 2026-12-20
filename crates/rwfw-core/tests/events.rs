//! R24: events dispatched with `state.dispatch`, and the listeners of the transaction. SQLite by
//! default; Postgres with `RWFW_TEST_DATABASE_URL`.
//!
//! This binary is its own `[[test]]`: every `broadcast` linked into it must name a channel the
//! app declares.

use std::sync::Mutex;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::events::{Event, EventContext, EventError};
use rwfw_core::jobs::{JobContext, JobError, QueueError};
use rwfw_core::listener;
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{Scope, ScopedDb};
use rwfw_core::sql::sql;
use rwfw_core::streams::{Channels, rules};
use rwfw_core::testing::TestApp;
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};

struct Evt;

#[async_trait::async_trait]
impl Module for Evt {
    fn name(&self) -> &str {
        "evt"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::with_sqlite(
                "202612200101",
                "create_event_log",
                "CREATE TABLE event_log (id BIGSERIAL PRIMARY KEY, label TEXT NOT NULL)",
                "CREATE TABLE event_log (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL)",
            ),
            Migration::with_sqlite(
                "202612200102",
                "create_event_unique",
                "CREATE TABLE event_unique (k TEXT PRIMARY KEY)",
                "CREATE TABLE event_unique (k TEXT PRIMARY KEY)",
            ),
        ]
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/ordered/{id}", post(ordered))
            .route("/failing/{id}", post(failing))
            .route("/swallowed/{id}", post(swallowed))
            .route("/late-error/{id}", post(late_error))
            .route("/rolled-back/{id}", post(rolled_back))
    }

    fn channels(&self, c: &mut Channels) {
        c.channel("test.things", rules::anyone);
        c.channel("test.things.{id}", rules::anyone);
    }
}

// --- the events and their listeners -----------------------------------------------------------

async fn log(ctx: &EventContext<'_>, label: &str) -> Result<(), AppError> {
    sql!("INSERT INTO event_log (label) VALUES ({label})")
        .execute(ctx.db())
        .await?;
    Ok(())
}

/// Two listeners, named so their order is not the order they are written in.
#[derive(Event)]
#[event(broadcast = "test.things.{id}", id = id)]
struct Ordered {
    id: i64,
}

#[listener(name = "test.b_second")]
async fn b_second(_event: &Ordered, ctx: &EventContext<'_>) -> Result<(), AppError> {
    log(ctx, "b_second").await
}

#[listener(name = "test.a_first")]
async fn a_first(_event: &Ordered, ctx: &EventContext<'_>) -> Result<(), AppError> {
    log(ctx, "a_first").await
}

/// The first listener writes, the second says no.
#[derive(Event)]
#[event(broadcast = "test.things.{id}", id = id)]
struct Failing {
    id: i64,
}

#[listener(name = "test.a_writes")]
async fn a_writes(_event: &Failing, ctx: &EventContext<'_>) -> Result<(), AppError> {
    log(ctx, "a_writes").await
}

#[listener(name = "test.b_fails")]
async fn b_fails(_event: &Failing, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Err(AppError::Forbidden("no".into()))
}

/// One listener that writes, and a message.
#[derive(Event)]
#[event(broadcast = "test.things.{id}", id = id)]
struct Plain {
    id: i64,
}

#[listener(name = "test.writes")]
async fn writes(_event: &Plain, ctx: &EventContext<'_>) -> Result<(), AppError> {
    log(ctx, "listener").await
}

/// Its listener swallows an SQL error.
#[derive(Event)]
struct Swallows;

#[listener(name = "test.swallows")]
async fn swallows(_event: &Swallows, ctx: &EventContext<'_>) -> Result<(), AppError> {
    sql!("INSERT INTO event_unique (k) VALUES ('k')")
        .execute(ctx.db())
        .await?;
    let _ = sql!("INSERT INTO event_unique (k) VALUES ('k')")
        .execute(ctx.db())
        .await;
    Ok(())
}

/// Dispatches itself, and keeps the depth at which the dispatch refused.
#[derive(Event)]
struct Loops;

static REFUSED_AT: Mutex<Vec<usize>> = Mutex::new(Vec::new());

#[listener(name = "test.loops")]
async fn loops(_event: &Loops, ctx: &EventContext<'_>) -> Result<(), AppError> {
    match ctx.dispatch(Loops).await {
        Err(EventError::Depth { chain }) => {
            REFUSED_AT.lock().unwrap().push(chain.len());
            Ok(())
        }
        Err(other) => Err(other.into()),
        Ok(()) => Ok(()),
    }
}

/// Dispatches itself and lets the error through.
#[derive(Event)]
struct LoopsOut;

#[listener(name = "test.loops_out")]
async fn loops_out(_event: &LoopsOut, ctx: &EventContext<'_>) -> Result<(), AppError> {
    ctx.dispatch(LoopsOut).await?;
    Ok(())
}

/// The outer event of the nested cases: it broadcasts on `test.things`.
#[derive(Event)]
#[event(broadcast = "test.things")]
struct Outer {
    id: i64,
}

/// The listener of `Outer` dispatches `Inner`, which broadcasts on `test.things.{id}` and whose
/// listener writes.
#[derive(Event)]
#[event(broadcast = "test.things.{id}", id = id)]
struct Inner {
    id: i64,
}

#[listener(name = "test.outer_dispatches_inner")]
async fn outer_dispatches_inner(event: &Outer, ctx: &EventContext<'_>) -> Result<(), AppError> {
    ctx.dispatch(Inner { id: event.id }).await?;
    Ok(())
}

#[listener(name = "test.inner_writes")]
async fn inner_writes(_event: &Inner, ctx: &EventContext<'_>) -> Result<(), AppError> {
    log(ctx, "inner").await
}

/// The second scenario: `Middle`'s listener dispatches `Deep` (which broadcasts) and fails, and
/// `Top`'s listener swallows that.
#[derive(Event)]
#[event(broadcast = "test.things")]
struct Top;

#[derive(Event)]
struct Middle;

#[derive(Event)]
#[event(broadcast = "test.things.{id}", id = id)]
struct Deep {
    id: i64,
}

#[listener(name = "test.top_swallows_middle")]
async fn top_swallows_middle(_event: &Top, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let failed = ctx.dispatch(Middle).await;
    assert!(failed.is_err(), "the middle listener fails");
    Ok(())
}

#[listener(name = "test.middle_dispatches_deep_and_fails")]
async fn middle_dispatches_deep_and_fails(
    _event: &Middle,
    ctx: &EventContext<'_>,
) -> Result<(), AppError> {
    ctx.dispatch(Deep { id: 77 }).await?;
    Err(AppError::Forbidden("no".into()))
}

/// Writes the tenant its listener sees.
#[derive(Event)]
struct Who;

#[listener(name = "test.who")]
async fn who(_event: &Who, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let label = match ctx.scope() {
        Some(scope) => format!("scope:{}", scope.tenant_id().unwrap_or("-")),
        None => "none".to_string(),
    };
    log(ctx, &label).await
}

// --- the queued listeners ---------------------------------------------------------------------

/// A queued listener that writes what it got, and the tenant of the job's scope.
#[derive(Event, Serialize, Deserialize)]
struct Shipped {
    id: i64,
    note: String,
}

#[listener(queued, name = "test.queued")]
async fn queued(event: Shipped, ctx: JobContext) -> Result<(), JobError> {
    let tenant = ctx.scope().tenant_id().unwrap_or("-").to_string();
    let label = format!("queued:{}:{}:{tenant}", event.id, event.note);
    sql!("INSERT INTO event_log (label) VALUES ({label})")
        .execute(ctx.db())
        .await?;
    Ok(())
}

/// A listener of the transaction that fails, and one in the queue.
#[derive(Event, Serialize, Deserialize)]
struct Ordering;

#[listener(name = "test.ordering_fails")]
async fn ordering_fails(_event: &Ordering, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Err(AppError::Forbidden("no".into()))
}

#[listener(queued, name = "test.ordering_queued")]
async fn ordering_queued(_event: Ordering, _ctx: JobContext) -> Result<(), JobError> {
    Ok(())
}

/// A queued listener that dispatches its own event again, through the job's connection.
#[derive(Event, Serialize, Deserialize)]
struct Echo;

#[listener(queued, name = "test.echo", attempts = 1)]
async fn echo(_event: Echo, ctx: JobContext) -> Result<(), JobError> {
    ctx.state().dispatch(ctx.db(), Echo).await?;
    Ok(())
}

/// An event over `jobs.max_args_bytes`, with a queued listener and one of the transaction.
#[derive(Event, Serialize, Deserialize)]
struct Big {
    blob: String,
}

#[listener(name = "test.big_writes")]
async fn big_writes(_event: &Big, ctx: &EventContext<'_>) -> Result<(), AppError> {
    log(ctx, "big").await
}

#[listener(queued, name = "test.big_queued")]
async fn big_queued(_event: Big, _ctx: JobContext) -> Result<(), JobError> {
    Ok(())
}

fn never(_config: &AppConfig) -> bool {
    false
}

/// A queued listener that is off.
#[derive(Event, Serialize, Deserialize)]
struct Off;

#[listener(queued, name = "test.off", when = never)]
async fn off(_event: Off, _ctx: JobContext) -> Result<(), JobError> {
    Ok(())
}

// --- the routes -------------------------------------------------------------------------------

async fn ordered(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    state.dispatch(&db, Ordered { id }).await?;
    Ok(StatusCode::CREATED)
}

async fn failing(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    state.dispatch(&db, Failing { id }).await?;
    Ok(StatusCode::CREATED)
}

/// Writes, then dispatches an event whose listeners fail, and swallows the error.
async fn swallowed(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    let label = "handler";
    sql!("INSERT INTO event_log (label) VALUES ({label})")
        .execute(&db)
        .await?;
    let _ = state.dispatch(&db, Failing { id }).await;
    Ok(StatusCode::CREATED)
}

/// Writes, dispatches fine, and fails afterwards.
async fn late_error(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    let label = "handler";
    sql!("INSERT INTO event_log (label) VALUES ({label})")
        .execute(&db)
        .await?;
    state.dispatch(&db, Plain { id }).await?;
    Err(AppError::BadRequest("too late".into()))
}

/// Dispatches, rolls the request's transaction back in the middle, and answers 201.
async fn rolled_back(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    state.dispatch(&db, Plain { id }).await?;
    db.rollback().await?;
    Ok(StatusCode::CREATED)
}

// --- the app ----------------------------------------------------------------------------------

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Evt)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Evt)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::builder().boot(build_router, run_migrations).await
}

fn on_postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres
}

async fn labels(app: &TestApp) -> Vec<String> {
    sql!("SELECT label FROM event_log ORDER BY id")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("", "label").unwrap())
        .collect()
}

async fn log_in(db: &impl ConnectionTrait, label: &str) {
    sql!("INSERT INTO event_log (label) VALUES ({label})")
        .execute(db)
        .await
        .unwrap();
}

// --- the cases --------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_listeners_run_in_the_order_of_their_names_and_the_message_goes_after(app: TestApp) {
    let bus = app.bus().await;
    app.post("/evt/ordered/5").await.assert_status(201);
    assert_eq!(labels(&app).await, ["a_first", "b_second"]);
    let message = bus.wait_for("test.things.5").await;
    assert_eq!(message.id(), "5");
}

#[rwfw_macros::test(app = app)]
async fn a_failing_listener_undoes_the_one_before_it(app: TestApp) {
    let bus = app.bus().await;
    app.post("/evt/failing/5").await.assert_forbidden();
    assert!(labels(&app).await.is_empty());
    bus.settle().await;
    bus.assert_not_delivered("test.things.5");
}

#[rwfw_macros::test(app = app)]
async fn a_handler_that_swallows_the_error_keeps_its_own_write(app: TestApp) {
    let bus = app.bus().await;
    app.post("/evt/swallowed/5").await.assert_status(201);
    assert_eq!(labels(&app).await, ["handler"]);
    bus.settle().await;
    bus.assert_not_delivered("test.things.5");
}

#[rwfw_macros::test(app = app)]
async fn an_error_after_a_good_dispatch_undoes_everything_on_postgres(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let bus = app.bus().await;
    app.post("/evt/late-error/5").await.assert_status(400);
    assert!(labels(&app).await.is_empty());
    bus.settle().await;
    bus.assert_not_delivered("test.things.5");
}

#[rwfw_macros::test(app = app)]
async fn a_transaction_of_the_caller_holds_the_write_and_the_dispatch_together(app: TestApp) {
    let state = app.state();
    let bus = app.bus().await;

    let tx = Scope::new().begin(app.db()).await.unwrap();
    log_in(&tx, "handler").await;
    state.dispatch(&tx, Plain { id: 1 }).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(labels(&app).await.is_empty());
    if on_postgres(&app) {
        bus.settle().await;
        bus.assert_not_delivered("test.things.1");
    }
    // On SQLite the memory bus delivers at once, even inside a transaction: the exception of R18.

    let tx = Scope::new().begin(app.db()).await.unwrap();
    log_in(&tx, "handler").await;
    state.dispatch(&tx, Plain { id: 2 }).await.unwrap();
    if on_postgres(&app) {
        bus.settle().await;
        bus.assert_not_delivered("test.things.2");
    }
    tx.commit().await.unwrap();
    assert_eq!(labels(&app).await, ["handler", "listener"]);
    bus.wait_for("test.things.2").await;
}

#[rwfw_macros::test(app = app)]
async fn the_pool_gives_the_listeners_a_transaction_of_their_own(app: TestApp) {
    let bus = app.bus().await;
    app.state()
        .dispatch(&app.state().db, Plain { id: 3 })
        .await
        .unwrap();
    assert_eq!(labels(&app).await, ["listener"]);
    bus.wait_for("test.things.3").await;
}

#[rwfw_macros::test(app = app)]
async fn a_listener_that_swallows_an_sql_error_aborts_the_dispatch_on_postgres(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let state = app.state();
    let tx = Scope::new().begin(app.db()).await.unwrap();
    let error = state.dispatch(&tx, Swallows).await.unwrap_err();
    assert!(
        matches!(&error, EventError::Aborted { listeners, .. } if listeners == &["test.swallows"]),
        "{error:?}"
    );
    // The transaction of the caller is still usable.
    log_in(&tx, "after").await;
    let kept = sql!("SELECT k FROM event_unique").all(&tx).await.unwrap();
    assert!(
        kept.is_empty(),
        "the listener's first insert went with the savepoint"
    );
    tx.commit().await.unwrap();
    assert_eq!(labels(&app).await, ["after"]);
}

#[rwfw_macros::test(app = app)]
async fn events_dispatched_from_listeners_stop_at_depth_eight(app: TestApp) {
    app.state().dispatch(&app.state().db, Loops).await.unwrap();
    let refused = REFUSED_AT.lock().unwrap().clone();
    assert_eq!(refused, [9]);

    // Let through with `?`, the cause is still the depth error.
    let error = app
        .state()
        .dispatch(&app.state().db, LoopsOut)
        .await
        .unwrap_err();
    let EventError::Listener {
        error: AppError::Internal(cause),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    let Some(EventError::Depth { chain }) = cause.downcast_ref::<EventError>() else {
        panic!("{cause:?}");
    };
    assert_eq!(chain.len(), 9);
}

#[rwfw_macros::test(app = app)]
async fn an_event_dispatched_from_a_listener_goes_out_with_the_root(app: TestApp) {
    let state = app.state();
    let bus = app.bus().await;
    if on_postgres(&app) {
        let tx = Scope::new().begin(app.db()).await.unwrap();
        state.dispatch(&tx, Outer { id: 4 }).await.unwrap();
        bus.settle().await;
        bus.assert_not_delivered("test.things");
        bus.assert_not_delivered("test.things.4");
        tx.commit().await.unwrap();
    } else {
        state.dispatch(&state.db, Outer { id: 4 }).await.unwrap();
    }
    assert_eq!(labels(&app).await, ["inner"]);
    bus.wait_for("test.things").await;
    bus.wait_for("test.things.4").await;
}

#[rwfw_macros::test(app = app)]
async fn a_nested_event_that_failed_leaves_no_message(app: TestApp) {
    let state = app.state();
    let bus = app.bus().await;
    state.dispatch(&state.db, Top).await.unwrap();
    bus.wait_for("test.things").await;
    bus.settle().await;
    bus.assert_not_delivered("test.things.77");
}

#[rwfw_macros::test(app = app)]
async fn the_listener_sees_the_scope_of_the_connection(app: TestApp) {
    let state = app.state();
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    state.dispatch(&tx, Who).await.unwrap();
    tx.commit().await.unwrap();
    state.dispatch(&state.db, Who).await.unwrap();
    assert_eq!(labels(&app).await, ["scope:acme", "none"]);
}

// --- the queued listeners ---------------------------------------------------------------------

/// `(state, last_error, args)` of the rows of `job`, oldest first.
async fn job_rows(app: &TestApp, job: &str) -> Vec<(String, Option<String>, serde_json::Value)> {
    sql!("SELECT state, last_error, CAST(args AS TEXT) AS args FROM rwfw_jobs WHERE name = {job} ORDER BY id")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| {
            let args: String = row.try_get("", "args").unwrap();
            (
                row.try_get("", "state").unwrap(),
                row.try_get::<Option<String>>("", "last_error").unwrap(),
                serde_json::from_str(&args).unwrap(),
            )
        })
        .collect()
}

#[rwfw_macros::test(app = app)]
async fn a_queued_listener_becomes_a_job_with_the_scope_and_the_depth(app: TestApp) {
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    let event = Shipped {
        id: 9,
        note: "dhl".into(),
    };
    app.state().dispatch(&tx, event).await.unwrap();
    tx.commit().await.unwrap();

    app.events().assert_listener_queued("test.queued").await;
    let rows = job_rows(&app, "listener:test.queued").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].2,
        serde_json::json!({"event": {"id": 9, "note": "dhl"}, "depth": 1})
    );

    let ran = app.jobs().drain().await;
    ran.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["queued:9:dhl:acme"]);
}

#[rwfw_macros::test(app = app)]
async fn nothing_is_enqueued_when_a_listener_of_the_transaction_fails(app: TestApp) {
    let error = app
        .state()
        .dispatch(&app.state().db, Ordering)
        .await
        .unwrap_err();
    assert!(matches!(error, EventError::Listener { .. }), "{error:?}");
    app.jobs().assert_nothing_enqueued().await;
}

#[rwfw_macros::test(app = app)]
async fn a_cycle_through_the_queue_stops_at_depth_eight(app: TestApp) {
    app.state().dispatch(&app.state().db, Echo).await.unwrap();
    let ran = app.jobs().drain().await;
    assert_eq!(ran.len(), 8, "{:?}", ran.names());
    assert_eq!(ran.completed(), 7);
    assert_eq!(ran.dead(), 1);

    let rows = job_rows(&app, "listener:test.echo").await;
    let states: Vec<&str> = rows.iter().map(|row| row.0.as_str()).collect();
    assert_eq!(
        states,
        ["completed"; 7]
            .iter()
            .chain(&["dead"])
            .copied()
            .collect::<Vec<_>>()
    );
    let depths: Vec<i64> = rows
        .iter()
        .map(|row| row.2["depth"].as_i64().unwrap())
        .collect();
    assert_eq!(depths, (1..=8).collect::<Vec<_>>());
    let error = rows[7].1.as_deref().unwrap();
    assert!(error.contains("went more than 8 deep"), "{error}");
}

#[rwfw_macros::test(app = app)]
async fn an_event_over_the_args_limit_runs_nothing(app: TestApp) {
    let big = Big {
        blob: "x".repeat(70_000),
    };
    let error = app
        .state()
        .dispatch(&app.state().db, big)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            EventError::Payload {
                source: QueueError::ArgsTooLarge { .. },
                ..
            }
        ),
        "{error:?}"
    );
    assert!(labels(&app).await.is_empty());
    app.jobs().assert_nothing_enqueued().await;
    app.events().assert_dispatched_undone::<Big>();
}

#[rwfw_macros::test(app = app)]
async fn a_queued_listener_that_is_off_is_skipped(app: TestApp) {
    app.state().dispatch(&app.state().db, Off).await.unwrap();
    app.jobs().assert_nothing_enqueued().await;
    app.events().assert_dispatched::<Off>();
}

// --- the recorder -----------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_recorder_starts_empty(app: TestApp) {
    app.events().assert_nothing_dispatched();
}

#[rwfw_macros::test(app = app)]
async fn a_dispatch_that_was_done_is_recorded(app: TestApp) {
    app.post("/evt/ordered/5").await.assert_status(201);
    app.events()
        .assert_dispatched::<Ordered>()
        .assert_dispatched_where::<Ordered>(|event| event.id == 5)
        .assert_dispatched_times::<Ordered>(1)
        .assert_not_dispatched::<Plain>();
}

#[rwfw_macros::test(app = app)]
async fn a_dispatch_undone_by_its_listener_is_recorded_as_undone(app: TestApp) {
    app.post("/evt/failing/5").await.assert_forbidden();
    app.events()
        .assert_not_dispatched::<Failing>()
        .assert_dispatched_undone::<Failing>()
        .assert_nothing_dispatched();
}

#[rwfw_macros::test(app = app)]
async fn a_dispatch_undone_by_the_request_is_undone_on_postgres_only(app: TestApp) {
    app.post("/evt/late-error/5").await.assert_status(400);
    if on_postgres(&app) {
        app.events()
            .assert_dispatched_undone::<Plain>()
            .assert_not_dispatched::<Plain>();
    } else {
        app.events().assert_dispatched::<Plain>();
    }
}

#[rwfw_macros::test(app = app)]
async fn a_rollback_in_the_middle_of_the_request_undoes_the_dispatch_on_postgres(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    app.post("/evt/rolled-back/5").await.assert_status(201);
    app.events()
        .assert_dispatched_undone::<Plain>()
        .assert_not_dispatched::<Plain>();
}

#[rwfw_macros::test(app = app)]
async fn nested_dispatches_are_undone_with_their_listener(app: TestApp) {
    app.state().dispatch(&app.state().db, Top).await.unwrap();
    app.events()
        .assert_dispatched::<Top>()
        .assert_not_dispatched::<Middle>()
        .assert_dispatched_undone::<Middle>()
        .assert_not_dispatched::<Deep>()
        .assert_dispatched_undone::<Deep>();
}

#[rwfw_macros::test(app = app)]
async fn a_failure_names_what_was_dispatched(app: TestApp) {
    app.post("/evt/ordered/5").await.assert_status(201);
    app.post("/evt/failing/5").await.assert_forbidden();
    let events = app.events();
    let message = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        events.assert_dispatched::<Plain>();
    }))
    .unwrap_err();
    let message = message.downcast_ref::<String>().unwrap();
    let (plain, failing, ordered) = (
        <Plain as Event>::NAME,
        <Failing as Event>::NAME,
        <Ordered as Event>::NAME,
    );
    let expected =
        format!("no {plain} was dispatched; dispatched: 1 × {failing} (1 undone), 1 × {ordered}");
    assert!(message.contains(&expected), "{message}");
}

// --- the errors -------------------------------------------------------------------------------

#[test]
fn a_payload_error_is_a_500_and_a_queue_error_goes_through_its_from() {
    let payload = EventError::Payload {
        event: "tests::Big",
        source: QueueError::ArgsTooLarge {
            size: 70_000,
            limit: 65_536,
        },
    };
    assert!(matches!(AppError::from(payload), AppError::Internal(_)));
    let queue = EventError::Queue {
        event: "tests::Big",
        listener: "test.big_queued",
        source: QueueError::ArgsTooLarge {
            size: 70_000,
            limit: 65_536,
        },
    };
    assert!(matches!(AppError::from(queue), AppError::Internal(_)));
}
