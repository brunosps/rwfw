//! R29: the steps of a job. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.
//!
//! Each test writes the `run` of its job as a closure under a name of its own ([`play`]), so what
//! a job does and what the test asserts are read together, and a test may change the code of a job
//! that waits, as a deploy does.

mod groups;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::DateTime;
use groups::{app, command, count, labels, log};
use rwfw_core::clock;
use rwfw_core::jobs::{
    Batch, Chain, Enqueue, Failure, Failures, Job, JobContext, JobDetails, JobError, JobId,
    JobState, job,
};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::TestApp;
use sea_orm::{ConnectionTrait, DatabaseBackend, TransactionTrait};
use serde::{Deserialize, Serialize};

type Run = Pin<Box<dyn Future<Output = Result<(), JobError>> + Send>>;
type Body = Arc<dyn Fn(JobContext) -> Run + Send + Sync>;

static BODIES: LazyLock<Mutex<HashMap<String, Body>>> = LazyLock::new(Mutex::default);

/// What the jobs named `key` do from now on.
fn play<F, Fut>(key: &str, body: F) -> Play
where
    F: Fn(JobContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), JobError>> + Send + 'static,
{
    let body: Body = Arc::new(move |ctx| Box::pin(body(ctx)));
    BODIES.lock().unwrap().insert(key.to_string(), body);
    Play { key: key.into() }
}

async fn act(key: &str, ctx: JobContext) -> Result<(), JobError> {
    let body = BODIES.lock().unwrap()[key].clone();
    body(ctx).await
}

/// The same job under each set of options.
macro_rules! plays {
    ($($(#[$doc:meta])* $type:ident ( $($options:tt)* );)*) => {$(
        $(#[$doc])*
        #[derive(Debug, Serialize, Deserialize)]
        struct $type {
            key: String,
        }

        #[job($($options)*)]
        impl Job for $type {
            async fn run(self, ctx: JobContext) -> Result<(), JobError> {
                act(&self.key, ctx).await
            }
        }
    )*};
}

plays! {
    Play(name = "test.play", attempts = 3, backoff = "10s", backoff_max = "10s");
    OneShot(name = "test.one_shot", attempts = 1);
    Short(name = "test.short", attempts = 3, backoff = "10s", backoff_max = "10s", timeout = "1s");
    Quick(name = "test.quick", attempts = 2, backoff = "10s", backoff_max = "10s", timeout = "1s");
    Expiring(name = "test.expiring", attempts = 1, expire_after = "1h");
    Hidden(name = "test.hidden", attempts = 3, sensitive);
    Active(name = "test.active", unique = "active", key = "{key}");
    Pending(name = "test.waiting", unique = "pending", key = "{key}");
    Debounced(name = "test.debounced", debounce = "1m", key = "{key}");
    Throttled(name = "test.throttled", throttle = "1m", key = "{key}");
}

/// Dies, and its `on_dead` tries a step.
#[derive(Debug, Serialize, Deserialize)]
struct Undone;

#[job(name = "test.undone", attempts = 1)]
impl Job for Undone {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        ctx.step("one", async { Ok(()) }).await?;
        Err(JobError::msg("no"))
    }

    async fn on_dead(self, ctx: JobContext, _failure: Failure) -> Result<(), JobError> {
        let _ = ctx.step("undo", async { Ok(()) }).await;
        Ok(())
    }
}

fn on_postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == DatabaseBackend::Postgres
}

async fn enqueue<J: Job>(app: &TestApp, job: impl Into<Enqueue<J>>) -> JobId {
    app.jobs()
        .handle()
        .enqueue(job)
        .await
        .unwrap()
        .id()
        .unwrap()
}

async fn details(app: &TestApp, id: JobId) -> JobDetails {
    app.jobs().handle().details(id).await.unwrap().unwrap()
}

/// The state, the attempt and the error of a job.
async fn row(app: &TestApp, id: JobId) -> (JobState, i32, String) {
    let job = details(app, id).await;
    let error = job.info().last_error().unwrap_or_default().to_string();
    (job.info().state(), job.info().attempt() as i32, error)
}

/// The backoff of a [`Play`] passes, and what is due runs once.
async fn again(app: &TestApp) {
    app.travel(chrono::Duration::seconds(30));
    app.jobs().run_due().await.assert_ran(1);
}

/// A step that logs its name and gives it back.
async fn logged(ctx: &JobContext, name: &str) -> Result<String, JobError> {
    ctx.step(name, async {
        log(ctx, name).await?;
        Ok(name.to_string())
    })
    .await
}

/// Another worker takes the row: what happens to an attempt whose server froze past its lease.
async fn lose_the_lease(ctx: &JobContext) {
    let (id, past) = (ctx.id().get(), Sql::time(DateTime::UNIX_EPOCH));
    sql!("UPDATE rwfw_jobs SET worker_id = 'gone', lease_until = {past} WHERE id = {id}")
        .execute(&ctx.state().db)
        .await
        .unwrap();
}

// --- going on -----------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn an_attempt_after_a_failure_skips_what_is_done_and_gets_its_value(app: TestApp) {
    let (ones, twos) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (one, two) = (ones.clone(), twos.clone());
    let job = play("skips", move |ctx| {
        let (one, two) = (one.clone(), two.clone());
        async move {
            let first: usize = ctx
                .step("one", async { Ok(one.fetch_add(1, Ordering::SeqCst) + 41) })
                .await?;
            ctx.step("two", async {
                match two.fetch_add(1, Ordering::SeqCst) {
                    0 => Err(JobError::msg("not yet")),
                    _ => log(&ctx, &format!("two after {first}")).await,
                }
            })
            .await
        }
    });
    let id = enqueue(&app, job).await;
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    assert_eq!(
        row(&app, id).await,
        (JobState::Scheduled, 1, "not yet".into())
    );
    assert_eq!(jobs.steps(id).await, ["one"]);
    again(&app).await;
    assert_eq!(row(&app, id).await.0, JobState::Completed);
    assert_eq!(jobs.steps(id).await, ["one", "two"]);
    assert_eq!(labels(&app).await, ["two after 41"]);
    assert_eq!(
        (ones.load(Ordering::SeqCst), twos.load(Ordering::SeqCst)),
        (1, 2)
    );
}

#[rwfw_macros::test(app = app)]
async fn a_timeout_in_the_second_step_goes_on_from_it(app: TestApp) {
    let runs = Arc::new(AtomicUsize::new(0));
    play("slow", move |ctx| {
        let run = runs.fetch_add(1, Ordering::SeqCst);
        async move {
            logged(&ctx, "one").await?;
            ctx.step("two", async {
                log(&ctx, "two").await?;
                if run == 0 {
                    std::future::pending::<()>().await;
                }
                Ok(())
            })
            .await
        }
    });
    let id = enqueue(&app, Short { key: "slow".into() }).await;
    app.jobs().run_due().await.assert_ran(1);
    let (state, attempt, error) = row(&app, id).await;
    assert_eq!((state, attempt), (JobState::Scheduled, 1));
    assert!(error.contains("timed out"), "{error}");
    again(&app).await;
    assert_eq!(row(&app, id).await.0, JobState::Completed);
    let expected: &[&str] = match on_postgres(&app) {
        true => &["one", "two"],
        // Each statement commits by itself on SQLite.
        false => &["one", "two", "two"],
    };
    assert_eq!(labels(&app).await, expected);
}

#[rwfw_macros::test(app = app)]
async fn a_retry_of_a_dead_job_goes_on_after_its_steps(app: TestApp) {
    let broken = Arc::new(AtomicUsize::new(1));
    let flag = broken.clone();
    play("retried", move |ctx| {
        let broken = flag.load(Ordering::SeqCst) == 1;
        async move {
            logged(&ctx, "one").await?;
            if broken {
                return Err(JobError::msg("the service is down"));
            }
            logged(&ctx, "two").await.map(drop)
        }
    });
    let id = enqueue(
        &app,
        OneShot {
            key: "retried".into(),
        },
    )
    .await;
    let jobs = app.jobs();
    assert_eq!(jobs.run_due().await.dead(), 1);
    broken.store(0, Ordering::SeqCst);
    jobs.handle().retry(id).await.unwrap();
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["one", "two"]);
}

/// A deploy in the middle: the name counts, not the order.
#[rwfw_macros::test(app = app)]
async fn new_code_runs_the_steps_whose_names_are_new(app: TestApp) {
    let job = play("deploy", |ctx| async move {
        logged(&ctx, "gone").await?;
        logged(&ctx, "kept").await?;
        logged(&ctx, "old-name").await?;
        Err(JobError::msg("deploy now"))
    });
    let id = enqueue(&app, job).await;
    app.jobs().run_due().await.assert_ran(1);
    play("deploy", |ctx| async move {
        logged(&ctx, "new").await?;
        logged(&ctx, "new-name").await?;
        logged(&ctx, "kept").await.map(drop)
    });
    again(&app).await;
    assert_eq!(row(&app, id).await.0, JobState::Completed);
    assert_eq!(
        labels(&app).await,
        ["gone", "kept", "old-name", "new", "new-name"]
    );
}

// --- what a step writes -------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_step_that_fails_leaves_nothing_even_when_the_code_goes_on(app: TestApp) {
    let job = play("undone", |ctx| async move {
        log(&ctx, "before").await?;
        let failed = ctx
            .step("bad", async {
                log(&ctx, "bad").await?;
                ctx.state()
                    .jobs
                    .enqueue_in(ctx.db(), groups::Record { label: "x".into() })
                    .await
                    .map_err(JobError::fatal)?;
                Err::<(), _>(JobError::msg("refused"))
            })
            .await;
        assert_eq!(failed.unwrap_err().to_string(), "refused");
        logged(&ctx, "good").await.map(drop)
    });
    let id = enqueue(&app, job).await;
    app.jobs()
        .run_due()
        .await
        .assert_ran(1)
        .assert_all_completed();
    assert_eq!(app.jobs().steps(id).await, ["good"]);
    let enqueued = count(&app, "name = 'test.record'").await;
    if on_postgres(&app) {
        assert_eq!(labels(&app).await, ["before", "good"]);
        assert_eq!(enqueued, 0);
    } else {
        assert_eq!(labels(&app).await, ["before", "bad", "good"]);
        assert_eq!(enqueued, 1);
    }
}

/// The step that failed may be tried again by the code, in the same attempt.
#[rwfw_macros::test(app = app)]
async fn the_code_may_try_a_failed_step_again(app: TestApp) {
    let calls = Arc::new(AtomicUsize::new(0));
    let job = play("again", move |ctx| {
        let calls = calls.clone();
        async move {
            loop {
                let call = ctx.step("call", async {
                    match calls.fetch_add(1, Ordering::SeqCst) {
                        0 | 1 => Err(JobError::msg("busy")),
                        n => Ok(n),
                    }
                });
                if let Ok(n) = call.await {
                    return log(&ctx, &format!("call {n}")).await;
                }
            }
        }
    });
    enqueue(&app, job).await;
    app.jobs()
        .run_due()
        .await
        .assert_ran(1)
        .assert_all_completed();
    assert_eq!(labels(&app).await, ["call 2"]);
}

/// What the job wrote before the step stays when the step fails: the step is what fails, not that.
#[rwfw_macros::test(app = app)]
async fn what_was_written_before_the_step_commits_first(app: TestApp) {
    let job = play("before", |ctx| async move {
        log(&ctx, "before").await?;
        ctx.step("bad", async {
            Err::<(), _>(JobError::fatal(anyhow::anyhow!("no")))
        })
        .await
    });
    enqueue(&app, job).await;
    assert_eq!(app.jobs().run_due().await.dead(), 1);
    assert_eq!(labels(&app).await, ["before"]);
}

#[rwfw_macros::test(app = app)]
async fn an_attempt_that_lost_its_lease_records_nothing_more(app: TestApp) {
    let runs = Arc::new(AtomicUsize::new(0));
    let job = play("lost", move |ctx| {
        let run = runs.fetch_add(1, Ordering::SeqCst);
        async move {
            logged(&ctx, "one").await?;
            if run == 0 {
                lose_the_lease(&ctx).await;
            }
            // Swallowed: the job must not complete for it.
            let _ = logged(&ctx, "two").await;
            let _ = logged(&ctx, "three").await;
            Ok(())
        }
    });
    let id = enqueue(&app, job).await;
    let jobs = app.jobs();
    let ran = jobs.run_due().await;
    assert_eq!((ran.len(), ran.completed()), (1, 0));
    assert_eq!(row(&app, id).await.0, JobState::Running);
    assert_eq!(jobs.steps(id).await, ["one"]);
    if on_postgres(&app) {
        assert_eq!(labels(&app).await, ["one"]);
    } else {
        assert_eq!(labels(&app).await, ["one", "two"], "`three` never began");
    }
    jobs.maintain().await;
    again(&app).await;
    assert_eq!(row(&app, id).await.0, JobState::Completed);
    assert_eq!(jobs.steps(id).await, ["one", "two", "three"]);
}

/// The transaction the job had open is somebody else's row now: it does not commit either.
#[rwfw_macros::test(app = app)]
async fn a_lost_attempt_does_not_commit_what_it_had_open(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let job = play("lost-open", |ctx| async move {
        logged(&ctx, "one").await?;
        log(&ctx, "open").await?;
        lose_the_lease(&ctx).await;
        logged(&ctx, "two").await.map(drop)
    });
    let id = enqueue(&app, job).await;
    app.jobs().run_due().await;
    assert_eq!(app.jobs().steps(id).await, ["one"]);
    assert_eq!(labels(&app).await, ["one"]);
}

#[rwfw_macros::test(app = app)]
async fn a_step_left_halfway_is_a_failure_the_code_cannot_hide(app: TestApp) {
    let runs = Arc::new(AtomicUsize::new(0));
    let job = play("halfway", move |ctx| {
        let run = runs.fetch_add(1, Ordering::SeqCst);
        async move {
            let slow = ctx.step("slow", async {
                log(&ctx, "slow").await?;
                if run == 0 {
                    std::future::pending::<()>().await;
                }
                Ok(())
            });
            let _ = tokio::time::timeout(Duration::from_millis(200), slow).await;
            let _ = logged(&ctx, "next").await;
            Ok(())
        }
    });
    let id = enqueue(&app, job).await;
    app.jobs().run_due().await.assert_ran(1);
    let (state, attempt, error) = row(&app, id).await;
    assert_eq!((state, attempt), (JobState::Scheduled, 1));
    assert!(error.contains("step `slow` was left halfway"), "{error}");
    let left = if on_postgres(&app) { 0 } else { 1 };
    assert_eq!(labels(&app).await.len(), left);
    again(&app).await;
    assert_eq!(app.jobs().steps(id).await, ["slow", "next"]);
}

#[rwfw_macros::test(app = app)]
async fn the_idempotency_key_is_of_the_step_and_the_same_in_every_attempt(app: TestApp) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let keys = seen.clone();
    let job = play("keys", move |ctx| {
        let keys = keys.clone();
        async move {
            let note = |key: String| {
                keys.lock().unwrap().push(key);
                keys.lock().unwrap().len()
            };
            ctx.step("one", async { Ok(note(ctx.idempotency_key())) })
                .await?;
            ctx.step("two", async {
                match note(ctx.idempotency_key()) {
                    2 => Err(JobError::msg("the answer was lost")),
                    n => Ok(n),
                }
            })
            .await?;
            note(ctx.idempotency_key());
            Ok(())
        }
    });
    let id = enqueue(&app, job).await;
    app.jobs().run_due().await.assert_ran(1);
    again(&app).await;
    let base = format!("test.play:{id}");
    let (one, two) = (format!("{base}:one"), format!("{base}:two"));
    assert_eq!(*seen.lock().unwrap(), [one, two.clone(), two, base]);
}

// --- sleeping -----------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_sleep_gives_the_slot_back_until_the_first_time_it_was_given(app: TestApp) {
    app.freeze();
    let start = app.clock().now();
    let failed = Arc::new(AtomicUsize::new(0));
    let job = play("sleeps", move |ctx| {
        let failed = failed.clone();
        async move {
            logged(&ctx, "one").await?;
            if failed.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(JobError::msg("once"));
            }
            ctx.sleep_until("nap", clock::now() + chrono::Duration::days(3))
                .await?;
            logged(&ctx, "two").await.map(drop)
        }
    });
    let id = enqueue(&app, job).await;
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    assert_eq!(
        jobs.handle()
            .failures(Failures::retrying())
            .await
            .unwrap()
            .len(),
        1
    );
    app.travel(chrono::Duration::minutes(1));
    jobs.run_due().await.assert_ran(1);

    // It waits, holds nothing, and is not a failure.
    assert_eq!(row(&app, id).await, (JobState::Scheduled, 0, String::new()));
    assert_eq!(
        count(&app, "worker_id IS NULL AND lease_until IS NULL").await,
        1
    );
    assert!(
        jobs.handle()
            .failures(Failures::retrying())
            .await
            .unwrap()
            .is_empty()
    );
    let until = details(&app, id).await.steps()[1].until().unwrap();
    assert_eq!(
        until,
        start + chrono::Duration::minutes(1) + chrono::Duration::days(3)
    );

    // Woken before the time, it sleeps again until the same one.
    app.travel(chrono::Duration::days(1));
    jobs.run_due().await.assert_ran(0);
    let now = Sql::time(app.clock().now());
    sql!("UPDATE rwfw_jobs SET run_at = {now}")
        .execute(app.db())
        .await
        .unwrap();
    jobs.run_due().await.assert_ran(1);
    assert_eq!(row(&app, id).await.0, JobState::Scheduled);
    assert_eq!(details(&app, id).await.steps()[1].until(), Some(until));

    // No worker was up at the time: it runs when one is.
    app.travel(chrono::Duration::days(9));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["one", "two"]);
    assert_eq!(jobs.steps(id).await, ["one", "nap", "two"]);
}

#[rwfw_macros::test(app = app)]
async fn a_time_in_the_past_does_not_wait(app: TestApp) {
    let job = play("past", |ctx| async move {
        log(&ctx, "before").await?;
        ctx.sleep_until("nap", clock::now() - chrono::Duration::days(1))
            .await?;
        logged(&ctx, "after").await.map(drop)
    });
    let id = enqueue(&app, job).await;
    app.jobs()
        .run_due()
        .await
        .assert_ran(1)
        .assert_all_completed();
    assert_eq!(labels(&app).await, ["before", "after"]);
    assert_eq!(app.jobs().steps(id).await, ["nap", "after"]);
}

/// What the job wrote before a sleep commits with it, once.
#[rwfw_macros::test(app = app)]
async fn what_was_written_before_a_sleep_stays(app: TestApp) {
    let job = play("write-sleep", |ctx| async move {
        logged(&ctx, "one").await?;
        log(&ctx, "loose").await?;
        ctx.sleep_until("nap", clock::now() + chrono::Duration::days(1))
            .await
    });
    enqueue(&app, job).await;
    app.jobs().run_due().await.assert_ran(1);
    assert_eq!(labels(&app).await, ["one", "loose"]);
}

/// One job at a time in the queue: a sleep that held the slot would stop the other.
async fn one_slot() -> TestApp {
    groups::boot(TestApp::builder().config("jobs.concurrency", 1)).await
}

#[rwfw_macros::test(app = one_slot)]
async fn others_run_while_a_job_sleeps(app: TestApp) {
    let sleeps = play("other-sleeps", |ctx| async move {
        ctx.sleep_until("nap", clock::now() + chrono::Duration::days(1))
            .await
    });
    let id = enqueue(&app, sleeps).await;
    let jobs = app.jobs();
    let worker = jobs.start_worker().await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while jobs.steps(id).await.is_empty() || row(&app, id).await.0 != JobState::Scheduled {
        assert!(std::time::Instant::now() < deadline, "it never slept");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    enqueue(
        &app,
        groups::Record {
            label: "other".into(),
        },
    )
    .await;
    while labels(&app).await.is_empty() {
        assert!(std::time::Instant::now() < deadline, "the other never ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let released = worker.shutdown(Duration::from_secs(2)).await;
    assert!(
        released.is_empty(),
        "a job that sleeps runs nowhere: {released:?}"
    );
}

#[rwfw_macros::test(app = app)]
async fn a_job_that_started_its_steps_no_longer_expires(app: TestApp) {
    let broken = Arc::new(AtomicUsize::new(1));
    let flag = broken.clone();
    play("expires", move |ctx| {
        let broken = flag.load(Ordering::SeqCst) == 1;
        async move {
            ctx.sleep_until("nap", ctx.enqueued_at() + chrono::Duration::days(3))
                .await?;
            if broken {
                return Err(JobError::msg("dies once"));
            }
            logged(&ctx, "one").await.map(drop)
        }
    });
    let id = enqueue(
        &app,
        Expiring {
            key: "expires".into(),
        },
    )
    .await;
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    app.travel(chrono::Duration::days(4));
    jobs.maintain().await;
    assert_eq!(jobs.run_due().await.dead(), 1);
    assert_eq!(row(&app, id).await.2, "dies once");
    broken.store(0, Ordering::SeqCst);
    jobs.handle().retry(id).await.unwrap();
    app.travel(chrono::Duration::hours(2));
    jobs.maintain().await;
    jobs.run_due().await.assert_ran(1).assert_all_completed();
}

#[rwfw_macros::test(app = app)]
async fn unique_active_keeps_its_key_through_the_sleep(app: TestApp) {
    play("held", |ctx| async move {
        ctx.sleep_until("nap", clock::now() + chrono::Duration::days(3))
            .await
    });
    let id = enqueue(&app, Active { key: "held".into() }).await;
    app.jobs().run_due().await.assert_ran(1);
    let second = app
        .jobs()
        .handle()
        .enqueue(Active { key: "held".into() })
        .await
        .unwrap();
    assert!(!second.is_new());
    assert_eq!(second.id(), Some(id));
    assert_eq!(count(&app, "name = 'test.active'").await, 1);
}

// --- the counts ---------------------------------------------------------------------------------

/// Three attempts for each step, and not for the job: how many runs until it dies.
#[rwfw_macros::test(app = app)]
async fn the_attempts_count_by_step(app: TestApp) {
    for (key, broken, expected) in [("first", 1, 3), ("third", 3, 4)] {
        let runs = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (counter, attempts) = (runs.clone(), seen.clone());
        let job = play(key, move |ctx| {
            let run = counter.fetch_add(1, Ordering::SeqCst);
            let attempts = attempts.clone();
            async move {
                for step in 1..=3 {
                    // The third step is reached in the second run: the first fails before it.
                    let fails = step == broken || (broken == 3 && run == 0 && step == 1);
                    ctx.step(format!("step:{step}"), async {
                        match fails {
                            true => Err(JobError::msg(format!("step {step}"))),
                            false => Ok(()),
                        }
                    })
                    .await
                    .inspect_err(|_| {
                        let last = ctx.is_last_attempt();
                        attempts.lock().unwrap().push((ctx.attempt(), last));
                    })?;
                }
                Ok(())
            }
        });
        let id = enqueue(&app, job).await;
        for _ in 0..10 {
            app.jobs().run_due().await;
            app.travel(chrono::Duration::seconds(30));
        }
        assert_eq!(row(&app, id).await.0, JobState::Dead);
        assert_eq!(runs.load(Ordering::SeqCst), expected, "{key}");
        let tail = [(1, false), (2, false), (3, true)];
        assert!(seen.lock().unwrap().ends_with(&tail), "{seen:?}");
    }
}

/// The last attempt ends while its record is on the way: the step may be in the row, so the job
/// gets one attempt more, and one only.
#[rwfw_macros::test(app = app)]
async fn a_record_without_an_answer_is_worth_one_attempt_past_the_last(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let runs = Arc::new(AtomicUsize::new(0));
    play("no-answer", move |ctx| {
        let run = runs.fetch_add(1, Ordering::SeqCst);
        async move {
            if run != 1 {
                return Err(JobError::msg("again"));
            }
            ctx.step("one", async {
                // Someone else has the row until after the timeout: the record waits for it.
                let tx = ctx.state().db.begin().await?;
                let id = ctx.id().get();
                sql!("SELECT id FROM rwfw_jobs WHERE id = {id} FOR UPDATE")
                    .one(&tx)
                    .await?;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    let _ = tx.rollback().await;
                });
                Ok(())
            })
            .await
        }
    });
    let id = enqueue(
        &app,
        Quick {
            key: "no-answer".into(),
        },
    )
    .await;
    app.jobs().run_due().await.assert_ran(1);
    // The second of two.
    again(&app).await;
    let (state, _, error) = row(&app, id).await;
    assert_eq!(state, JobState::Scheduled, "{error}");
    assert!(error.contains("timed out"), "{error}");
    again(&app).await;
    assert_eq!(row(&app, id).await.0, JobState::Dead);
}

/// `jobs.max_losses` is 3: without progress the third crash kills the job.
#[rwfw_macros::test(app = app)]
async fn crashes_with_progress_between_them_do_not_add_up(app: TestApp) {
    let runs = Arc::new(AtomicUsize::new(0));
    let job = play("crashes", move |ctx| {
        let run = runs.fetch_add(1, Ordering::SeqCst);
        async move {
            for step in 0..=run {
                logged(&ctx, &format!("step:{step}")).await?;
            }
            if run < 5 {
                lose_the_lease(&ctx).await;
            }
            Ok(())
        }
    });
    let id = enqueue(&app, job).await;
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    for _ in 0..5 {
        assert_eq!(row(&app, id).await.0, JobState::Running);
        jobs.maintain().await;
        again(&app).await;
    }
    assert_eq!(row(&app, id).await.0, JobState::Completed);
    assert_eq!(labels(&app).await.len(), 6, "each step once");
}

// --- the end that is decided inside -------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_sleep_the_code_ignores_still_sleeps(app: TestApp) {
    let job = play("ignored", |ctx| async move {
        let _ = ctx
            .sleep_until("nap", clock::now() + chrono::Duration::days(1))
            .await;
        let _ = logged(&ctx, "two").await;
        Ok(())
    });
    let id = enqueue(&app, job).await;
    app.jobs().run_due().await.assert_ran(1);
    assert_eq!(row(&app, id).await, (JobState::Scheduled, 0, String::new()));
    assert!(labels(&app).await.is_empty());
    app.travel(chrono::Duration::days(2));
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["two"]);
}

#[rwfw_macros::test(app = app)]
async fn a_shutdown_the_code_ignores_gives_the_job_back(app: TestApp) {
    let started = Arc::new(AtomicUsize::new(0));
    let flag = started.clone();
    let job = play("shutdown", move |ctx| {
        let first = flag.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            ctx.step("one", async {
                if first {
                    ctx.cancelled().await;
                }
                log(&ctx, "one").await
            })
            .await?;
            let _ = logged(&ctx, "two").await;
            Ok(())
        }
    });
    let id = enqueue(&app, job).await;
    let jobs = app.jobs();
    let worker = jobs.start_worker().await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while started.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "it never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    worker.shutdown(Duration::from_secs(5)).await;
    // The step that ran was recorded, the next did not begin, and no attempt was spent.
    assert_eq!(row(&app, id).await.1, 0);
    assert_eq!(jobs.steps(id).await, ["one"]);
    app.travel(chrono::Duration::seconds(60));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(labels(&app).await, ["one", "two"]);
}

#[rwfw_macros::test(app = app)]
async fn a_cancel_between_two_steps_ends_the_job_there(app: TestApp) {
    let job = play("cancelled", |ctx| async move {
        logged(&ctx, "one").await?;
        let asked = ctx
            .state()
            .jobs
            .cancel_in(&ctx.state().db, ctx.id())
            .await
            .map_err(JobError::fatal)?;
        assert!(asked);
        // The record of this one is what finds the request.
        logged(&ctx, "two").await?;
        let _ = logged(&ctx, "three").await;
        Ok(())
    });
    let id = enqueue(&app, job).await;
    assert_eq!(app.jobs().run_due().await.cancelled(), 1);
    assert_eq!(row(&app, id).await.0, JobState::Cancelled);
    assert_eq!(labels(&app).await, ["one", "two"]);
    assert_eq!(app.jobs().steps(id).await, ["one", "two"]);
}

// --- what is refused ----------------------------------------------------------------------------

/// Runs `body`, ignoring what it gives, and says why the job died.
async fn refused<F, Fut>(app: &TestApp, key: &str, body: F) -> String
where
    F: Fn(JobContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let job = play(key, move |ctx| {
        let body = body(ctx);
        async move {
            body.await;
            Ok(())
        }
    });
    let id = enqueue(app, job).await;
    assert_eq!(app.jobs().run_due().await.dead(), 1, "{key}");
    row(app, id).await.2
}

/// Goes to JSON under a name it does not read back.
#[derive(Serialize, Deserialize)]
struct OneWay {
    #[serde(rename(serialize = "shown"))]
    secret: u32,
}

async fn nothing(ctx: &JobContext, name: &str) {
    let _ = ctx.step(name, async { Ok(()) }).await;
}

#[rwfw_macros::test(app = app)]
async fn a_mistake_of_the_code_kills_the_job_with_the_reason(app: TestApp) {
    let error = refused(&app, "bad-name", |ctx| async move {
        nothing(&ctx, "Send Mail").await;
    })
    .await;
    assert!(
        error.contains("`Send Mail` is not a step's name"),
        "{error}"
    );

    let error = refused(&app, "twice", |ctx| async move {
        nothing(&ctx, "mail").await;
        nothing(&ctx, "mail").await;
    })
    .await;
    assert!(error.contains("two steps are named `mail`"), "{error}");

    let error = refused(&app, "nested", |ctx| async move {
        let _ = ctx
            .step("outer", async {
                let _ = log(&ctx, "outer").await;
                nothing(&ctx, "inner").await;
                Ok(())
            })
            .await;
    })
    .await;
    assert!(
        error.contains("`inner` began while step `outer` runs"),
        "{error}"
    );

    let error = refused(&app, "sleep-inside", |ctx| async move {
        let _ = ctx
            .step("outer", async {
                let _ = ctx.sleep_until("nap", clock::now()).await;
                Ok(())
            })
            .await;
    })
    .await;
    assert!(
        error.contains("`nap` began while step `outer` runs"),
        "{error}"
    );

    let error = refused(&app, "parallel", |ctx| async move {
        let slow = ctx.step("a", async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(())
        });
        let _ = tokio::join!(slow, nothing(&ctx, "b"));
    })
    .await;
    assert!(error.contains("`b` began while step `a` runs"), "{error}");

    for (key, commit) in [("commit", true), ("rollback", false)] {
        let error = refused(&app, key, move |ctx| async move {
            let _ = ctx
                .step("one", async {
                    let _ = log(&ctx, "inside").await;
                    let ended = match commit {
                        true => ctx.db().commit().await,
                        false => ctx.db().rollback().await,
                    };
                    assert!(ended.is_err());
                    Ok(())
                })
                .await;
        })
        .await;
        assert!(
            error.contains("step `one` called commit() or rollback()"),
            "{error}"
        );
    }

    let error = refused(&app, "too-big", |ctx| async move {
        let _ = ctx
            .step("big", async {
                let _ = log(&ctx, "big").await;
                Ok("x".repeat(70_000))
            })
            .await;
    })
    .await;
    assert!(
        error.contains("jobs.max_args_bytes") && error.contains("`big`"),
        "{error}"
    );

    let error = refused(&app, "one-way", |ctx| async move {
        let _ = ctx
            .step("one-way", async { Ok(OneWay { secret: 7 }) })
            .await;
    })
    .await;
    assert!(
        error.contains("`one-way` gave does not read back"),
        "{error}"
    );
    assert!(!error.contains("shown"), "{error}");

    // None of them left a record, nor what it wrote.
    assert_eq!(
        count(&app, "name = 'test.play' AND steps IS NOT NULL").await,
        1
    );
    if on_postgres(&app) {
        assert!(labels(&app).await.is_empty(), "{:?}", labels(&app).await);
    }
}

/// `jsonb` takes no \0: another attempt would do the work again for the same answer.
#[rwfw_macros::test(app = app)]
async fn a_value_the_database_never_takes_kills_the_job(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    for (key, writes) in [("zero", false), ("zero-open", true)] {
        let error = refused(&app, key, move |ctx| async move {
            let _ = ctx
                .step("text", async {
                    if writes {
                        log(&ctx, "text").await?;
                    }
                    Ok("a\0b".to_string())
                })
                .await;
        })
        .await;
        assert!(
            error.contains("does not keep what step `text` gave"),
            "{error}"
        );
    }
    assert!(labels(&app).await.is_empty());
}

/// A step in a task nobody waited for: what it wrote went with the attempt, so it is not recorded.
#[rwfw_macros::test(app = app)]
async fn a_step_that_outlives_the_run_records_nothing(app: TestApp) {
    let job = play("outlives", |ctx| async move {
        let (task, started) = (ctx.clone(), Arc::new(tokio::sync::Notify::new()));
        let begun = started.clone();
        tokio::spawn(async move {
            let _ = task
                .step("late", async {
                    begun.notify_one();
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    Ok(())
                })
                .await;
        });
        started.notified().await;
        Ok(())
    });
    let id = enqueue(&app, job).await;
    app.jobs().run_due().await.assert_ran(1);
    let (state, _, error) = row(&app, id).await;
    assert_eq!(state, JobState::Scheduled);
    assert!(error.contains("step `late` was left halfway"), "{error}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(app.jobs().steps(id).await.is_empty());
}

/// On Postgres the commit of the step would only release the savepoint.
#[rwfw_macros::test(app = app)]
async fn a_step_inside_an_open_transaction_is_refused(app: TestApp) {
    if !on_postgres(&app) {
        return;
    }
    let error = refused(&app, "around-step", |ctx| async move {
        let around = ctx.db().begin().await.unwrap();
        nothing(&ctx, "one").await;
        drop(around);
    })
    .await;
    assert!(error.contains("ctx.db().begin() still open"), "{error}");
    let error = refused(&app, "around-sleep", |ctx| async move {
        // What came before goes too, though the job commits what it opened.
        let _ = log(&ctx, "before").await;
        let around = ctx.db().begin().await.unwrap();
        let _ = ctx.sleep_until("nap", clock::now()).await;
        // Nor does it write on through what it opened, one statement at a time.
        for _ in 0..2 {
            let after = sql!("INSERT INTO job_log (label) VALUES ('after')")
                .execute(&around)
                .await;
            assert!(after.is_err());
        }
        let _ = around.commit().await;
    })
    .await;
    assert!(error.contains("ctx.db().begin() still open"), "{error}");
    assert_eq!(count(&app, "steps IS NOT NULL").await, 0);
    assert!(labels(&app).await.is_empty(), "{:?}", labels(&app).await);

    // Opened and closed in the step, it is the step's.
    let job = play("within", |ctx| async move {
        ctx.step("one", async {
            let tx = ctx.db().begin().await?;
            sql!("INSERT INTO job_log (label) VALUES ('within')")
                .execute(&tx)
                .await?;
            tx.commit().await?;
            Ok(())
        })
        .await
    });
    enqueue(&app, job).await;
    app.jobs()
        .run_due()
        .await
        .assert_ran(1)
        .assert_all_completed();
    assert_eq!(labels(&app).await, ["within"]);
}

#[rwfw_macros::test(app = app)]
async fn a_rule_that_changes_a_waiting_job_takes_no_steps(app: TestApp) {
    async fn why<J: Job>(app: &TestApp, job: J) -> String {
        let id = enqueue(app, job).await;
        app.travel(chrono::Duration::minutes(5));
        assert_eq!(app.jobs().run_due().await.dead(), 1);
        row(app, id).await.2
    }
    play("ruled", |ctx| async move {
        nothing(&ctx, "one").await;
        Ok(())
    });
    let key = || "ruled".to_string();
    for (error, rule) in [
        (
            why(&app, Pending { key: key() }).await,
            "unique = \"pending\"",
        ),
        (why(&app, Debounced { key: key() }).await, "debounce"),
        (why(&app, Throttled { key: key() }).await, "throttle"),
    ] {
        assert!(
            error.contains(&format!("a job with {rule} takes no steps")),
            "{error}"
        );
    }
}

#[rwfw_macros::test(app = app)]
async fn on_dead_takes_no_steps(app: TestApp) {
    enqueue(&app, Undone).await;
    let jobs = app.jobs();
    assert_eq!(jobs.run_due().await.dead(), 1);
    app.travel(chrono::Duration::seconds(30));
    assert_eq!(jobs.run_due().await.dead(), 1);
    assert_eq!(
        count(&app, "last_error LIKE '%on_dead takes no steps%'").await,
        1
    );
}

#[rwfw_macros::test(app = app)]
async fn a_value_the_new_code_does_not_read_fails_without_showing_it(app: TestApp) {
    let job = play("changed-type", |ctx| async move {
        ctx.step("token", async { Ok("hunter2".to_string()) })
            .await?;
        Err(JobError::msg("deploy now"))
    });
    let id = enqueue(&app, job).await;
    app.jobs().run_due().await.assert_ran(1);
    play("changed-type", |ctx| async move {
        let _: u32 = ctx.step("token", async { panic!("it ran again") }).await?;
        Ok(())
    });
    again(&app).await;
    let (state, _, error) = row(&app, id).await;
    assert_eq!(
        state,
        JobState::Scheduled,
        "a failure as any other: {error}"
    );
    assert!(
        error.contains("`token`") && !error.contains("hunter2"),
        "{error}"
    );

    // A step where there was a sleep, and the other way.
    play("changed-type", |ctx| async move {
        ctx.sleep_until("token", clock::now()).await
    });
    again(&app).await;
    let (state, _, error) = row(&app, id).await;
    assert_eq!(state, JobState::Dead);
    assert!(error.contains("step `token`"), "{error}");
}

// --- with the rest ------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_values_of_a_sensitive_job_never_show_and_go_with_it(app: TestApp) {
    let (logs, _guard) = Logs::capture();
    play("hidden", |ctx| async move {
        ctx.step("token", async { Ok("hunter2".to_string()) })
            .await?;
        ctx.sleep_until("nap", clock::now() + chrono::Duration::days(1))
            .await
    });
    let id = enqueue(
        &app,
        Hidden {
            key: "hidden".into(),
        },
    )
    .await;
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    let with_value = "CAST(steps AS TEXT) LIKE '%hunter2%'";
    assert_eq!(count(&app, with_value).await, 1);
    let show = command(&app, &["jobs:show", &id.to_string()])
        .await
        .unwrap();
    let line = show
        .lines()
        .find(|line| line.trim_start().starts_with("steps"));
    let line = line.unwrap_or_else(|| panic!("{show}"));
    assert!(
        line.contains("token (") && line.contains("nap (until "),
        "{line}"
    );
    assert!(!show.contains("hunter2"), "{show}");
    app.travel(chrono::Duration::days(2));
    jobs.run_due().await.assert_ran(1).assert_all_completed();
    assert_eq!(count(&app, "steps IS NOT NULL").await, 0);

    // Dead, and cancelled while it slept.
    play("hidden", |ctx| async move {
        ctx.step("token", async { Ok("hunter2".to_string()) })
            .await?;
        Err(JobError::fatal(anyhow::anyhow!("no")))
    });
    enqueue(
        &app,
        Hidden {
            key: "hidden".into(),
        },
    )
    .await;
    assert_eq!(jobs.run_due().await.dead(), 1);
    play("hidden", |ctx| async move {
        ctx.step("token", async { Ok("hunter2".to_string()) })
            .await?;
        ctx.sleep_until("nap", clock::now() + chrono::Duration::days(1))
            .await
    });
    let id = enqueue(
        &app,
        Hidden {
            key: "hidden".into(),
        },
    )
    .await;
    jobs.run_due().await.assert_ran(1);
    assert_eq!(count(&app, with_value).await, 1);
    assert!(jobs.handle().cancel_in(app.db(), id).await.unwrap());
    assert_eq!(count(&app, "steps IS NOT NULL").await, 0);

    let logs = logs.text();
    assert!(logs.contains("step recorded"), "{logs}");
    assert!(!logs.contains("hunter2"), "{logs}");
}

/// The logs of this test's thread, while the guard lives: as in `schedule.rs`.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Logs {
    fn capture() -> (Logs, tracing::subscriber::DefaultGuard) {
        // With a single subscriber alive, `tracing` asks only the first thread that gets to a
        // line whether someone listens; a second one makes it ask them all.
        static SECOND: LazyLock<tracing::Dispatch> =
            LazyLock::new(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new()));
        LazyLock::force(&SECOND);
        let logs = Logs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        (logs, tracing::subscriber::set_default(subscriber))
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[rwfw_macros::test(app = app)]
async fn a_chain_and_a_batch_wait_for_a_job_that_sleeps(app: TestApp) {
    let sleeps = || {
        play("grouped", |ctx| async move {
            ctx.sleep_until("nap", ctx.enqueued_at() + chrono::Duration::days(1))
                .await?;
            logged(&ctx, "slept").await.map(drop)
        })
    };
    let after = |label: &str| groups::Step {
        label: label.into(),
    };
    let handle = app.jobs().handle().clone();
    let tx = rwfw_core::scope::Scope::new()
        .begin(app.db())
        .await
        .unwrap();
    handle
        .chain_in(&tx, Chain::new().then(sleeps()).then(after("chained")))
        .await
        .unwrap();
    let batch = handle
        .batch_in(
            &tx,
            Batch::new("night").add(sleeps()).then(after("batched")),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(2);
    jobs.assert_batch_open(&batch.id).await;
    assert!(labels(&app).await.is_empty());
    app.travel(chrono::Duration::days(2));
    jobs.drain().await.assert_all_completed();
    jobs.assert_batch_finished(&batch.id).await;
    let mut done = labels(&app).await;
    done.sort();
    assert_eq!(
        done,
        ["batched@-:false", "chained@1/0:false", "slept", "slept"]
    );
}

#[rwfw_macros::test(app = app)]
async fn the_worker_does_not_start_without_the_column(app: TestApp) {
    app.db()
        .execute_unprepared("ALTER TABLE rwfw_jobs DROP COLUMN steps")
        .await
        .unwrap();
    let error = match rwfw_core::jobs::Worker::start(app.state().clone()).await {
        Ok(_) => panic!("it started"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("steps") && error.contains("`migrate`"),
        "{error}"
    );
}

/// A job without steps writes nothing of them, and its key is the one it always had.
#[rwfw_macros::test(app = app)]
async fn a_job_without_steps_is_as_before(app: TestApp) {
    let job = play("plain", |ctx| async move {
        log(&ctx, &ctx.idempotency_key()).await
    });
    let id = enqueue(&app, job).await;
    app.jobs()
        .run_due()
        .await
        .assert_ran(1)
        .assert_all_completed();
    assert_eq!(labels(&app).await, [format!("test.play:{id}")]);
    assert_eq!(count(&app, "steps IS NOT NULL").await, 0);
}
