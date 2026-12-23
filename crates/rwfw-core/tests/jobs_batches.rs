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
