//! R28: chains of jobs. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

mod groups;

use groups::*;
use rwfw_core::jobs::{Chain, Enqueue, Enqueued, QueueError};
use rwfw_core::scope::Scope;
use rwfw_core::sql::sql;
use rwfw_core::testing::TestApp;
use std::time::Duration;

async fn start(app: &TestApp, chain: Chain) -> Enqueued {
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    let result = app.jobs().handle().chain_in(&tx, chain).await.unwrap();
    tx.commit().await.unwrap();
    result
}

fn step(label: &str) -> Step {
    Step {
        label: label.into(),
    }
}

/// How many rows hold `text` in their args or their chain.
async fn mentions(app: &TestApp, text: &str) -> i64 {
    count(
        app,
        &format!("CAST(args AS TEXT) LIKE '%{text}%' OR CAST(chain AS TEXT) LIKE '%{text}%'"),
    )
    .await
}

#[rwfw_macros::test(app = app)]
async fn the_steps_run_one_after_the_other(app: TestApp) {
    let first = start(
        &app,
        Chain::new()
            .then(step("a"))
            .then(step("b"))
            .then(Enqueue::new(step("c")).queue("default")),
    )
    .await;
    assert!(first.is_new());
    // Only the first step is a row until it ends.
    assert_eq!(count(&app, "true").await, 1);
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    assert_eq!(count(&app, "state = 'available'").await, 1);
    jobs.drain().await.assert_all_completed();
    assert_eq!(
        labels(&app).await,
        ["a@0/2:false", "b@1/1:false", "c@2/0:false"]
    );
    // A completed step keeps no chain.
    assert_eq!(count(&app, "chain IS NOT NULL").await, 0);
}

#[rwfw_macros::test(app = app)]
async fn a_dead_step_stops_the_chain_and_enqueues_the_catch_once(app: TestApp) {
    start(
        &app,
        Chain::new()
            .then(step("a"))
            .then(Fail { label: "b".into() })
            .then(step("never"))
            .catch(step("caught")),
    )
    .await;
    let ran = app.jobs().drain().await;
    assert_eq!(ran.dead(), 1);
    assert_eq!(labels(&app).await, ["a@0/2:false", "caught@-:false"]);
    assert_eq!(count(&app, "name = 'test.step'").await, 2);
}

/// Review finding: the `catch` twice. A dead step that is retried and dies again does not
/// enqueue the `catch` again.
#[rwfw_macros::test(app = app)]
async fn the_catch_is_enqueued_once_even_when_the_dead_step_is_retried(app: TestApp) {
    start(
        &app,
        Chain::new()
            .then(Fail { label: "a".into() })
            .catch(step("caught")),
    )
    .await;
    let jobs = app.jobs();
    jobs.drain().await;
    let id = sql!("SELECT id FROM rwfw_jobs WHERE name = 'test.fail'")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "id")
        .unwrap()
        .to_string();
    command(&app, &["jobs:retry", &id]).await.unwrap();
    let ran = jobs.drain().await;
    assert_eq!(ran.dead(), 1);
    assert_eq!(labels(&app).await, ["caught@-:false"]);
    assert_eq!(count(&app, "name = 'test.step'").await, 1);
}

/// Review finding: an `unscoped` step in the middle changes only itself; the steps around it
/// keep the chain's tenant.
#[rwfw_macros::test(app = app)]
async fn an_unscoped_step_in_the_middle_changes_only_itself(app: TestApp) {
    start(
        &app,
        Chain::new().then(step("a")).then(Sweep).then(step("c")),
    )
    .await;
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(
        labels(&app).await,
        ["a@0/2:false", "sweep:true", "c@2/0:false"]
    );
    let tenants = sql!("SELECT tenant FROM job_log ORDER BY id")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("", "tenant").unwrap())
        .collect::<Vec<_>>();
    assert_eq!(tenants, ["acme", "", "acme"]);
}

/// Review finding: sensitive. A later step's secret is in the first row's chain while it waits,
/// and gone when that row dies or completes.
#[rwfw_macros::test(app = app)]
async fn a_sensitive_step_leaves_no_trace_in_the_chain_of_a_dead_step(app: TestApp) {
    start(
        &app,
        Chain::new().then(Fail { label: "a".into() }).then(Secret {
            token: "hunter2".into(),
        }),
    )
    .await;
    assert_eq!(mentions(&app, "hunter2").await, 1);
    app.jobs().drain().await;
    assert_eq!(mentions(&app, "hunter2").await, 0);
    assert_eq!(count(&app, "name = 'test.secret'").await, 0);
}

#[rwfw_macros::test(app = app)]
async fn a_sensitive_step_is_gone_from_the_rows_once_it_runs(app: TestApp) {
    start(
        &app,
        Chain::new().then(step("a")).then(Secret {
            token: "hunter2".into(),
        }),
    )
    .await;
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    // The second step is a row now, with its args and the chain it needs (none left).
    assert_eq!(mentions(&app, "hunter2").await, 1);
    jobs.drain().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["a@0/1:false", "secret"]);
    assert_eq!(mentions(&app, "hunter2").await, 0);
}

/// Review finding: `Ok` after a cancel request. The step finished, but the chain does not go on.
#[rwfw_macros::test(app = app)]
async fn an_ok_after_a_cancel_request_does_not_advance_the_chain(app: TestApp) {
    start(
        &app,
        Chain::new()
            .then(Stubborn { label: "a".into() })
            .then(step("never"))
            .catch(step("caught")),
    )
    .await;
    app.jobs().drain().await;
    assert_eq!(labels(&app).await, ["stubborn:a"]);
    assert_eq!(count(&app, "name = 'test.step'").await, 0);
}

#[rwfw_macros::test(app = app)]
async fn a_cancelled_first_step_ends_the_chain_without_the_catch(app: TestApp) {
    let Enqueued::New(id) = start(
        &app,
        Chain::new()
            .then(step("a"))
            .then(step("b"))
            .catch(step("c")),
    )
    .await
    else {
        panic!("not new");
    };
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    assert!(app.jobs().handle().cancel_in(&tx, id).await.unwrap());
    tx.commit().await.unwrap();
    app.jobs().drain().await.assert_ran(0);
    assert_eq!(count(&app, "name = 'test.step'").await, 1);
}

/// The cold death: the first step expires waiting, and the `catch` is born.
#[rwfw_macros::test(app = app)]
async fn a_first_step_that_expires_waiting_enqueues_the_catch(app: TestApp) {
    start(
        &app,
        Chain::new()
            .then(
                Enqueue::new(step("a"))
                    .delay(Duration::from_secs(600))
                    .expire_after(Duration::from_secs(60)),
            )
            .then(step("b"))
            .catch(step("caught")),
    )
    .await;
    app.travel(chrono::Duration::hours(2));
    app.jobs().maintain().await;
    app.jobs().drain().await;
    assert_eq!(labels(&app).await, ["caught@-:false"]);
}

#[rwfw_macros::test(app = app)]
async fn a_chain_is_one_to_a_hundred_steps(app: TestApp) {
    let jobs = app.jobs();
    let tx = app.db();
    let error = jobs.handle().chain_in(tx, Chain::new()).await.unwrap_err();
    assert!(
        matches!(error, QueueError::ChainSteps { steps: 0 }),
        "{error}"
    );
    let mut long = Chain::new();
    for n in 0..101 {
        long = long.then(step(&n.to_string()));
    }
    let error = jobs.handle().chain_in(tx, long).await.unwrap_err();
    assert!(
        matches!(error, QueueError::ChainSteps { steps: 101 }),
        "{error}"
    );
    assert_eq!(count(&app, "true").await, 0);
}

#[rwfw_macros::test(app = app)]
async fn a_chain_over_max_args_bytes_is_refused(app: TestApp) {
    let mut chain = Chain::new();
    for n in 0..40 {
        chain = chain.then(step(&format!("{n}{}", "x".repeat(3000))));
    }
    let error = app
        .jobs()
        .handle()
        .chain_in(app.db(), chain)
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::ChainTooLarge { .. }), "{error}");
    assert!(
        error.to_string().contains("keep the data in a table"),
        "{error}"
    );
}

#[rwfw_macros::test(app = app)]
async fn what_does_not_apply_in_a_chain_is_refused(app: TestApp) {
    let jobs = app.jobs();
    let db = app.db();
    let refused = |error: QueueError, option: &str| {
        assert!(
            matches!(&error, QueueError::NotInGroup { option: found, .. } if found.contains(option)),
            "{option}: {error}"
        );
    };
    let error = jobs
        .handle()
        .chain_in(
            db,
            Chain::new().then(Enqueue::new(step("a")).scope(Scope::new())),
        )
        .await
        .unwrap_err();
    refused(error, "scope");
    let error = jobs
        .handle()
        .chain_in(
            db,
            Chain::new()
                .then(step("a"))
                .then(Settle { key: "k".into() }),
        )
        .await
        .unwrap_err();
    refused(error, "debounce");
    let error = jobs
        .handle()
        .chain_in(db, Chain::new().then(Pending { key: "k".into() }))
        .await
        .unwrap_err();
    refused(error, "pending");
    let error = jobs
        .handle()
        .chain_in(
            db,
            Chain::new().then(step("a")).then(
                Enqueue::new(step("b"))
                    .delay(Duration::from_secs(1))
                    .key("k"),
            ),
        )
        .await
        .unwrap_err();
    refused(error, "key");
    assert_eq!(count(&app, "true").await, 0);
}

#[rwfw_macros::test(app = app)]
async fn a_unique_active_first_step_that_is_a_duplicate_leaves_no_second_chain(app: TestApp) {
    let once = || {
        Chain::new()
            .then(Once { key: "k".into() })
            .then(step("after"))
    };
    assert!(start(&app, once()).await.is_new());
    assert!(matches!(start(&app, once()).await, Enqueued::Duplicate(_)));
    assert_eq!(count(&app, "true").await, 1);
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["once:k", "after@1/0:false"]);
}

/// `ctx.chain()` is `None` outside a chain.
#[rwfw_macros::test(app = app)]
async fn a_step_outside_a_chain_has_no_chain(app: TestApp) {
    app.jobs().handle().enqueue(step("solo")).await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["solo@-:false"]);
}
