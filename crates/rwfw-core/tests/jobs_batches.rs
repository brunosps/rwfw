//! R28: batches of jobs, and the volume of `enqueue_many_in` that comes with them. SQLite by
//! default; Postgres with `RWFW_TEST_DATABASE_URL`.

mod groups;

use groups::*;
use rwfw_core::jobs::Worker;
use rwfw_core::scope::Scope;
use rwfw_core::sql::sql;
use rwfw_core::testing::TestApp;
use sea_orm::ConnectionTrait;

/// 5000 jobs go in as several statements of one transaction: the rows are checked, not
/// `drain()`, which stops at 1000.
#[rwfw_macros::test(app = app)]
async fn five_thousand_jobs_go_in_together(app: TestApp) {
    let jobs = app.jobs();
    let tx = Scope::new().begin(app.db()).await.unwrap();
    let results = jobs
        .handle()
        .enqueue_many_in(
            &tx,
            (0..5000).map(|n| Record {
                label: format!("{n}"),
            }),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(results.len(), 5000);
    assert!(results.iter().all(|result| result.is_new()));
    assert_eq!(
        count(&app, "name = 'test.record' AND state = 'available'").await,
        5000
    );
    let row = sql!("SELECT COUNT(DISTINCT args) AS d FROM rwfw_jobs")
        .one(app.db())
        .await
        .unwrap();
    assert_eq!(row.try_get::<i64>("", "d").unwrap(), 5000);
    // The results follow the order given: the id of each is the row of its own args.
    let rows = sql!("SELECT id, args FROM rwfw_jobs ORDER BY id")
        .all(app.db())
        .await
        .unwrap();
    for (n, (row, result)) in rows.iter().zip(&results).enumerate() {
        let args = row
            .try_get::<serde_json::Value>("", "args")
            .map(|args| args.to_string())
            .or_else(|_| row.try_get::<String>("", "args"))
            .unwrap();
        assert!(args.contains(&format!("\"{n}\"")), "{n}: {args}");
        let id = JobId(row.try_get("", "id").unwrap());
        assert!(matches!(result, Enqueued::New(new) if *new == id), "{n}");
    }
}

/// A list goes in as one statement, and each job keeps its own time and state.
#[rwfw_macros::test(app = app)]
async fn a_list_keeps_what_each_job_asked_for(app: TestApp) {
    let tx = Scope::new().begin(app.db()).await.unwrap();
    let job = |label: &str| {
        Enqueue::new(Record {
            label: label.into(),
        })
    };
    let hour = std::time::Duration::from_secs(3600);
    app.jobs()
        .handle()
        .enqueue_many_in(
            &tx,
            [
                job("now"),
                job("later").delay(hour),
                job("short").expire_after(hour),
            ],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for (label, asked) in [
        ("now", "state = 'available' AND expires_at IS NULL"),
        (
            "later",
            "state = 'scheduled' AND expires_at IS NULL AND run_at > created_at",
        ),
        (
            "short",
            "state = 'available' AND expires_at > run_at AND expire_after_ms = 3600000",
        ),
    ] {
        let text = if postgres(&app) { "args::text" } else { "args" };
        assert_eq!(
            count(&app, &format!("{text} LIKE '%{label}%' AND {asked}")).await,
            1,
            "{label}"
        );
    }
}

/// On the pool the slices still make one transaction: a rolled back caller leaves none.
#[rwfw_macros::test(app = app)]
async fn a_sliced_enqueue_rolls_back_with_its_transaction(app: TestApp) {
    let jobs = app.jobs();
    let tx = Scope::new().begin(app.db()).await.unwrap();
    jobs.handle()
        .enqueue_many_in(
            &tx,
            (0..2500).map(|n| Record {
                label: format!("{n}"),
            }),
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    if postgres(&app) {
        assert_eq!(count(&app, "true").await, 0);
    }
}

/// The worker does not start on a schema without R28's table.
#[rwfw_macros::test(app = app)]
async fn the_worker_refuses_a_schema_without_the_batches_table(app: TestApp) {
    sql!("DROP TABLE rwfw_job_batches")
        .execute(app.db())
        .await
        .unwrap();
    let Err(error) = Worker::start(app.state().clone()).await else {
        panic!("the worker started on an old schema");
    };
    let text = format!("{error:#}");
    assert!(text.contains("run the app's `migrate`"), "{text}");
}

use rwfw_core::jobs::{Batch, Chain, Enqueue, Enqueued, JobId, QueueError};

async fn start(app: &TestApp, batch: Batch) -> rwfw_core::jobs::BatchEnqueued {
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    let result = app.jobs().handle().batch_in(&tx, batch).await.unwrap();
    tx.commit().await.unwrap();
    result
}

fn rows(
    total: i64,
    pending: i64,
    completed: i64,
    failed: i64,
    cancelled: i64,
    finished: bool,
) -> Row {
    Row {
        total,
        pending,
        completed,
        failed,
        cancelled,
        finished,
        cancel_asked: false,
        caught: failed > 0,
    }
}

#[rwfw_macros::test(app = app)]
async fn then_and_finally_run_once_when_every_member_completes(app: TestApp) {
    let made = start(
        &app,
        Batch::new("import-1")
            .add_many((0..5).map(|n| note(&format!("m{n}"))))
            .then(note("then"))
            .catch(note("catch"))
            .finally(note("finally")),
    )
    .await;
    assert_eq!((made.added, made.duplicates), (5, 0));
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(5, 5, 0, 0, 0, false)
    );
    app.jobs().drain().await.assert_all_completed();
    let seen = labels(&app).await;
    assert_eq!(seen.len(), 7, "{seen:?}");
    assert!(seen.contains(&"then".to_string()));
    assert!(seen.contains(&"finally".to_string()));
    assert!(!seen.contains(&"catch".to_string()));
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(5, 0, 5, 0, 0, true)
    );
    // The callbacks are gone from the row, and the members know their batch.
    assert_eq!(count(&app, "batch_id IS NOT NULL").await, 5);
}

#[rwfw_macros::test(app = app)]
async fn catch_runs_at_the_first_death_and_then_does_not_run(app: TestApp) {
    let made = start(
        &app,
        Batch::new("import-2")
            .add(note("ok"))
            .add(Fail { label: "a".into() })
            .add(Fail { label: "b".into() })
            .then(note("then"))
            .catch(note("catch"))
            .finally(note("finally")),
    )
    .await;
    app.jobs().drain().await;
    let seen = labels(&app).await;
    assert_eq!(seen.iter().filter(|label| *label == "catch").count(), 1);
    assert_eq!(seen.iter().filter(|label| *label == "finally").count(), 1);
    assert!(!seen.contains(&"then".to_string()), "{seen:?}");
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(3, 0, 1, 2, 0, true)
    );
}

#[rwfw_macros::test(app = app)]
async fn an_empty_batch_runs_then_and_finally_at_once(app: TestApp) {
    let made = start(
        &app,
        Batch::new("empty")
            .then(note("then"))
            .catch(note("catch"))
            .finally(note("finally")),
    )
    .await;
    assert_eq!(made.added, 0);
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(0, 0, 0, 0, 0, true)
    );
    app.jobs().drain().await;
    let mut seen = labels(&app).await;
    seen.sort();
    assert_eq!(seen, ["finally", "then"]);
}

/// A `unique = "active"` member that is already held is not added, and does not count.
#[rwfw_macros::test(app = app)]
async fn a_held_unique_member_is_a_duplicate_and_not_counted(app: TestApp) {
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    app.jobs()
        .handle()
        .enqueue_in(&tx, Once { key: "k".into() })
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let made = start(
        &app,
        Batch::new("dups")
            .add(Once { key: "k".into() })
            .add(Once { key: "j".into() })
            .finally(note("finally")),
    )
    .await;
    assert_eq!((made.added, made.duplicates), (1, 1));
    app.jobs().drain().await;
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(1, 0, 1, 0, 0, true)
    );
    assert!(labels(&app).await.contains(&"finally".to_string()));
}

/// A chain is one member: it counts when it ends.
#[rwfw_macros::test(app = app)]
async fn a_chain_in_a_batch_counts_once_when_it_ends(app: TestApp) {
    let made = start(
        &app,
        Batch::new("chains")
            .add_chain(
                Chain::new()
                    .then(Step { label: "a".into() })
                    .then(Step { label: "b".into() }),
            )
            .add(note("solo"))
            .then(note("then")),
    )
    .await;
    assert_eq!(made.added, 2);
    let jobs = app.jobs();
    jobs.run_due().await;
    // The first step of the chain ended and passed the baton: nothing counted for it.
    let row = batch_row(&app, &made.id).await.unwrap();
    assert_eq!((row.pending, row.completed), (1, 1), "{row:?}");
    jobs.drain().await.assert_all_completed();
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(2, 0, 2, 0, 0, true)
    );
    let seen = labels(&app).await;
    assert!(seen.contains(&"b@1/0:true".to_string()), "{seen:?}");
    assert!(seen.contains(&"then".to_string()));
}

#[rwfw_macros::test(app = app)]
async fn a_chain_that_dies_in_a_batch_counts_failed_and_runs_both_catches(app: TestApp) {
    let made = start(
        &app,
        Batch::new("chains-dead")
            .add_chain(
                Chain::new()
                    .then(Fail { label: "a".into() })
                    .then(note("never"))
                    .catch(note("chain-catch")),
            )
            .catch(note("batch-catch"))
            .finally(note("finally")),
    )
    .await;
    app.jobs().drain().await;
    let mut seen = labels(&app).await;
    seen.sort();
    assert_eq!(seen, ["batch-catch", "chain-catch", "finally"]);
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(1, 0, 0, 1, 0, true)
    );
}

#[rwfw_macros::test(app = app)]
async fn cancelling_a_batch_cancels_its_waiting_members_and_skips_then(app: TestApp) {
    let made = start(
        &app,
        Batch::new("to-cancel")
            .add_many((0..4).map(|n| note(&format!("m{n}"))))
            .then(note("then"))
            .finally(note("finally")),
    )
    .await;
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    assert!(
        app.jobs()
            .handle()
            .cancel_batch_in(&tx, &made.id)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let row = batch_row(&app, &made.id).await.unwrap();
    assert_eq!(
        (row.pending, row.cancelled, row.finished, row.cancel_asked),
        (0, 4, true, true)
    );
    app.jobs().drain().await;
    assert_eq!(labels(&app).await, ["finally"]);
    // Nothing is left to count.
    assert_eq!(count(&app, uncounted(&app)).await, 0);
}

#[rwfw_macros::test(app = app)]
async fn cancelling_a_batch_the_caller_does_not_see_says_false(app: TestApp) {
    let made = start(&app, Batch::new("mine").add(note("m"))).await;
    let other = Scope::new().tenant("globex").begin(app.db()).await.unwrap();
    let jobs = app.jobs();
    assert!(
        !jobs
            .handle()
            .cancel_batch_in(&other, &made.id)
            .await
            .unwrap()
    );
    assert!(!jobs.handle().cancel_batch_in(&other, "nope").await.unwrap());
    other.rollback().await.unwrap();
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(1, 1, 0, 0, 0, false)
    );
}

/// Res. 11: a chain stopped by the cancel of its batch counts as cancelled.
#[rwfw_macros::test(app = app)]
async fn a_chain_in_a_cancelled_batch_stops_at_its_next_step(app: TestApp) {
    let made = start(
        &app,
        Batch::new("cancel-chain")
            .add_chain(
                Chain::new()
                    .then(Step { label: "a".into() })
                    .then(Step { label: "b".into() }),
            )
            .finally(note("finally")),
    )
    .await;
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    // The next step waits; the cancel takes it.
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    jobs.handle().cancel_batch_in(&tx, &made.id).await.unwrap();
    tx.commit().await.unwrap();
    jobs.drain().await;
    let row = batch_row(&app, &made.id).await.unwrap();
    assert_eq!(
        (row.pending, row.cancelled, row.finished),
        (0, 1, true),
        "{row:?}"
    );
    assert_eq!(labels(&app).await, ["a@0/1:true", "finally"]);
}

/// Review finding: retry after counted. A dead member counted as failed, retried by hand, does
/// not count again.
#[rwfw_macros::test(app = app)]
async fn a_retry_of_a_counted_member_does_not_count_again(app: TestApp) {
    let made = start(
        &app,
        Batch::new("retry")
            .add(Fail { label: "a".into() })
            .finally(note("finally")),
    )
    .await;
    app.jobs().drain().await;
    let id = sql!("SELECT id FROM rwfw_jobs WHERE name = 'test.fail'")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "id")
        .unwrap()
        .to_string();
    command(&app, &["jobs:retry", &id]).await.unwrap();
    app.jobs().drain().await;
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(1, 0, 0, 1, 0, true)
    );
    assert_eq!(labels(&app).await, ["finally"]);
}

/// Review finding: batch without a row. Members run and complete; the missing row only warns.
#[rwfw_macros::test(app = app)]
async fn members_of_a_batch_without_a_row_still_run(app: TestApp) {
    let made = start(
        &app,
        Batch::new("gone")
            .add(note("a"))
            .add(note("b"))
            .then(note("then")),
    )
    .await;
    let batch = made.id.clone();
    sql!("DELETE FROM rwfw_job_batches WHERE id = {batch}")
        .execute(app.db())
        .await
        .unwrap();
    let ran = app.jobs().drain().await;
    ran.assert_all_completed();
    assert_eq!(labels(&app).await, ["a", "b"]);
}

/// Review finding: member deleted by hand. The reconcile closes the batch.
#[rwfw_macros::test(app = app)]
async fn a_member_deleted_by_hand_is_counted_failed_by_the_reconcile(app: TestApp) {
    let made = start(
        &app,
        Batch::new("hand")
            .add(note("a"))
            .add(note("b"))
            .then(note("then"))
            .catch(note("catch"))
            .finally(note("finally")),
    )
    .await;
    let batch = made.id.clone();
    sql!("DELETE FROM rwfw_jobs WHERE batch_id = {batch}")
        .execute(app.db())
        .await
        .unwrap();
    app.travel(chrono::Duration::minutes(5));
    app.jobs().maintain().await;
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(2, 0, 0, 2, 0, true)
    );
    app.jobs().drain().await;
    let mut seen = labels(&app).await;
    seen.sort();
    assert_eq!(seen, ["catch", "finally"]);
}

/// A member cancelled while waiting by `cancel_in` is counted by the sweep.
#[rwfw_macros::test(app = app)]
async fn the_sweep_counts_a_member_cancelled_one_by_one(app: TestApp) {
    let made = start(
        &app,
        Batch::new("sweep")
            .add(note("a"))
            .add(note("b"))
            .finally(note("finally")),
    )
    .await;
    let batch = made.id.clone();
    let id = sql!("SELECT id FROM rwfw_jobs WHERE batch_id = {batch} ORDER BY id")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "id")
        .unwrap();
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    assert!(
        app.jobs()
            .handle()
            .cancel_in(&tx, rwfw_core::jobs::JobId::from(id))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    app.jobs().drain().await;
    app.jobs().maintain().await;
    app.jobs().drain().await;
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(2, 0, 1, 0, 1, true)
    );
    assert!(labels(&app).await.contains(&"finally".to_string()));
}

/// With `completed_hours = 0` a member is deleted when it completes, and still counts.
#[rwfw_macros::test(app = app_without_retention)]
async fn a_member_deleted_on_completion_still_counts(app: TestApp) {
    let made = start(
        &app,
        Batch::new("fast")
            .add(note("a"))
            .add(note("b"))
            .then(note("then")),
    )
    .await;
    app.jobs().drain().await;
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(2, 0, 2, 0, 0, true)
    );
    assert!(labels(&app).await.contains(&"then".to_string()));
    assert_eq!(count(&app, "name = 'test.record'").await, 0);
}

async fn app_without_retention() -> TestApp {
    boot(TestApp::builder().config("jobs.retention.completed_hours", 0)).await
}

#[rwfw_macros::test(app = app)]
async fn a_finished_batch_row_goes_after_batch_days(app: TestApp) {
    let made = start(&app, Batch::new("old").add(note("a"))).await;
    app.jobs().drain().await;
    app.jobs().maintain().await;
    assert!(batch_row(&app, &made.id).await.is_some());
    app.travel(chrono::Duration::days(8));
    app.jobs().maintain().await;
    assert!(batch_row(&app, &made.id).await.is_none());
}

#[rwfw_macros::test(app = app_batch_days_zero)]
async fn batch_days_zero_removes_the_row_on_the_next_round(app: TestApp) {
    let made = start(&app, Batch::new("now").add(note("a"))).await;
    app.jobs().drain().await;
    app.travel(chrono::Duration::seconds(1));
    app.jobs().maintain().await;
    assert!(batch_row(&app, &made.id).await.is_none());
}

async fn app_batch_days_zero() -> TestApp {
    boot(TestApp::builder().config("jobs.batch_days", 0)).await
}

#[rwfw_macros::test(app = app)]
async fn what_a_batch_refuses(app: TestApp) {
    let jobs = app.jobs();
    let db = app.db();
    let error = jobs
        .handle()
        .batch_in(db, Batch::new("Bad Name").add(note("a")))
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::BatchName(_)), "{error}");
    let error = jobs
        .handle()
        .batch_in(
            db,
            Batch::new("x").add(Enqueue::new(note("a")).scope(Scope::new())),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::NotInGroup { .. }), "{error}");
    let error = jobs
        .handle()
        .batch_in(db, Batch::new("x").add(Pending { key: "k".into() }))
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::NotInGroup { .. }), "{error}");
    let error = jobs
        .handle()
        .batch_in(db, Batch::new("x").then(Enqueue::new(note("a")).key("k")))
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::NotInGroup { .. }), "{error}");
    let error = jobs
        .handle()
        .batch_in(
            db,
            Batch::new("x")
                .add(note("a"))
                .catch(Settle { key: "k".into() }),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::NotInGroup { .. }), "{error}");
    assert_eq!(count(&app, "true").await, 0);
}

/// The brake counts the members the batch adds on top of what waits.
#[rwfw_macros::test]
async fn the_brake_counts_the_members_of_a_batch() {
    let app = boot(TestApp::builder().config("jobs.max_backlog", 10)).await;
    let jobs = app.jobs();
    jobs.handle()
        .batch_in(
            app.db(),
            Batch::new("big").add_many((0..8).map(|n| note(&n.to_string()))),
        )
        .await
        .unwrap();
    jobs.watch_once().await;
    let error = jobs
        .handle()
        .batch_in(
            app.db(),
            Batch::new("more").add_many((0..3).map(|n| note(&n.to_string()))),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::Backlog { .. }), "{error}");
    assert_eq!(count(&app, "true").await, 8);
}

#[rwfw_macros::test(app = app)]
async fn the_harness_reads_a_batch_and_a_chain(app: TestApp) {
    let made = start(&app, Batch::new("h").add(note("a")).then(note("t"))).await;
    let jobs = app.jobs();
    jobs.assert_batch_open(&made.id).await;
    let info = jobs.batch(&made.id).await;
    assert_eq!((info.name.as_str(), info.total, info.pending), ("h", 1, 1));
    assert!(!info.caught && info.cancelled_at.is_none());
    jobs.drain().await.assert_all_completed();
    jobs.assert_batch_finished(&made.id).await;

    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    jobs.handle()
        .chain_in(
            &tx,
            Chain::new()
                .then(Step { label: "x".into() })
                .then(note("y")),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    jobs.assert_chained::<Step, Record>().await;
}

/// A member that cancels itself counts as cancelled, and `then` does not run.
#[rwfw_macros::test(app = app)]
async fn a_member_that_cancels_itself_counts_cancelled(app: TestApp) {
    let made = start(
        &app,
        Batch::new("quit")
            .add(Quit)
            .add(note("a"))
            .then(note("then"))
            .finally(note("finally")),
    )
    .await;
    let ran = app.jobs().drain().await;
    assert_eq!(ran.cancelled(), 1);
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(2, 0, 1, 0, 1, true)
    );
    let seen = labels(&app).await;
    assert!(
        seen.contains(&"finally".to_string()) && !seen.contains(&"then".to_string()),
        "{seen:?}"
    );
}

// --- Postgres only --------------------------------------------------------------------------------

/// A job that makes a chain and a batch in its transaction and then fails leaves neither.
#[rwfw_macros::test(app = app)]
async fn a_parent_that_fails_leaves_no_child_on_postgres(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    app.jobs().handle().enqueue(Spawner).await.unwrap();
    let ran = app.jobs().drain().await;
    assert_eq!(ran.dead(), 1);
    assert_eq!(count(&app, "name = 'test.record'").await, 0);
    let batches = sql!("SELECT COUNT(*) AS n FROM rwfw_job_batches")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(batches, 0);
}

async fn finished(app: &TestApp, id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if app.jobs().batch(id).await.finished {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "batch {id} did not finish"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Two workers finish the last members of a batch at the same moment: `then` runs once.
#[rwfw_macros::test(app = app)]
async fn two_workers_finishing_the_last_members_run_then_once_on_postgres(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let other = app.another_instance(build_router).await;
    let made = start(
        &app,
        Batch::new("two")
            .add_many((0..200).map(|n| note(&format!("m{n}"))))
            .then(note("then"))
            .finally(note("finally")),
    )
    .await;
    let theirs = other.jobs();
    let mine = app.jobs();
    let _a = mine.start_worker().await;
    let _b = theirs.start_worker().await;
    finished(&app, &made.id).await;
    mine.wait_idle().await;
    theirs.wait_idle().await;
    let seen = labels(&app).await;
    assert_eq!(seen.iter().filter(|label| *label == "then").count(), 1);
    assert_eq!(seen.iter().filter(|label| *label == "finally").count(), 1);
    assert_eq!(seen.len(), 202);
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(200, 0, 200, 0, 0, true)
    );
}

/// Review finding: `cancel_batch_in` deadlock. Members finish on two workers while the batch is
/// cancelled: no deadlock, every member is counted once, and `then` does not run after a cancel.
#[rwfw_macros::test(app = app)]
async fn cancelling_a_batch_while_members_finish_does_not_deadlock_on_postgres(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let other = app.another_instance(build_router).await;
    let made = start(
        &app,
        Batch::new("race")
            .add_many((0..400).map(|n| note(&format!("m{n}"))))
            .then(note("then"))
            .finally(note("finally")),
    )
    .await;
    let theirs = other.jobs();
    let mine = app.jobs();
    let _a = mine.start_worker().await;
    let _b = theirs.start_worker().await;
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    assert!(mine.handle().cancel_batch_in(&tx, &made.id).await.unwrap());
    tx.commit().await.unwrap();
    finished(&app, &made.id).await;
    mine.wait_idle().await;
    theirs.wait_idle().await;
    let info = mine.batch(&made.id).await;
    assert_eq!(info.pending, 0);
    assert_eq!(
        info.completed + info.failed + info.cancelled,
        400,
        "{info:?}"
    );
    assert_eq!(count(&app, uncounted(&app)).await, 0);
    let seen = labels(&app).await;
    assert_eq!(seen.iter().filter(|label| *label == "finally").count(), 1);
    if info.cancelled_at.is_some() {
        assert!(
            !seen.contains(&"then".to_string()),
            "then ran after a cancel"
        );
    }
}

/// Review finding: a member cancelled one by one and retried before the sweep runs on its own:
/// the retry counts it first, and the sweep does not count it again.
#[rwfw_macros::test(app = app)]
async fn a_retry_before_the_sweep_counts_the_member_first(app: TestApp) {
    let made = start(
        &app,
        Batch::new("early")
            .add(note("a"))
            .add(note("b"))
            .finally(note("finally")),
    )
    .await;
    let batch = made.id.clone();
    let id = sql!("SELECT id FROM rwfw_jobs WHERE batch_id = {batch} ORDER BY id")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "id")
        .unwrap();
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    assert!(
        app.jobs()
            .handle()
            .cancel_in(&tx, rwfw_core::jobs::JobId::from(id))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    command(&app, &["jobs:retry", &id.to_string()])
        .await
        .unwrap();
    app.jobs().drain().await;
    app.jobs().maintain().await;
    app.jobs().drain().await;
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(2, 0, 1, 0, 1, true)
    );
    let seen = labels(&app).await;
    assert!(
        seen.contains(&"a".to_string()) && seen.contains(&"b".to_string()),
        "{seen:?}"
    );
    assert_eq!(seen.iter().filter(|label| *label == "finally").count(), 1);
}

/// The members that expire while they wait are counted at the end of the round, in one go.
#[rwfw_macros::test(app = app)]
async fn members_that_expire_waiting_are_counted_by_the_round(app: TestApp) {
    let late = |label: &str| {
        Enqueue::new(note(label))
            .delay(std::time::Duration::from_secs(600))
            .expire_after(std::time::Duration::from_secs(60))
    };
    let made = start(
        &app,
        Batch::new("late")
            .add(late("a"))
            .add(late("b"))
            .catch(note("catch"))
            .finally(note("finally")),
    )
    .await;
    app.travel(chrono::Duration::hours(2));
    app.jobs().maintain().await;
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(2, 0, 0, 2, 0, true)
    );
    app.jobs().drain().await;
    let mut seen = labels(&app).await;
    seen.sort();
    assert_eq!(seen, ["catch", "finally"]);
}

/// Review finding: the callbacks leave the row as they fire. After the first death the stored
/// `catch` and `then` are gone and `finally` stays.
#[rwfw_macros::test(app = app)]
async fn the_catch_and_the_then_leave_the_row_at_the_first_death(app: TestApp) {
    let made = start(
        &app,
        Batch::new("shrink")
            .add(Fail { label: "a".into() })
            .add(Enqueue::new(note("late")).delay(std::time::Duration::from_secs(600)))
            .then(note("then"))
            .catch(note("catch"))
            .finally(note("finally")),
    )
    .await;
    app.jobs().run_due().await.assert_ran(1);
    let batch = made.id.clone();
    let text = sql!("SELECT CAST(callbacks AS TEXT) AS c FROM rwfw_job_batches WHERE id = {batch}")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<String>("", "c")
        .unwrap();
    assert!(
        text.contains("finally") && !text.contains("\"catch\"") && !text.contains("\"then\""),
        "{text}"
    );
    app.jobs().drain().await;
    assert_eq!(labels(&app).await, ["catch"]);
}

#[rwfw_macros::test(app = app)]
async fn callbacks_over_max_args_bytes_are_refused(app: TestApp) {
    let big = || note(&"x".repeat(30_000));
    let error = app
        .jobs()
        .handle()
        .batch_in(
            app.db(),
            Batch::new("big")
                .add(note("a"))
                .then(big())
                .catch(big())
                .finally(big()),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::BatchTooLarge { .. }), "{error}");
}

/// Review finding: a member whose chain does not read counts failed, not completed.
#[rwfw_macros::test(app = app)]
async fn a_member_whose_chain_does_not_read_counts_failed(app: TestApp) {
    let made = start(
        &app,
        Batch::new("unreadable")
            .add_chain(Chain::new().then(note("a")).then(note("b")))
            .then(note("then"))
            .finally(note("finally")),
    )
    .await;
    app.db()
        .execute_unprepared("UPDATE rwfw_jobs SET chain = '{\"bad\": 1}'")
        .await
        .unwrap();
    app.jobs().drain().await;
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        rows(1, 0, 0, 1, 0, true)
    );
    assert!(!labels(&app).await.contains(&"then".to_string()));
}

/// Review finding: `cancel_batch_in` deadlock, made deterministic. A worker holds a member row
/// and wants the batch row; the cancel must not hold the batch row while it waits for the member.
#[rwfw_macros::test(app = app)]
async fn cancelling_while_a_member_completes_does_not_deadlock_on_postgres(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let jobs = app.jobs();
    let made = jobs
        .handle()
        .batch_in(
            app.db(),
            Batch::new("lock")
                .add(note("run"))
                .add(note("w1"))
                .add(note("w2"))
                .then(note("then")),
        )
        .await
        .unwrap();
    let batch = made.id.clone();
    // One member is running, as a worker would hold it.
    let runner = sql!(
        "UPDATE rwfw_jobs SET state = 'running', worker_id = 'w', lease_until = now() + interval '5 minutes', runs = 1, attempt = 1
          WHERE id = (SELECT MIN(id) FROM rwfw_jobs WHERE batch_id = {batch}) RETURNING id"
    )
    .one(app.db())
    .await
    .unwrap()
    .try_get::<i64>("", "id")
    .unwrap();
    // T1 is the worker: the member row first, the batch row after.
    let t1 = sea_orm::TransactionTrait::begin(app.db()).await.unwrap();
    t1.execute_unprepared(&format!(
        "UPDATE rwfw_jobs SET state = 'completed', finished_at = now(), batch_counted = TRUE WHERE id = {runner}"
    ))
    .await
    .unwrap();
    let handle = jobs.handle().clone();
    let db = app.db().clone();
    let id = made.id.clone();
    let cancel = tokio::spawn(async move { handle.cancel_batch_in(&db, &id).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    // The cancel is on its way and has not taken the batch row: T1 counts and commits.
    let counted = t1
        .query_one(sea_orm::Statement::from_string(
            sea_orm::DatabaseBackend::Postgres,
            format!("UPDATE rwfw_job_batches SET pending = pending - 1, completed = completed + 1 WHERE id = '{}' RETURNING pending", made.id),
        ))
        .await
        .unwrap();
    assert!(counted.is_some());
    t1.commit().await.unwrap();
    let found = tokio::time::timeout(std::time::Duration::from_secs(20), cancel)
        .await
        .expect("the cancel is stuck")
        .unwrap()
        .unwrap();
    assert!(found);
    assert_eq!(
        batch_row(&app, &made.id).await.unwrap(),
        Row {
            total: 3,
            pending: 0,
            completed: 1,
            failed: 0,
            cancelled: 2,
            finished: true,
            cancel_asked: true,
            caught: false
        }
    );
}
