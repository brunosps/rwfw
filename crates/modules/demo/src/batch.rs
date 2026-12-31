//! `/demo/batch`, the example of the "Chains", "Batches" and "Steps" of `docs/JOBS.md`: three
//! buttons. One starts a chain of three steps, each of which sleeps a little and writes its name;
//! another starts a batch of 50 short jobs with a `then`, a `catch` and a `finally`; the last one
//! starts one job in three steps ([`Stepped`]), which gives its slot back after the first one.
//! Each job writes its line in `demo_batch_log` and then publishes on `demo.batches.{id}`, and the
//! page, which listens with `<x-stream>`, counts the log again: total, pending, completed and
//! failed. The message is a hint, not a fact: the log is. A chain or a batch writes through
//! `state.db`, which commits at once, so the line is there before the message (as in
//! `export.rs`). A step writes through `ctx.db()`, and the message goes out after the step.
//!
//! The core's own counters are in `rwfw_job_batches`; `rwfw jobs batch <id>`, which the page
//! prints, shows them.
//!
//! The box that makes a member fail is behind a feature, [`BATCH_FAILURE`]: `rwfw features off
//! demo-batch-failure` takes it off the page without a restart (`docs/FEATURES.md`).

use std::time::Duration;

use axum::Form;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::AppState;
use rwfw_core::bus::Message;
use rwfw_core::error::AppError;
use rwfw_core::jobs::{Batch, Chain, Failure, Job, JobContext, JobError, job};
use rwfw_core::scope::ScopedDb;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::view::View;
use rwfw_macros::route;
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};

rwfw_core::feature! {
    /// The box of /demo/batch that makes one job of the batch fail.
    pub BATCH_FAILURE = "demo-batch-failure", default: true;
}

/// The members of the batch.
const ITEMS: u32 = 50;
/// What a step of the chain, and a member of the batch, sleep when the form says nothing.
const STEP_MS: u64 = 700;
const ITEM_MS: u64 = 60;
/// How long [`Stepped`] waits after its first step when the form says nothing.
const WAIT_MS: u64 = 1_500;

/// The line a job writes in the log, through `db`.
async fn write(
    db: &impl ConnectionTrait,
    run: i64,
    kind: &str,
    label: &str,
    outcome: &str,
) -> Result<(), JobError> {
    let now = Sql::now();
    sql!(
        "INSERT INTO demo_batch_log (run, kind, label, outcome, created_at) \
         VALUES ({run}, {kind}, {label}, {outcome}, {now})"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The hint on the run's channel.
async fn hint(ctx: &JobContext, run: i64, kind: &str) -> Result<(), JobError> {
    let id = run;
    let channel = rwfw_core::channel!("demo.batches.{id}", id)?;
    ctx.state()
        .bus
        .publish(Message::new(channel, kind.to_string()))
        .await?;
    Ok(())
}

/// The line, committed at once, and then the hint.
async fn record(
    ctx: &JobContext,
    run: i64,
    kind: &str,
    label: &str,
    outcome: &str,
) -> Result<(), JobError> {
    write(&ctx.state().db, run, kind, label, outcome).await?;
    hint(ctx, run, kind).await
}

async fn nap(ctx: &JobContext, ms: u64) -> Result<(), JobError> {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(ms)) => Ok(()),
        _ = ctx.cancelled() => Err(JobError::msg("stopped halfway")),
    }
}

/// A step of the chain: sleeps, then writes its name. The next one is born when it ends well.
#[derive(Debug, Serialize, Deserialize)]
pub struct ChainStep {
    pub run: i64,
    pub label: String,
    pub ms: u64,
}

#[job(name = "demo.chain_step", attempts = 1)]
impl Job for ChainStep {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        nap(&ctx, self.ms).await?;
        record(&ctx, self.run, "step", &self.label, "ok").await
    }
}

/// A member of the batch. With `fail` it dies, and the batch's `catch` goes out.
#[derive(Debug, Serialize, Deserialize)]
pub struct Item {
    pub run: i64,
    pub n: u32,
    pub ms: u64,
    pub fail: bool,
}

#[job(name = "demo.batch_item", attempts = 1)]
impl Job for Item {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        nap(&ctx, self.ms).await?;
        if self.fail {
            return Err(JobError::fatal(anyhow::anyhow!(
                "item {} fails on purpose",
                self.n
            )));
        }
        record(&ctx, self.run, "item", &format!("item-{}", self.n), "ok").await
    }

    /// The member's death is the line the page counts as `failed`.
    async fn on_dead(self, ctx: JobContext, _failure: Failure) -> Result<(), JobError> {
        record(
            &ctx,
            self.run,
            "item",
            &format!("item-{}", self.n),
            "failed",
        )
        .await
    }
}

/// The `then`, the `catch` and the `finally` of the batch, and the `catch` of the chain.
#[derive(Debug, Serialize, Deserialize)]
pub struct Callback {
    pub run: i64,
    /// `then`, `catch` or `finally`.
    pub which: String,
}

#[job(name = "demo.batch_callback", attempts = 1)]
impl Job for Callback {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        record(&ctx, self.run, &self.which, &self.which, "ok").await
    }
}

/// One job in three steps, with a wait after the first. A step that was recorded does not run
/// again, in any later attempt; what is outside a step does, so the hint may go out twice.
#[derive(Debug, Serialize, Deserialize)]
pub struct Stepped {
    pub run: i64,
    pub wait_ms: u64,
}

impl Stepped {
    /// The step `label`: its line commits with its record on Postgres. The hint goes after it.
    async fn line(&self, ctx: &JobContext, label: &str) -> Result<(), JobError> {
        ctx.step(label, write(ctx.db(), self.run, "step", label, "ok"))
            .await?;
        hint(ctx, self.run, "step").await
    }
}

#[job(name = "demo.stepped")]
impl Job for Stepped {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        self.line(&ctx, "provision").await?;
        let wait = chrono::Duration::milliseconds(i64::try_from(self.wait_ms).unwrap_or(0));
        // The first time recorded stays: it does not move when `run` starts again.
        ctx.sleep_until("cooling", ctx.state().clock.now() + wait)
            .await?;
        self.line(&ctx, "mailboxes").await?;
        self.line(&ctx, "welcome").await
    }
}

fn callback(run: i64, which: &str) -> Callback {
    Callback {
        run,
        which: which.to_string(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct Params {
    /// How long each job sleeps, or how long [`Stepped`] waits, in milliseconds.
    pub ms: Option<u64>,
    /// A checkbox: the batch's third member dies on purpose.
    pub fail: Option<String>,
}

/// The run's row, in the request's transaction: its number is the one of the channel.
async fn new_run(db: &ScopedDb, kind: &str, total: u32) -> Result<i64, AppError> {
    let now = Sql::now();
    let total = i64::from(total);
    let id: i64 = sql!(
        "INSERT INTO demo_batch_runs (kind, total, created_at) VALUES ({kind}, {total}, {now}) \
         RETURNING id"
    )
    .one(db)
    .await?
    .try_get("", "id")?;
    Ok(id)
}

/// `POST /demo/batch/chain`: three steps and a `catch`, in one transaction with the run's row.
pub async fn chain(
    State(state): State<AppState>,
    db: ScopedDb,
    Form(params): Form<Params>,
) -> Result<Redirect, AppError> {
    let ms = params.ms.unwrap_or(STEP_MS).min(5_000);
    let run = new_run(&db, "chain", 3).await?;
    let step = |label: &str| ChainStep {
        run,
        label: label.to_string(),
        ms,
    };
    state
        .jobs
        .chain_in(
            &db,
            Chain::new()
                .then(step("provision"))
                .then(step("mailboxes"))
                .then(step("welcome"))
                .catch(callback(run, "catch")),
        )
        .await?;
    Ok(Redirect::to(&route!("/demo/batch", run = run)))
}

/// `POST /demo/batch/run`: 50 members with `then`, `catch` and `finally`.
pub async fn run(
    State(state): State<AppState>,
    db: ScopedDb,
    Form(params): Form<Params>,
) -> Result<Redirect, AppError> {
    let ms = params.ms.unwrap_or(ITEM_MS).min(5_000);
    let fail = params.fail.is_some() && state.features.on(BATCH_FAILURE);
    let run = new_run(&db, "batch", ITEMS).await?;
    let made = state
        .jobs
        .batch_in(
            &db,
            Batch::new("demo-batch")
                .add_many((1..=ITEMS).map(|n| Item {
                    run,
                    n,
                    ms,
                    fail: fail && n == 3,
                }))
                .then(callback(run, "then"))
                .catch(callback(run, "catch"))
                .finally(callback(run, "finally")),
        )
        .await?;
    let batch = made.id;
    sql!("UPDATE demo_batch_runs SET batch_id = {batch} WHERE id = {run}")
        .execute(&db)
        .await?;
    Ok(Redirect::to(&route!("/demo/batch", run = run)))
}

/// `POST /demo/batch/steps`: one job in three steps, in one transaction with the run's row.
pub async fn steps(
    State(state): State<AppState>,
    db: ScopedDb,
    Form(params): Form<Params>,
) -> Result<Redirect, AppError> {
    let wait_ms = params.ms.unwrap_or(WAIT_MS).min(5_000);
    let run = new_run(&db, "steps", 3).await?;
    state.jobs.enqueue_in(&db, Stepped { run, wait_ms }).await?;
    Ok(Redirect::to(&route!("/demo/batch", run = run)))
}

#[derive(Deserialize)]
pub struct RunQuery {
    run: Option<i64>,
}

/// `GET /demo/batch`: the three buttons, and the run in `?run=` with its counters.
pub async fn show(
    State(state): State<AppState>,
    v: View,
    Query(query): Query<RunQuery>,
) -> Result<Response, AppError> {
    let Some(id) = query.run else {
        return Ok(v
            .render("demo/batch", serde_json::json!({ "run": null }))
            .into_response());
    };
    let Some(row) = sql!("SELECT kind, total, batch_id FROM demo_batch_runs WHERE id = {id}")
        .optional(&state.db)
        .await?
    else {
        return Err(AppError::NotFound(format!("run {id}")));
    };
    let kind: String = row.try_get("", "kind")?;
    let total: i64 = row.try_get::<i32>("", "total")?.into();
    let batch: Option<String> = row.try_get("", "batch_id")?;
    let lines =
        sql!("SELECT kind, label, outcome FROM demo_batch_log WHERE run = {id} ORDER BY id")
            .all(&state.db)
            .await?;
    let (mut steps, mut callbacks) = (Vec::new(), Vec::new());
    let (mut completed, mut failed) = (0i64, 0i64);
    for line in &lines {
        let line_kind: String = line.try_get("", "kind")?;
        let label: String = line.try_get("", "label")?;
        let outcome: String = line.try_get("", "outcome")?;
        match line_kind.as_str() {
            "step" => steps.push(label),
            "item" if outcome == "ok" => completed += 1,
            "item" => failed += 1,
            _ => callbacks.push(label),
        }
    }
    let ended = callbacks.iter().any(|which| which == "finally")
        || (kind != "batch" && (steps.len() as i64 >= total || !callbacks.is_empty()));
    Ok(v.render(
        "demo/batch",
        serde_json::json!({
            "run": {
                "id": id,
                "kind": kind,
                "total": total,
                "pending": (total - completed - failed).max(0),
                "completed": completed,
                "failed": failed,
                "steps": steps,
                "callbacks": callbacks,
                "batch": batch,
                "ended": ended,
            },
        }),
    )
    .into_response())
}
