//! R23: the dogfood's export, a live page. `POST /demo/export` enqueues the job and writes its row,
//! and goes to the export's page; each step of the job writes its percent and then publishes on
//! `demo.exports.{id}`, and the page's stream refreshes. The end is the event `ExportFinished`
//! (R24): its listener in the transaction writes `finished_at`. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.

use mod_demo::events::ExportFinished;
use rwfw_core::sql::sql;
use rwfw_core::testing::TestApp;

/// The token of the page's `<x-stream>`.
fn stream_token(page: &str) -> String {
    let marker = "<rwfw-stream channel=\"";
    let start = page.find(marker).expect("the page has an <x-stream>") + marker.len();
    page[start..start + page[start..].find('"').unwrap()].to_string()
}

#[rwfw_macros::test]
async fn an_export_goes_to_its_live_page(app: TestApp) {
    let response = app
        .post("/demo/export")
        .form(&[("rows", "100")])
        .await
        .assert_status(303);
    let location = response.header("location").unwrap().to_string();
    let id: i64 = location
        .strip_prefix("/demo/exports/")
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("{location}"));

    let page = app.get(&location).await.assert_ok();
    let page = page.assert_select_text("#export-progress", "0% · queued");
    let token = stream_token(&page.text());
    assert!(token.contains(&format!(".demo.exports.{id}.")), "{token}");

    // The job runs; each of its four steps refreshes the page.
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;
    app.jobs().drain().await.assert_all_completed();
    stream.assert_refresh().await;
    app.get(&location)
        .await
        .assert_ok()
        .assert_select_text("#export-progress", "100% · done");

    // The end: `ExportFinished`, and its listener in the transaction marked the export.
    app.events()
        .assert_dispatched_where::<ExportFinished>(|event| event.id == id && event.rows == 100);
    let finished =
        sql!("SELECT COUNT(*) AS n FROM demo_exports WHERE id = {id} AND finished_at IS NOT NULL")
            .one(app.db())
            .await
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap();
    assert_eq!(finished, 1);
}

#[rwfw_macros::test]
async fn an_export_that_does_not_exist_is_not_found(app: TestApp) {
    app.get("/demo/exports/424242").await.assert_status(404);
}
