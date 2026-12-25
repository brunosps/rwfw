//! R21: the outbound budgets on the test's database. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`. The app's clock, frozen at 2026-12-14T10:00:00Z (07:00 in São
//! Paulo).

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::State;
use axum::routing::post;
use chrono::{DateTime, Utc};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::budget::{Outcome, Reason, Refused};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::jobs::{Job, JobContext, JobError, job};
use rwfw_core::limits::Limits;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};

struct Pay;

#[async_trait::async_trait]
impl Module for Pay {
    fn name(&self) -> &str {
        "pay"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/charge", post(charge))
            .route("/heavy", post(heavy))
    }

    fn limits(&self, l: &mut Limits) {
        let minute = Duration::from_secs(60);
        // One call a second, no burst.
        l.budget("test.paced").rate(60, minute);
        l.budget("test.pool").concurrency(2);
        l.budget("test.leased")
            .concurrency(1)
            .lease(Duration::from_secs(10));
        l.budget("test.money")
            .spend_per_day(100)
            .tz("America/Sao_Paulo");
        l.budget("test.breaker")
            .circuit(2, minute, Duration::from_secs(30));
        l.budget("test.mixed")
            .rate(60, minute)
            .concurrency(1)
            .spend_per_day(100)
            .tz("UTC");
        l.rate("test.hits", 1, minute);
    }
}

/// A call through a function of the app that returns `anyhow::Result`, with `.context()`.
async fn call_provider(state: &AppState, budget: &str, weight: u32) -> anyhow::Result<()> {
    let permit = state
        .budgets
        .get(budget)
        .acquire()
        .weight(weight)
        .await
        .context("calling the provider")?;
    permit.finish(Outcome::Ok).await;
    Ok(())
}

async fn charge(State(state): State<AppState>) -> Result<&'static str, AppError> {
    call_provider(&state, "test.paced", 1).await?;
    Ok("charged")
}

async fn heavy(State(state): State<AppState>) -> Result<&'static str, AppError> {
    call_provider(&state, "test.paced", 5).await?;
    Ok("charged")
}

/// A job that calls the provider through `test.paced` (or the weight that never passes).
#[derive(Debug, Serialize, Deserialize)]
struct Bill {
    weight: u32,
}

#[job(name = "test.budget_sync")]
impl Job for Bill {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        call_provider(ctx.state(), "test.paced", self.weight).await?;
        Ok(())
    }
}

/// A job that hits the rate limit `test.hits`.
#[derive(Debug, Serialize, Deserialize)]
struct Hits;

#[job(name = "test.budget_hits")]
impl Job for Hits {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        ctx.state().limits.rate("test.hits").hit("k").await?;
        Ok(())
    }
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Pay)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Pay)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn start() -> DateTime<Utc> {
    at("2026-12-14T10:00:00Z")
}

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

async fn boot() -> TestApp {
    boot_with(TestApp::builder().config("limits.driver", "database")).await
}

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    let app = builder.boot(build, run_migrations).await;
    app.freeze();
    app.travel_to(start());
    app
}

fn refusal(result: Result<rwfw_core::budget::Permit, Refused>) -> Refused {
    match result {
        Ok(permit) => panic!("expected a refusal, got {permit:?}"),
        Err(refused) => refused,
    }
}

/// Wait (in real time) for the background task of a dropped guard or permit.
async fn settles<F, Fut>(mut done: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..200 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the background task did not give everything back");
}

#[rwfw_macros::test(app = boot)]
async fn the_rate_spaces_the_calls(app: TestApp) {
    let budget = app.budgets().get("test.paced");
    budget.acquire().await.unwrap().finish(Outcome::Ok).await;
    let refused = refusal(budget.acquire().await);
    assert_eq!(refused.reason(), Reason::Rate);
    assert_eq!(refused.retry_at(), Some(at("2026-12-14T10:00:01Z")));
    app.travel(chrono::Duration::seconds(1));
    budget.acquire().await.unwrap().finish(Outcome::Ok).await;
    // A weight above the burst never passes, and goes nowhere near the database.
    let refused = refusal(budget.acquire().weight(2).await);
    assert_eq!(refused.reason(), Reason::Impossible);
    assert_eq!(refused.retry_at(), None);
}

#[rwfw_macros::test(app = boot)]
async fn concurrency_holds_n_slots_per_partition(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.pool");
    let first = budget.acquire().await.unwrap();
    let second = budget.acquire().await.unwrap();
    assert_eq!(budgets.show("test.pool").await.slots_taken, 2);
    let refused = refusal(budget.acquire().await);
    assert_eq!(refused.reason(), Reason::Concurrency);
    let wait = refused.retry_at().unwrap() - start();
    assert!(
        wait >= chrono::Duration::seconds(1) && wait <= chrono::Duration::seconds(60),
        "{wait}"
    );
    // Another partition has slots of its own.
    let other = budget.acquire().partition("tenant-b").await.unwrap();
    assert_eq!(
        budgets
            .show_partition("test.pool", "tenant-b")
            .await
            .slots_taken,
        1
    );
    first.finish(Outcome::Ok).await;
    let third = budget.acquire().await.unwrap();
    for permit in [second, third, other] {
        permit.finish(Outcome::Ok).await;
    }
    assert_eq!(budgets.show("test.pool").await.slots_taken, 0);
}

/// The first callers find no row of the slots: only one of them makes the rows, and the other
/// still takes its slot.
#[rwfw_macros::test(app = boot)]
async fn the_first_callers_at_once_take_every_slot(app: TestApp) {
    let budget = app.budgets().get("test.pool");
    for round in 0..20 {
        let partition = format!("tenant-{round}");
        let (first, second) = tokio::join!(
            async { budget.acquire().partition(&partition).await },
            async { budget.acquire().partition(&partition).await },
        );
        for permit in [first, second] {
            permit.expect("a slot is free").finish(Outcome::Ok).await;
        }
    }
}

#[rwfw_macros::test(app = boot)]
async fn missing_slot_rows_are_made_again(app: TestApp) {
    let budget = app.budgets().get("test.pool");
    budget.acquire().await.unwrap().finish(Outcome::Ok).await;
    app.db()
        .execute_unprepared("DELETE FROM rwfw_budget_slots")
        .await
        .unwrap();
    let permit = budget.acquire().await.unwrap();
    assert_eq!(app.budgets().show("test.pool").await.slots_taken, 1);
    permit.finish(Outcome::Ok).await;
}

#[rwfw_macros::test(app = boot)]
async fn the_spend_limit_reserves_and_settles_by_the_day_of_its_zone(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.money");
    let first = budget.acquire().cost(60).await.unwrap();
    let state = budgets.show("test.money").await;
    assert_eq!((state.spent, state.reserved), (0, 60));
    let refused = refusal(budget.acquire().cost(50).await);
    assert_eq!(refused.reason(), Reason::Spend);
    // The next day in São Paulo starts at 03:00 UTC, plus up to 5 minutes.
    let retry_at = refused.retry_at().unwrap();
    assert!(
        retry_at >= at("2026-12-15T03:00:00Z") && retry_at <= at("2026-12-15T03:05:00Z"),
        "{retry_at}"
    );
    first.spent(30).finish(Outcome::Ok).await;
    let state = budgets.show("test.money").await;
    assert_eq!((state.spent, state.reserved), (30, 0));
    budget
        .acquire()
        .cost(50)
        .await
        .unwrap()
        .finish(Outcome::Ok)
        .await;
    // Above the cap, never.
    assert_eq!(
        refusal(budget.acquire().cost(101).await).reason(),
        Reason::Impossible
    );
    // 80 spent: 30 more does not fit today, but does tomorrow (23:59 and 00:00 in São Paulo).
    app.travel_to(at("2026-12-15T02:59:00Z"));
    assert_eq!(
        refusal(budget.acquire().cost(30).await).reason(),
        Reason::Spend
    );
    app.travel_to(at("2026-12-15T03:00:00Z"));
    budget
        .acquire()
        .cost(30)
        .await
        .unwrap()
        .finish(Outcome::Ok)
        .await;
    assert_eq!(budgets.show("test.money").await.spent, 30);
}

#[rwfw_macros::test(app = boot)]
async fn an_expired_reservation_is_charged_and_a_late_settlement_adds_the_difference(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.money");
    let late = budget.acquire().cost(20).await.unwrap();
    let cancelled = budget.acquire().cost(10).await.unwrap();
    // An hour later both reservations expired; the charge moves them to spent.
    app.travel(chrono::Duration::minutes(61));
    budgets.charge_expired().await;
    let state = budgets.show("test.money").await;
    assert_eq!((state.spent, state.reserved), (30, 0));
    // A settlement after the charge adds only what goes beyond the estimate.
    late.spent(35).finish(Outcome::Ok).await;
    // A cancel after the charge gives nothing back.
    cancelled.cancel().await;
    let state = budgets.show("test.money").await;
    assert_eq!((state.spent, state.reserved), (45, 0));
}

#[rwfw_macros::test(app = boot)]
async fn a_refusal_gives_back_what_the_steps_before_took(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.mixed");
    budget
        .acquire()
        .cost(95)
        .await
        .unwrap()
        .finish(Outcome::Ok)
        .await;
    app.travel(chrono::Duration::seconds(1));
    // The slot is taken, then the reservation refuses: the slot goes back.
    let refused = refusal(budget.acquire().cost(10).await);
    assert_eq!(refused.reason(), Reason::Spend);
    let state = budgets.show("test.mixed").await;
    assert_eq!((state.slots_taken, state.spent, state.reserved), (0, 95, 0));
}

#[rwfw_macros::test(app = boot)]
async fn cancel_gives_back_the_slot_the_reservation_and_the_rate(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.mixed");
    budget.acquire().cost(10).await.unwrap().cancel().await;
    let state = budgets.show("test.mixed").await;
    assert_eq!((state.slots_taken, state.spent, state.reserved), (0, 0, 0));
    // The rate's slot came back too: the next call passes at once.
    budget.acquire().cost(10).await.unwrap().cancel().await;
}

#[rwfw_macros::test(app = boot)]
async fn a_dropped_permit_charges_the_estimate_and_frees_the_slot(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.mixed");
    drop(budget.acquire().cost(10).await.unwrap());
    settles(|| async {
        let state = budgets.show("test.mixed").await;
        (state.slots_taken, state.spent, state.reserved) == (0, 10, 0)
    })
    .await;
}

/// Poll `future` at most `times` times, sleeping between polls so its I/O moves.
async fn poll_times<F: Future + Unpin>(future: &mut F, times: usize) -> Option<F::Output> {
    for _ in 0..times {
        let polled = std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut *future).poll(cx))).await;
        if let Poll::Ready(output) = polled {
            return Some(output);
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    None
}

#[rwfw_macros::test(app = boot)]
async fn an_acquire_dropped_at_any_step_leaves_nothing_taken(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.mixed");
    for polls in 1..=12 {
        let mut acquire = Box::pin(budget.acquire().cost(10).into_future());
        match poll_times(&mut acquire, polls).await {
            Some(Ok(permit)) => permit.cancel().await,
            Some(Err(refused)) => panic!("after {polls} polls: {refused}"),
            None => drop(acquire),
        }
        settles(|| async {
            let state = budgets.show("test.mixed").await;
            (state.slots_taken, state.spent, state.reserved) == (0, 0, 0)
        })
        .await;
    }
}

#[rwfw_macros::test(app = boot)]
async fn a_lost_lease_never_frees_the_new_holders_slot(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.leased");
    let old = budget.acquire().await.unwrap();
    app.travel(chrono::Duration::seconds(11));
    let new = budget.acquire().await.unwrap();
    old.finish(Outcome::Ok).await;
    assert_eq!(budgets.show("test.leased").await.slots_taken, 1);
    assert_eq!(
        refusal(budget.acquire().await).reason(),
        Reason::Concurrency
    );
    new.finish(Outcome::Ok).await;
    assert_eq!(budgets.show("test.leased").await.slots_taken, 0);
}

#[rwfw_macros::test(app = boot)]
async fn retry_after_pauses_the_budget_up_to_max_pause(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.pool");
    budget
        .acquire()
        .await
        .unwrap()
        .finish(Outcome::RetryAfter(Duration::from_secs(30)))
        .await;
    budgets.assert_paused("test.pool").await;
    let refused = refusal(budget.acquire().await);
    assert_eq!(refused.reason(), Reason::Paused);
    assert_eq!(refused.retry_at(), Some(at("2026-12-14T10:00:30Z")));
    app.travel(chrono::Duration::seconds(30));
    budgets.assert_not_paused("test.pool").await;
    // An hour asked is cut to the 15 minutes of max_pause.
    budget
        .acquire()
        .await
        .unwrap()
        .finish(Outcome::RetryAfter(Duration::from_secs(3600)))
        .await;
    assert_eq!(
        budgets.show("test.pool").await.paused_until,
        Some(at("2026-12-14T10:15:30Z"))
    );
    // A shorter pause never shortens a longer one; a 429 without the header is 60 s.
    budget.acquire().await.ok();
    budgets.pause("test.pool", Duration::from_secs(5)).await;
    assert_eq!(
        budgets.show("test.pool").await.paused_until,
        Some(at("2026-12-14T10:15:30Z"))
    );
}

#[rwfw_macros::test(app = boot)]
async fn the_circuit_opens_and_one_probe_decides(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.breaker");
    for _ in 0..2 {
        budget
            .acquire()
            .await
            .unwrap()
            .finish(Outcome::Failed)
            .await;
    }
    let refused = refusal(budget.acquire().await);
    assert_eq!(refused.reason(), Reason::Circuit);
    assert_eq!(refused.retry_at(), Some(at("2026-12-14T10:00:30Z")));
    // After the pause, one probe; the others wait for its answer.
    app.travel(chrono::Duration::seconds(30));
    let probe = budget.acquire().await.unwrap();
    assert!(probe.is_probe());
    assert_eq!(refusal(budget.acquire().await).reason(), Reason::Circuit);
    // The probe fails: open again.
    probe.finish(Outcome::Failed).await;
    assert_eq!(
        refusal(budget.acquire().await).retry_at(),
        Some(at("2026-12-14T10:01:00Z"))
    );
    // A cancelled probe gives the probe back.
    app.travel(chrono::Duration::seconds(30));
    budget.acquire().await.unwrap().cancel().await;
    // The next probe succeeds: closed, and nobody is a probe any more.
    let probe = budget.acquire().await.unwrap();
    assert!(probe.is_probe());
    probe.finish(Outcome::Ok).await;
    let state = budgets.show("test.breaker").await;
    assert_eq!((state.paused_until, state.failures), (None, 0));
    let after = budget.acquire().await.unwrap();
    assert!(!after.is_probe());
    after.finish(Outcome::Ok).await;
    // One failure, then an Ok: the count goes back to zero.
    budget
        .acquire()
        .await
        .unwrap()
        .finish(Outcome::Failed)
        .await;
    assert_eq!(budgets.show("test.breaker").await.failures, 1);
    budget.acquire().await.unwrap().finish(Outcome::Ok).await;
    assert_eq!(budgets.show("test.breaker").await.failures, 0);
}

/// A circuit that opens while the provider's longer pause runs keeps the longer pause.
#[rwfw_macros::test(app = boot)]
async fn opening_the_circuit_never_shortens_a_longer_pause(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.breaker");
    let first = budget.acquire().await.unwrap();
    let second = budget.acquire().await.unwrap();
    let third = budget.acquire().await.unwrap();
    first
        .finish(Outcome::RetryAfter(Duration::from_secs(600)))
        .await;
    second.finish(Outcome::Failed).await;
    third.finish(Outcome::Failed).await;
    let state = budgets.show("test.breaker").await;
    assert_eq!(state.paused_until, Some(at("2026-12-14T10:10:00Z")));
    assert_eq!(state.pause_reason.as_deref(), Some("circuit"));
    // After it, a probe decides.
    app.travel(chrono::Duration::minutes(10));
    let probe = budget.acquire().await.unwrap();
    assert!(probe.is_probe());
    assert_eq!(refusal(budget.acquire().await).reason(), Reason::Circuit);
    probe.finish(Outcome::Ok).await;
}

/// A Retry-After to the probe, or a longer one while the circuit is open, stays the circuit's:
/// after it, one probe again, not everyone at once.
#[rwfw_macros::test(app = boot)]
async fn a_retry_after_keeps_the_circuit_and_its_probe(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.breaker");
    for _ in 0..2 {
        budget
            .acquire()
            .await
            .unwrap()
            .finish(Outcome::Failed)
            .await;
    }
    app.travel(chrono::Duration::seconds(30));
    let probe = budget.acquire().await.unwrap();
    assert!(probe.is_probe());
    probe
        .finish(Outcome::RetryAfter(Duration::from_secs(5)))
        .await;
    assert_eq!(refusal(budget.acquire().await).reason(), Reason::Circuit);
    app.travel(chrono::Duration::seconds(5));
    let probe = budget.acquire().await.unwrap();
    assert!(probe.is_probe());
    assert_eq!(refusal(budget.acquire().await).reason(), Reason::Circuit);
    probe.finish(Outcome::Ok).await;
}

/// A probe that ran past its lease lets another one out; its late cancel does not end the new
/// probe.
#[rwfw_macros::test(app = boot)]
async fn a_late_probe_never_ends_the_next_one(app: TestApp) {
    let budget = app.budgets().get("test.breaker");
    for _ in 0..2 {
        budget
            .acquire()
            .await
            .unwrap()
            .finish(Outcome::Failed)
            .await;
    }
    app.travel(chrono::Duration::seconds(30));
    let late = budget.acquire().await.unwrap();
    assert!(late.is_probe());
    // Past the lease (2 min by default), another probe.
    app.travel(chrono::Duration::seconds(121));
    let probe = budget.acquire().await.unwrap();
    assert!(probe.is_probe());
    late.cancel().await;
    assert_eq!(refusal(budget.acquire().await).reason(), Reason::Circuit);
    probe.finish(Outcome::Ok).await;
}

/// `finish` and `cancel` dropped part-way (a `timeout`, a job aborted) still end: the slot is
/// free and the cost settled or given back.
#[rwfw_macros::test(app = boot)]
async fn finish_and_cancel_end_even_when_dropped_part_way(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.mixed");
    for polls in 1..=4 {
        let permit = budget.acquire().cost(10).await.unwrap();
        let mut finish = Box::pin(permit.finish(Outcome::Ok));
        if poll_times(&mut finish, polls).await.is_none() {
            drop(finish);
        }
        settles(|| async {
            let state = budgets.show("test.mixed").await;
            (state.slots_taken, state.reserved) == (0, 0)
        })
        .await;
        // One call a second.
        app.travel(chrono::Duration::seconds(1));
        let permit = budget.acquire().cost(10).await.unwrap();
        let mut cancel = Box::pin(permit.cancel());
        if poll_times(&mut cancel, polls).await.is_none() {
            drop(cancel);
        }
        settles(|| async {
            let state = budgets.show("test.mixed").await;
            (state.slots_taken, state.reserved) == (0, 0)
        })
        .await;
    }
    // Four settled at the estimate; the cancels gave theirs back.
    assert_eq!(budgets.show("test.mixed").await.spent, 40);
}

/// A row a circuit left (the declaration dropped it) only pauses: no probe, no throttling.
#[rwfw_macros::test(app = boot)]
async fn a_budget_without_a_circuit_ignores_the_probe_a_circuit_left(app: TestApp) {
    let probe_until = start() + chrono::Duration::hours(1);
    let insert = if on_postgres(&app) {
        format!(
            "INSERT INTO public.rwfw_budgets (name, partition, pause_reason, probe_until)
             VALUES ('test.paced', '', 'circuit', '{}')",
            probe_until.to_rfc3339()
        )
    } else {
        format!(
            "INSERT INTO rwfw_budgets (name, partition, pause_reason, probe_until)
             VALUES ('test.paced', '', 'circuit', {})",
            probe_until.timestamp_micros()
        )
    };
    app.db().execute_unprepared(&insert).await.unwrap();
    let budget = app.budgets().get("test.paced");
    budget.acquire().await.unwrap().finish(Outcome::Ok).await;
    app.travel(chrono::Duration::seconds(1));
    budget.acquire().await.unwrap().finish(Outcome::Ok).await;
}

/// The settlement keeps its 1 s `lock_timeout`: a reservation row locked by another
/// transaction fails it in about a second, not the 5 s deadline that would hold a connection of
/// the services' pool.
#[rwfw_macros::test(app = boot)]
async fn a_locked_reservation_fails_the_settlement_within_the_lock_timeout(app: TestApp) {
    use sea_orm::TransactionTrait;
    if !on_postgres(&app) {
        return;
    }
    let budgets = app.budgets();
    let permit = budgets.get("test.money").acquire().cost(10).await.unwrap();
    let txn = app.db().begin().await.unwrap();
    txn.execute_unprepared("SELECT 1 FROM public.rwfw_budget_reservations FOR UPDATE")
        .await
        .unwrap();
    let started = std::time::Instant::now();
    permit.spent(7).finish(Outcome::Ok).await;
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "{:?}",
        started.elapsed()
    );
    txn.rollback().await.unwrap();
    // The reservation stays, charged at its estimate when it expires.
    let state = budgets.show("test.money").await;
    assert_eq!((state.spent, state.reserved), (0, 10));
}

#[rwfw_macros::test(app = boot)]
async fn a_dropped_permit_leaves_the_circuit_alone(app: TestApp) {
    let budgets = app.budgets();
    let budget = budgets.get("test.breaker");
    budget
        .acquire()
        .await
        .unwrap()
        .finish(Outcome::Failed)
        .await;
    drop(budget.acquire().await.unwrap());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(budgets.show("test.breaker").await.failures, 1);
}

#[rwfw_macros::test(app = boot)]
async fn acquire_all_takes_in_order_and_gives_back_on_a_refusal(app: TestApp) {
    let budgets = app.budgets();
    let all = budgets.all();
    let slots = budgets.get("test.pool");
    let held = [
        slots.acquire().await.unwrap(),
        slots.acquire().await.unwrap(),
    ];
    // `test.mixed` comes first by name and is taken; `test.pool` refuses; `test.mixed` goes back.
    let refused = all
        .acquire_all([
            slots.acquire(),
            budgets.get("test.mixed").acquire().cost(10),
        ])
        .await
        .unwrap_err();
    assert_eq!(refused.name(), "test.pool");
    let state = budgets.show("test.mixed").await;
    assert_eq!((state.slots_taken, state.reserved), (0, 0));
    for permit in held {
        permit.finish(Outcome::Ok).await;
    }
    let permits = all
        .acquire_all([
            slots.acquire(),
            budgets.get("test.mixed").acquire().cost(10),
        ])
        .await
        .unwrap();
    permits.spent(7).finish(Outcome::Ok).await;
    let state = budgets.show("test.mixed").await;
    assert_eq!((state.slots_taken, state.spent), (0, 7));
}

#[rwfw_macros::test(app = boot)]
async fn a_database_that_fails_refuses_as_unavailable(app: TestApp) {
    app.db()
        .execute_unprepared("DROP TABLE rwfw_budgets")
        .await
        .unwrap();
    let refused = refusal(app.budgets().get("test.paced").acquire().await);
    assert_eq!(refused.reason(), Reason::Unavailable);
    let health = app.get("/health").await.json_value();
    assert_eq!(health["budgets"], serde_json::json!({"failing": true}));
}

#[rwfw_macros::test(app = boot)]
async fn a_refusal_in_a_handler_is_a_503_and_one_that_never_passes_a_500(app: TestApp) {
    app.post("/pay/charge").await.assert_ok();
    app.post("/pay/charge")
        .await
        .assert_status(503)
        .assert_header("retry-after", "1")
        .assert_see("The service is busy. Try again in 1 s.");
    app.post("/pay/heavy").await.assert_status(500);
}

#[rwfw_macros::test(app = boot)]
async fn a_job_refused_by_a_budget_waits_without_spending_an_attempt(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Bill { weight: 1 }).await.assert_completed();
    let performed = jobs.perform(Bill { weight: 1 }).await;
    performed.assert_waiting();
    let info = performed.info().unwrap();
    assert_eq!(info.attempt(), 0);
    let error = info.last_error().unwrap();
    assert!(
        error.starts_with("waiting for budget `test.paced` until 2026-12-14T10:00:01Z (rate)"),
        "{error}"
    );
    assert!(info.run_at() >= at("2026-12-14T10:00:01Z"));
    app.travel(chrono::Duration::minutes(2));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
}

#[rwfw_macros::test(app = boot)]
async fn a_job_waits_for_a_rate_limit_and_dies_for_what_never_passes(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Hits).await.assert_completed();
    jobs.perform(Hits).await.assert_waiting();
    jobs.perform(Bill { weight: 5 })
        .await
        .assert_dead_with("fatal");
}

#[rwfw_macros::test(app = boot)]
async fn a_job_whose_budget_database_fails_spends_an_attempt(app: TestApp) {
    app.db()
        .execute_unprepared("DROP TABLE rwfw_budgets")
        .await
        .unwrap();
    app.jobs()
        .perform(Bill { weight: 1 })
        .await
        .assert_retrying();
}

#[rwfw_macros::test]
async fn past_max_waits_the_job_dies() {
    let app = boot_with(
        TestApp::builder()
            .config("limits.driver", "database")
            .config("jobs.max_waits", 2),
    )
    .await;
    let jobs = app.jobs();
    let budgets = app.budgets();
    budgets.pause("test.paced", Duration::from_secs(3600)).await;
    jobs.perform(Bill { weight: 1 }).await.assert_waiting();
    for expected_dead in [0, 1] {
        app.travel(chrono::Duration::minutes(61));
        budgets.pause("test.paced", Duration::from_secs(3600)).await;
        let ran = jobs.run_due().await;
        ran.assert_ran(1);
        assert_eq!(ran.dead(), expected_dead);
    }
    let dead = sea_orm::Statement::from_string(
        app.db().get_database_backend(),
        "SELECT last_error, waits FROM rwfw_jobs",
    );
    let row = app.db().query_one(dead).await.unwrap().unwrap();
    let error: String = row.try_get("", "last_error").unwrap();
    assert_eq!(
        error,
        "waited 2 times for budget `test.paced` (jobs.max_waits)"
    );
}

#[rwfw_macros::test(app = boot)]
async fn jobs_refused_by_the_rate_come_back_spread(app: TestApp) {
    let jobs = app.jobs();
    app.budgets()
        .get("test.paced")
        .acquire()
        .await
        .unwrap()
        .finish(Outcome::Ok)
        .await;
    for _ in 0..20 {
        jobs.handle().enqueue(Bill { weight: 1 }).await.unwrap();
    }
    let ran = jobs.run_due().await;
    ran.assert_ran(20);
    let waiting = jobs.waiting::<Bill>().await;
    assert_eq!(waiting.len(), 20);
    let mut times: Vec<_> = waiting.iter().map(|queued| queued.info.run_at()).collect();
    times.sort();
    times.dedup();
    assert!(times.len() > 5, "{times:?}");
    assert!(times[0] >= at("2026-12-14T10:00:01Z"));
}

fn on_postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres
}

#[rwfw_macros::test(app = boot)]
async fn sixteen_tasks_never_hold_more_than_two_slots(app: TestApp) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let budget = app.budgets().get("test.pool");
    let active = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let (budget, active, most) = (budget.clone(), active.clone(), most.clone());
        tasks.spawn(async move {
            let mut done = 0;
            while done < 3 {
                match budget.acquire().await {
                    Ok(permit) => {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        most.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(3)).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        permit.finish(Outcome::Ok).await;
                        done += 1;
                    }
                    Err(refused) => {
                        assert_eq!(refused.reason(), Reason::Concurrency);
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                }
            }
        });
    }
    while let Some(task) = tasks.join_next().await {
        task.unwrap();
    }
    assert!(most.load(Ordering::SeqCst) <= 2);
    assert_eq!(app.budgets().show("test.pool").await.slots_taken, 0);
}

#[rwfw_macros::test(app = boot)]
async fn the_spend_cap_holds_under_concurrency(app: TestApp) {
    let budget = app.budgets().get("test.money");
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let budget = budget.clone();
        tasks.spawn(async move {
            match budget.acquire().cost(7).await {
                Ok(permit) => {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    permit.spent(7).finish(Outcome::Ok).await;
                    true
                }
                Err(refused) => {
                    assert_eq!(refused.reason(), Reason::Spend);
                    false
                }
            }
        });
    }
    let mut passed = 0;
    while let Some(task) = tasks.join_next().await {
        passed += usize::from(task.unwrap());
    }
    let state = app.budgets().show("test.money").await;
    assert_eq!(state.reserved, 0);
    assert_eq!(state.spent, 7 * passed as i64);
    assert!(state.spent <= 100, "{}", state.spent);
    assert!(passed >= 1);
}

#[rwfw_macros::test(app = boot)]
async fn a_pause_and_the_slots_hold_across_instances(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let other = app.another_instance(build).await;
    // A 429 seen by one instance pauses the other.
    app.budgets()
        .get("test.pool")
        .acquire()
        .await
        .unwrap()
        .finish(Outcome::RetryAfter(Duration::from_secs(10)))
        .await;
    let refused = refusal(other.budgets().get("test.pool").acquire().await);
    assert_eq!(refused.reason(), Reason::Paused);
    app.travel(chrono::Duration::seconds(10));
    // The slots are counted between both.
    let one = app.budgets().get("test.pool").acquire().await.unwrap();
    let two = other.budgets().get("test.pool").acquire().await.unwrap();
    assert_eq!(
        refusal(app.budgets().get("test.pool").acquire().await).reason(),
        Reason::Concurrency
    );
    one.finish(Outcome::Ok).await;
    two.finish(Outcome::Ok).await;
}

#[rwfw_macros::test(app = boot)]
async fn max_wait_under_a_controlled_clock_returns_the_refusal(app: TestApp) {
    let budget = app.budgets().get("test.paced");
    budget.acquire().await.unwrap().finish(Outcome::Ok).await;
    let started = std::time::Instant::now();
    let refused = refusal(budget.acquire().max_wait(Duration::from_secs(30)).await);
    assert_eq!(refused.reason(), Reason::Rate);
    assert!(started.elapsed() < Duration::from_secs(2));
}

async fn count(app: &TestApp, table: &str) -> i64 {
    app.db()
        .query_one(sea_orm::Statement::from_string(
            app.db().get_database_backend(),
            format!("SELECT count(*) AS n FROM {table}"),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "n")
        .unwrap()
}

#[rwfw_macros::test(app = boot)]
async fn the_maintenance_deletes_old_periods_free_slots_and_idle_partitions(app: TestApp) {
    let budgets = app.budgets();
    budgets
        .get("test.pool")
        .acquire()
        .await
        .unwrap()
        .finish(Outcome::Ok)
        .await;
    budgets
        .get("test.money")
        .acquire()
        .cost(10)
        .await
        .unwrap()
        .finish(Outcome::Ok)
        .await;
    budgets
        .get("test.paced")
        .acquire()
        .partition("tenant-a")
        .await
        .unwrap()
        .finish(Outcome::Ok)
        .await;
    // A failure on record is kept however long the partition stays idle.
    budgets
        .get("test.breaker")
        .acquire()
        .await
        .unwrap()
        .finish(Outcome::Failed)
        .await;
    budgets.idle().await;
    // (slots, partitions, periods)
    let now = async || {
        (
            count(&app, "rwfw_budget_slots").await,
            count(&app, "rwfw_budgets").await,
            count(&app, "rwfw_budget_spend").await,
        )
    };
    assert_eq!(now().await, (2, 2, 1));
    app.travel(chrono::Duration::days(6));
    app.jobs().maintain().await;
    assert_eq!(now().await, (2, 2, 1));
    // A week idle: the free slots and the partition go; the failure and the period stay.
    app.travel(chrono::Duration::days(2));
    app.jobs().maintain().await;
    assert_eq!(now().await, (0, 1, 1));
    app.travel(chrono::Duration::days(400));
    app.jobs().maintain().await;
    assert_eq!(now().await, (0, 1, 0));
    // The budgets work as before: the slots are made again.
    let permit = budgets.get("test.pool").acquire().await.unwrap();
    assert_eq!(budgets.show("test.pool").await.slots_taken, 1);
    permit.finish(Outcome::Ok).await;
}

#[rwfw_macros::test(app = boot)]
async fn the_commands_show_a_budget_and_resume_it(app: TestApp) {
    let budgets = app.budgets();
    let money = budgets.get("test.money");
    money
        .acquire()
        .cost(30)
        .await
        .unwrap()
        .finish(Outcome::Ok)
        .await;
    let held = money.acquire().cost(5).await.unwrap();
    for _ in 0..2 {
        budgets
            .get("test.breaker")
            .acquire()
            .await
            .unwrap()
            .finish(Outcome::Failed)
            .await;
    }
    let pool = budgets
        .get("test.pool")
        .acquire()
        .partition("tenant-b")
        .await
        .unwrap();

    let show = command(&app, &["budgets:show", "test.money"])
        .await
        .unwrap();
    assert!(show.starts_with("Budget `test.money`"), "{show}");
    assert!(
        show.contains("period from 2026-12-14: spent 30, reserved 5, cap 100"),
        "{show}"
    );
    let show = command(
        &app,
        &["budgets:show", "test.pool", "--partition", "tenant-b"],
    )
    .await
    .unwrap();
    assert!(show.contains("partition `tenant-b`"), "{show}");
    assert!(show.contains("slots:     1 held"), "{show}");
    let show = command(&app, &["budgets:show", "test.breaker"])
        .await
        .unwrap();
    assert!(
        show.contains("pause:     until 2026-12-14 10:00:30 UTC (circuit)"),
        "{show}"
    );
    assert!(show.contains("probe:     none"), "{show}");

    let resumed = command(&app, &["budgets:resume", "test.breaker"])
        .await
        .unwrap();
    assert!(
        resumed.starts_with("Resumed budget `test.breaker`"),
        "{resumed}"
    );
    let state = budgets.show("test.breaker").await;
    assert_eq!((state.paused_until, state.failures), (None, 0));
    let after = budgets.get("test.breaker").acquire().await.unwrap();
    assert!(!after.is_probe());
    after.finish(Outcome::Ok).await;

    let usage = command(&app, &["budgets:show"]).await.unwrap_err();
    assert!(
        usage.contains("usage: budgets:show <name> [--partition P]"),
        "{usage}"
    );
    held.finish(Outcome::Ok).await;
    pool.finish(Outcome::Ok).await;
}

/// `<app> __rwfw <args>`, on the app's clock: what it printed, or the error with it.
async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let config = app.config().clone();
    let mut out = Vec::new();
    let result = app
        .clock()
        .scope(rwfw_core::command::run_with(
            &args,
            &config,
            run_migrations,
            Vec::new,
            &mut out,
        ))
        .await;
    let text = String::from_utf8(out).unwrap();
    match result {
        Ok(()) => Ok(text),
        Err(error) => Err(format!("{text}{error:#}")),
    }
}
