//! R28: `jobs:batches`, `jobs:batch`, `jobs:cancel --batch`, the `chain` and `batch` lines of
//! `jobs:show` and the warning of `jobs:retry`. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.

mod groups;

use groups::*;
use rwfw_core::jobs::{Batch, Chain, Enqueued};
use rwfw_core::scope::Scope;
use rwfw_core::testing::TestApp;
use sea_orm::ConnectionTrait;

async fn start_batch(app: &TestApp, batch: Batch) -> String {
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    let made = app.jobs().handle().batch_in(&tx, batch).await.unwrap();
    tx.commit().await.unwrap();
    made.id
}

async fn start_chain(app: &TestApp, chain: Chain) -> i64 {
    let tx = Scope::new().tenant("acme").begin(app.db()).await.unwrap();
    let Enqueued::New(id) = app.jobs().handle().chain_in(&tx, chain).await.unwrap() else {
        panic!("the first step is not new");
    };
    tx.commit().await.unwrap();
    id.get()
}

/// The id of the first row named `name`.
async fn id_of(app: &TestApp, name: &str) -> String {
    let text = format!("SELECT id FROM rwfw_jobs WHERE name = '{name}' ORDER BY id LIMIT 1");
    let statement = sea_orm::Statement::from_string(app.db().get_database_backend(), text);
    let row = app.db().query_one(statement).await.unwrap().unwrap();
    row.try_get::<i64>("", "id").unwrap().to_string()
}

#[rwfw_macros::test(app = app)]
async fn jobs_batches_lists_the_newest_first_and_filters(app: TestApp) {
    let empty = command(&app, &["jobs:batches"]).await.unwrap();
    assert!(empty.contains("No batches."), "{empty}");
    let first = start_batch(&app, Batch::new("import-a").add(note("a1")).add(note("a2"))).await;
    let second = start_batch(&app, Batch::new("export-b").add(note("b1"))).await;
    let out = command(&app, &["jobs:batches"]).await.unwrap();
    let header = out.lines().next().unwrap();
    for column in [
        "ID",
        "NAME",
        "TOTAL",
        "PENDING",
        "FAILED",
        "CANCELLED",
        "CREATED",
        "FINISHED",
    ] {
        assert!(header.contains(column), "{out}");
    }
    let (at_first, at_second) = (out.find(&first).unwrap(), out.find(&second).unwrap());
    assert!(at_second < at_first, "newest first: {out}");
    let named = command(&app, &["jobs:batches", "--name", "import-a"])
        .await
        .unwrap();
    assert!(
        named.contains(&first) && !named.contains(&second),
        "{named}"
    );

    app.jobs().drain().await.assert_all_completed();
    let open = command(&app, &["jobs:batches", "--open"]).await.unwrap();
    assert!(open.contains("No batches."), "{open}");
    let all = command(&app, &["jobs:batches"]).await.unwrap();
    assert!(all.contains(&first) && all.contains(&second), "{all}");
    let error = command(&app, &["jobs:batches", "--nope"])
        .await
        .unwrap_err();
    assert!(error.contains("does not take `--nope`"), "{error}");
}

#[rwfw_macros::test(app = app)]
async fn jobs_batch_shows_counters_callbacks_and_the_members_that_did_not_complete(app: TestApp) {
    let id = start_batch(
        &app,
        Batch::new("import-1")
            .add(note("ok"))
            .add(Fail { label: "a".into() })
            .add(Secret {
                token: "hunter2".into(),
            })
            .then(note("then"))
            .catch(Step { label: "c".into() })
            .finally(note("finally")),
    )
    .await;
    let out = command(&app, &["jobs:batch", &id]).await.unwrap();
    assert!(out.contains("import-1"), "{out}");
    assert!(out.contains("pending"), "{out}");
    assert!(
        out.contains("then: test.record, catch: test.step, finally: test.record"),
        "{out}"
    );
    assert!(!out.contains("hunter2"), "{out}");
    assert!(
        out.contains("test.fail") && out.contains("available"),
        "{out}"
    );

    app.jobs().drain().await;
    let out = command(&app, &["jobs:batch", &id]).await.unwrap();
    assert!(!out.contains("hunter2"), "{out}");
    let line = |name: &str| {
        out.lines()
            .find(|line| line.starts_with(name))
            .unwrap_or_else(|| panic!("no `{name}` in {out}"))
            .to_string()
    };
    assert!(line("failed").ends_with('1'), "{out}");
    assert!(line("pending").ends_with('0'), "{out}");
    assert!(!line("finished_at").ends_with('-'), "{out}");
    assert!(!line("caught_at").ends_with('-'), "{out}");
    // The callbacks left the row with the end of the batch.
    assert!(line("callbacks").ends_with('-'), "{out}");
    // Only the member that died is listed.
    assert!(out.contains("test.fail") && out.contains("dead"), "{out}");
    assert!(!out.contains("test.secret"), "{out}");

    let error = command(&app, &["jobs:batch", "nope"]).await.unwrap_err();
    assert!(error.contains("batch nope does not exist"), "{error}");
    let error = command(&app, &["jobs:batch"]).await.unwrap_err();
    assert!(error.contains("takes one batch id"), "{error}");
}

#[rwfw_macros::test(app = app)]
async fn jobs_cancel_batch_cancels_the_waiting_members(app: TestApp) {
    let id = start_batch(
        &app,
        Batch::new("import-2")
            .add_many((0..3).map(|n| note(&format!("m{n}"))))
            .then(note("then"))
            .finally(note("finally")),
    )
    .await;
    let out = command(&app, &["jobs:cancel", "--batch", &id])
        .await
        .unwrap();
    assert!(out.contains("Cancelled 3 waiting jobs"), "{out}");
    let row = batch_row(&app, &id).await.unwrap();
    assert_eq!((row.cancelled, row.pending, row.finished), (3, 0, true));
    // `then` does not run; `finally` does.
    app.jobs().drain().await;
    assert_eq!(labels(&app).await, ["finally"]);

    let error = command(&app, &["jobs:cancel", "--batch", "nope"])
        .await
        .unwrap_err();
    assert!(error.contains("batch nope does not exist"), "{error}");
    let error = command(&app, &["jobs:cancel", "--batch", &id, "--name", "x"])
        .await
        .unwrap_err();
    assert!(error.contains("does not go with"), "{error}");
}

#[rwfw_macros::test(app = app)]
async fn jobs_show_has_the_chain_and_the_batch_lines_without_args(app: TestApp) {
    let first = start_chain(
        &app,
        Chain::new()
            .then(Step { label: "a".into() })
            .then(Secret {
                token: "hunter2".into(),
            })
            .then(Step { label: "c".into() })
            .catch(Fail { label: "x".into() }),
    )
    .await;
    let out = command(&app, &["jobs:show", &first.to_string()])
        .await
        .unwrap();
    let chain = out.lines().find(|l| l.starts_with("chain")).unwrap();
    assert!(
        chain.contains("step 0, remaining: test.secret, test.step, catch: test.fail"),
        "{out}"
    );
    assert!(!out.contains("hunter2"), "{out}");
    let batch = out.lines().find(|l| l.starts_with("batch")).unwrap();
    assert!(batch.trim_end().ends_with('-'), "{out}");

    // A job of no group has both lines, empty.
    let plain = app
        .jobs()
        .handle()
        .enqueue(note("plain"))
        .await
        .unwrap()
        .id()
        .unwrap();
    let out = command(&app, &["jobs:show", &plain.get().to_string()])
        .await
        .unwrap();
    for name in ["chain", "batch"] {
        let line = out.lines().find(|l| l.starts_with(name)).unwrap();
        assert!(line.trim_end().ends_with('-'), "{out}");
    }

    // A member shows its batch, and whether it was counted.
    let id = start_batch(&app, Batch::new("import-3").add(Step { label: "m".into() })).await;
    let member = id_of_member(&app, &id).await;
    let out = command(&app, &["jobs:show", &member]).await.unwrap();
    let batch = out.lines().find(|l| l.starts_with("batch")).unwrap();
    assert!(
        batch.contains(&id) && batch.contains("import-3") && batch.contains("not counted yet"),
        "{out}"
    );
    app.jobs().drain().await;
    let out = command(&app, &["jobs:show", &member]).await.unwrap();
    let batch = out.lines().find(|l| l.starts_with("batch")).unwrap();
    assert!(
        !batch.contains("not counted yet") && batch.contains("counted"),
        "{out}"
    );
    let _ = id_of;
}

async fn id_of_member(app: &TestApp, batch: &str) -> String {
    let text = format!("SELECT id FROM rwfw_jobs WHERE batch_id = '{batch}' ORDER BY id LIMIT 1");
    let statement = sea_orm::Statement::from_string(app.db().get_database_backend(), text);
    let row = app.db().query_one(statement).await.unwrap().unwrap();
    row.try_get::<i64>("", "id").unwrap().to_string()
}

#[rwfw_macros::test(app = app)]
async fn jobs_retry_warns_about_a_member_the_batch_already_counted(app: TestApp) {
    let id = start_batch(
        &app,
        Batch::new("import-4")
            .add(Fail { label: "a".into() })
            .finally(note("finally")),
    )
    .await;
    app.jobs().drain().await;
    let dead = id_of(&app, "test.fail").await;
    let out = command(&app, &["jobs:retry", &dead]).await.unwrap();
    assert!(out.contains(&format!("Retried job #{dead}")), "{out}");
    assert!(
        out.contains(&format!("counted by batch {id}; it runs on its own")),
        "{out}"
    );
    // A job of no batch retries without the warning.
    let doomed = app
        .jobs()
        .perform(Fail { label: "b".into() })
        .await
        .id()
        .get()
        .to_string();
    app.jobs().drain().await;
    let out = command(&app, &["jobs:retry", &doomed]).await.unwrap();
    assert!(!out.contains("counted by batch"), "{out}");
}
