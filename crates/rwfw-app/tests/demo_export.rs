//! R23: the dogfood's export, a live page. `POST /demo/export` enqueues the job and writes its row,
//! and goes to the export's page; each step of the job writes its percent and then publishes on
//! `demo.exports.{id}`, and the page's stream refreshes. The end is the event `ExportFinished`
//! (R24): its listener in the transaction writes `finished_at`. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.

use mod_demo::events::ExportFinished;
use rwfw_core::sql::sql;
use rwfw_core::testing::TestApp;

/// The dogfood with the `storage:` section the test config does not have.
async fn with_storage() -> TestApp {
    TestApp::builder()
        .manifest_dir(env!("CARGO_MANIFEST_DIR"))
        .config("storage.default", "files")
        .config("storage.disks.files.driver", "local")
        .config("storage.disks.files.root", "storage/files")
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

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

#[rwfw_macros::test(app = with_storage)]
async fn an_export_writes_its_csv_to_the_storage_and_the_page_links_it(app: TestApp) {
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
    // Before the job: no file, no link.
    app.get(&location)
        .await
        .assert_ok()
        .assert_dont_select("#export-download");

    app.jobs().drain().await.assert_all_completed();
    let locator = sql!("SELECT file FROM demo_exports WHERE id = {id}")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<Option<String>>("", "file")
        .unwrap()
        .expect("the export has its file");
    assert!(locator.starts_with("files:exports/"), "{locator}");
    let stored = app.storage().bytes(&locator).expect("the object is stored");
    let csv = String::from_utf8(stored.to_vec()).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 101);
    assert_eq!(lines[0], "row,name,value");
    assert!(lines[1].starts_with("1,"), "{}", lines[1]);
    app.storage().assert_no_pending().await;

    let page = app.get(&location).await.assert_ok();
    let page = page.assert_select_text("#export-download", "Download CSV");
    let link = page.select("#export-download")[0]
        .attr("href")
        .expect("the link")
        .replace("&amp;", "&");
    let served = app.get(&link).await.assert_ok();
    assert_eq!(served.bytes().as_ref(), csv.as_bytes());
    let disposition = served.header("content-disposition").unwrap().to_string();
    assert!(
        disposition.starts_with("attachment; filename=\"export-20"),
        "{disposition}"
    );
    assert!(disposition.contains(".csv\""), "{disposition}");
}

#[rwfw_macros::test]
async fn without_a_storage_the_export_has_no_file(app: TestApp) {
    let response = app
        .post("/demo/export")
        .form(&[("rows", "100")])
        .await
        .assert_status(303);
    let location = response.header("location").unwrap().to_string();
    app.jobs().drain().await.assert_all_completed();
    app.get(&location)
        .await
        .assert_ok()
        .assert_dont_select("#export-download");
}
