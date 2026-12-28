//! R28's dogfood: `/demo/batch`, a chain of three steps and a batch of 50 jobs with `then`,
//! `catch` and `finally`. Each job writes its line and publishes on `demo.batches.{id}`, and the
//! page counts the log again. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestResponse};

/// The token of the page's `<x-stream>`.
fn stream_token(page: &str) -> String {
    let marker = "<rwfw-stream channel=\"";
    let start = page.find(marker).expect("the page has an <x-stream>") + marker.len();
    page[start..start + page[start..].find('"').unwrap()].to_string()
}

/// POST `path` with `form` and the page it goes to.
async fn start(app: &TestApp, path: &str, form: &[(&str, &str)]) -> (i64, String) {
    let response = app.post(path).form(form).await.assert_status(303);
    let location = response.header("location").unwrap().to_string();
    let id: i64 = location
        .strip_prefix("/demo/batch?run=")
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("{location}"));
    (id, location)
}

fn texts(page: &TestResponse, css: &str) -> Vec<String> {
    page.select(css)
        .iter()
        .map(|node| node.text().trim().to_string())
        .collect()
}

async fn log(app: &TestApp, run: i64) -> Vec<String> {
    sql!("SELECT kind, label, outcome FROM demo_batch_log WHERE run = {run} ORDER BY id")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| {
            format!(
                "{}:{}:{}",
                row.try_get::<String>("", "kind").unwrap(),
                row.try_get::<String>("", "label").unwrap(),
                row.try_get::<String>("", "outcome").unwrap()
            )
        })
        .collect()
}

#[rwfw_macros::test]
async fn the_page_has_the_two_buttons(app: TestApp) {
    app.get("/demo/batch")
        .await
        .assert_ok()
        .assert_select_text("#run-chain button", "Run a chain")
        .assert_select_text("#run-batch button", "Run a batch")
        .assert_dont_select("#batch-counters");
    app.get("/demo/batch?run=424242").await.assert_status(404);
}

#[rwfw_macros::test]
async fn a_chain_runs_its_steps_in_order_and_the_page_follows(app: TestApp) {
    let (run, location) = start(&app, "/demo/batch/chain", &[("ms", "1")]).await;
    let page = app.get(&location).await.assert_ok();
    let page = page.assert_select_text("#batch-status", "running");
    assert!(texts(&page, "#chain-steps li").is_empty());
    let token = stream_token(&page.text());
    assert!(token.contains(&format!(".demo.batches.{run}.")), "{token}");

    // The steps are born one at a time, so `drain` goes through all three.
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;
    app.jobs().drain().await.assert_all_completed();
    stream.assert_refresh().await;
    assert_eq!(
        log(&app, run).await,
        ["step:provision:ok", "step:mailboxes:ok", "step:welcome:ok"]
    );
    let page = app.get(&location).await.assert_ok();
    let page = page.assert_select_text("#batch-status", "ended");
    assert_eq!(
        texts(&page, "#chain-steps li"),
        ["provision", "mailboxes", "welcome"]
    );
    page.assert_select_text("#batch-callbacks", "no callback yet");
}

#[rwfw_macros::test]
async fn a_batch_counts_its_fifty_jobs_and_runs_then_and_finally(app: TestApp) {
    let (run, location) = start(&app, "/demo/batch/run", &[("ms", "1")]).await;
    let page = app.get(&location).await.assert_ok();
    let page = page.assert_select_text("#batch-total", "50");
    let page = page.assert_select_text("#batch-pending", "50");
    let page = page.assert_select_text("#batch-completed", "0");
    let page = page.assert_select_text("#batch-status", "running");
    let token = stream_token(&page.text());

    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;
    app.jobs().drain().await.assert_all_completed();
    stream.assert_refresh().await;

    let lines = log(&app, run).await;
    assert_eq!(lines.iter().filter(|l| l.starts_with("item:")).count(), 50);
    assert_eq!(lines.iter().filter(|l| l.ends_with(":failed")).count(), 0);
    assert!(lines.contains(&"then:then:ok".to_string()), "{lines:?}");
    assert!(lines.contains(&"finally:finally:ok".to_string()));
    assert!(!lines.iter().any(|l| l.starts_with("catch:")));

    let page = app.get(&location).await.assert_ok();
    let page = page.assert_select_text("#batch-pending", "0");
    let page = page.assert_select_text("#batch-completed", "50");
    let page = page.assert_select_text("#batch-failed", "0");
    let page = page.assert_select_text("#batch-status", "ended");
    let page = page.assert_select_text("#batch-callbacks", "then");
    page.assert_select_text("#batch-callbacks", "finally");

    // The core's batch agrees with the page.
    let batch = sql!("SELECT batch_id FROM demo_batch_runs WHERE id = {run}")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<Option<String>>("", "batch_id")
        .unwrap()
        .expect("the run keeps its batch");
    let row = sql!(
        "SELECT total, completed, failed, finished_at FROM rwfw_job_batches WHERE id = {batch}"
    )
    .one(app.db())
    .await
    .unwrap();
    assert_eq!(row.try_get::<i64>("", "total").unwrap(), 50);
    assert_eq!(row.try_get::<i64>("", "completed").unwrap(), 50);
    assert_eq!(row.try_get::<i64>("", "failed").unwrap(), 0);
}

#[rwfw_macros::test]
async fn a_batch_with_a_member_that_fails_runs_catch_and_finally_but_not_then(app: TestApp) {
    let (run, location) = start(&app, "/demo/batch/run", &[("ms", "1"), ("fail", "1")]).await;
    app.jobs().drain().await;
    let lines = log(&app, run).await;
    assert!(
        lines.contains(&"item:item-3:failed".to_string()),
        "{lines:?}"
    );
    assert!(lines.contains(&"catch:catch:ok".to_string()));
    assert!(lines.contains(&"finally:finally:ok".to_string()));
    assert!(!lines.iter().any(|l| l.starts_with("then:")), "{lines:?}");
    let page = app.get(&location).await.assert_ok();
    let page = page.assert_select_text("#batch-completed", "49");
    let page = page.assert_select_text("#batch-failed", "1");
    let page = page.assert_select_text("#batch-pending", "0");
    page.assert_select_text("#batch-status", "ended");
}

/// R31's dogfood: with the feature off, the box leaves the page and the form's `fail` counts for
/// nothing.
#[rwfw_macros::test]
async fn the_failure_is_behind_a_feature(app: TestApp) {
    let page = app.get("/demo/batch").await.assert_ok();
    page.assert_select("#run-batch input[name=fail]");
    app.set_feature(mod_demo::batch::BATCH_FAILURE, false).await;
    let page = app.get("/demo/batch").await.assert_ok();
    page.assert_dont_select("#run-batch input[name=fail]");
    let (run, _) = start(&app, "/demo/batch/run", &[("ms", "1"), ("fail", "1")]).await;
    app.jobs().drain().await;
    let lines = log(&app, run).await;
    assert!(
        !lines.iter().any(|line| line.ends_with(":failed")),
        "{lines:?}"
    );
}

/// R32's dogfood: the page and the 50 jobs of the batch cost the same few queries.
#[rwfw_macros::test]
async fn the_page_and_the_batch_do_not_repeat_a_query(app: TestApp) {
    let started = app
        .post("/demo/batch/run")
        .form(&[("ms", "1")])
        .await
        .assert_status(303)
        .assert_no_repeated_queries();
    let location = started.header("location").unwrap().to_string();
    app.jobs().drain().await;
    app.get(&location)
        .await
        .assert_ok()
        .assert_no_repeated_queries();
}
