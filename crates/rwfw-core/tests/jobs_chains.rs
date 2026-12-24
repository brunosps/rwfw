//! R28: chains of jobs. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

mod groups;

use groups::*;
use rwfw_core::jobs::{Chain, Enqueue, Enqueued, QueueError};
use rwfw_core::scope::Scope;
use rwfw_core::sql::sql;
use rwfw_core::testing::TestApp;
use sea_orm::ConnectionTrait;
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

/// Review finding: a sensitive step's args leave the chain of a dead step that has an `on_dead`,
/// at once, not when the hook has run.
#[rwfw_macros::test(app = app)]
async fn a_dead_step_with_a_hook_drops_the_sensitive_chain_at_once(app: TestApp) {
    start(
        &app,
        Chain::new().then(Hooked).then(Secret {
            token: "hunter2".into(),
        }),
    )
    .await;
    assert_eq!(mentions(&app, "hunter2").await, 1);
    let jobs = app.jobs();
    jobs.run_due().await.assert_ran(1);
    // The hook waits; the chain is already gone.
    assert_eq!(mentions(&app, "hunter2").await, 0);
    jobs.drain().await;
    assert_eq!(labels(&app).await, ["hooked-dead"]);
}

/// Review finding: `unique` has no key in the later steps, the `catch` and the callbacks, so
/// the rule of their type does not apply, `"pending"` included. The first step still refuses it.
#[rwfw_macros::test(app = app)]
async fn a_unique_pending_type_is_fine_after_the_first_step_and_in_the_catch(app: TestApp) {
    start(
        &app,
        Chain::new()
            .then(step("a"))
            .then(Pending { key: "k".into() })
            .catch(Pending { key: "c".into() }),
    )
    .await;
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["a@0/1:false", "pending"]);
}

#[rwfw_macros::test(app = app)]
async fn a_delay_of_centuries_is_refused_when_the_chain_is_made(app: TestApp) {
    let error = app
        .jobs()
        .handle()
        .chain_in(
            app.db(),
            Chain::new()
                .then(step("a"))
                .then(Enqueue::new(step("b")).delay(Duration::from_secs(1_000 * 365 * 24 * 3600))),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, QueueError::TooFar { .. }), "{error}");
    assert_eq!(count(&app, "true").await, 0);
}

/// Review finding: a chain that does not read when its step completes counts failed in the
/// batch (see `jobs_batches`); here the step simply ends and nothing follows.
#[rwfw_macros::test(app = app)]
async fn a_chain_that_does_not_read_ends_where_it_is(app: TestApp) {
    start(&app, Chain::new().then(step("a")).then(step("b"))).await;
    app.db()
        .execute_unprepared("UPDATE rwfw_jobs SET chain = '{\"bad\": 1}'")
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(labels(&app).await, ["a@-:false"]);
}

/// Review finding: a session with a tenant refuses the later steps of a chain too, not only the
/// first, and a plain `enqueue_many_in`, which had no guard at all.
#[rwfw_macros::test(app = app)]
async fn the_tenant_guard_covers_every_job_a_chain_makes_on_postgres(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let jobs = app.jobs();
    // A first step that is `unscoped` is not guarded; the second inherits no tenant here.
    let tx = sea_orm::TransactionTrait::begin(app.db()).await.unwrap();
    tx.execute_unprepared("SELECT set_config('rwfw.tenant_id', 'acme', true)")
        .await
        .unwrap();
    let error = jobs
        .handle()
        .chain_in(&tx, Chain::new().then(Sweep).then(step("b")))
        .await
        .unwrap_err();
    assert!(
        matches!(error, QueueError::TenantMismatch { .. }),
        "{error}"
    );
    let error = jobs
        .handle()
        .enqueue_many_in(&tx, (0..3).map(|n| note(&n.to_string())))
        .await
        .unwrap_err();
    assert!(
        matches!(error, QueueError::TenantMismatch { .. }),
        "{error}"
    );
    tx.rollback().await.unwrap();
    assert_eq!(count(&app, "true").await, 0);
}
