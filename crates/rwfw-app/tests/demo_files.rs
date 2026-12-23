//! R27's dogfood: `/demo/files`. The browser's part is `e2e_upload.rs`; here the same flow without
//! one: the ticket from `POST /demo/files/uploads`, the bytes to its URL, the form with the token,
//! and the list with a link that serves the file. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`. Under the harness the disk `files` is `memory`.

use rwfw_core::sql::sql;
use rwfw_core::storage::UploadTicket;
use rwfw_core::testing::{Multipart, TestApp, UserFactory};
use serde_json::json;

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

async fn signed_in(app: &TestApp) {
    let user = UserFactory::new().create(app).await;
    app.sign_in(user.id).await;
}

async fn ticket(app: &TestApp, name: &str, bytes: u64) -> UploadTicket {
    app.post("/demo/files/uploads")
        .json(&json!({ "filename": name, "content_type": "text/plain", "byte_size": bytes }))
        .await
        .assert_ok()
        .json()
}

async fn rows(app: &TestApp) -> i64 {
    sql!("SELECT COUNT(*) AS n FROM demo_files")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap()
}

#[rwfw_macros::test(app = with_storage)]
async fn a_file_sent_straight_to_the_disk_is_saved_and_listed(app: TestApp) {
    signed_in(&app).await;
    app.get("/demo/files")
        .await
        .assert_ok()
        .assert_select("rwfw-upload[data-name=file]")
        .assert_select("form input[name=file][data-rwfw-upload-token]")
        .assert_see("No files yet.");

    let bytes = b"hello, storage".to_vec();
    let ticket = ticket(&app, "hello.txt", bytes.len() as u64).await;
    app.storage().upload(&ticket, bytes.clone()).await;
    app.post("/demo/files")
        .form(&[("file", ticket.token.as_str())])
        .await
        .assert_redirect("/demo/files");
    assert_eq!(rows(&app).await, 1);
    let row = sql!("SELECT filename, byte_size, content_type, locator FROM demo_files")
        .one(app.db())
        .await
        .unwrap();
    assert_eq!(row.try_get::<String>("", "filename").unwrap(), "hello.txt");
    assert_eq!(
        row.try_get::<i64>("", "byte_size").unwrap(),
        bytes.len() as i64
    );
    assert_eq!(
        row.try_get::<String>("", "content_type").unwrap(),
        "text/plain"
    );
    assert!(
        row.try_get::<String>("", "locator")
            .unwrap()
            .starts_with("files:demo/")
    );
    app.storage().assert_no_pending().await;

    let page = app.get("/demo/files").await.assert_ok();
    let page = page.assert_select_text("#files a", "hello.txt");
    let link = page.select("#files a")[0]
        .attr("href")
        .expect("the file has a link")
        .replace("&amp;", "&");
    let served = app.get(&link).await.assert_ok();
    assert_eq!(served.bytes().as_ref(), bytes.as_slice());
    served.assert_header(
        "content-disposition",
        "attachment; filename=\"hello.txt\"; filename*=UTF-8''hello.txt",
    );
}

#[rwfw_macros::test(app = with_storage)]
async fn the_newest_file_comes_first(app: TestApp) {
    for name in ["one.txt", "two.txt"] {
        let ticket = ticket(&app, name, 3).await;
        app.storage().upload(&ticket, b"abc".to_vec()).await;
        app.post("/demo/files")
            .form(&[("file", ticket.token.as_str())])
            .await
            .assert_redirect("/demo/files");
    }
    app.get("/demo/files")
        .await
        .assert_ok()
        .assert_see_in_order(&["two.txt", "one.txt"]);
}

#[rwfw_macros::test(app = with_storage)]
async fn a_ticket_over_one_mebibyte_is_refused_with_its_field(app: TestApp) {
    let response = app
        .post("/demo/files/uploads")
        .json(&json!({
            "filename": "big.bin",
            "content_type": "application/octet-stream",
            "byte_size": 1024 * 1024 + 1,
        }))
        .await
        .assert_unprocessable();
    let body = response.json_value();
    assert!(
        body["errors"]["file"][0]
            .as_str()
            .is_some_and(|message| message.contains("larger than")),
        "{body}"
    );
    app.storage().assert_no_pending().await;
}

#[rwfw_macros::test(app = with_storage)]
async fn a_form_without_a_file_goes_back_with_the_error(app: TestApp) {
    let response = app
        .post("/demo/files")
        .from("/demo/files")
        .form(&[("file", "")])
        .await
        .assert_redirect("/demo/files")
        .assert_errors(&["file"]);
    response
        .follow()
        .await
        .assert_ok()
        .assert_select_text("#file-error", "Choose a file.");
    assert_eq!(rows(&app).await, 0);
}

#[rwfw_macros::test(app = with_storage)]
async fn a_token_that_is_not_a_ticket_goes_back_with_the_error(app: TestApp) {
    app.post("/demo/files")
        .from("/demo/files")
        .form(&[("file", "not-a-token")])
        .await
        .assert_redirect("/demo/files")
        .assert_errors(&["file"]);
    assert_eq!(rows(&app).await, 0);
}

#[rwfw_macros::test]
async fn without_a_storage_section_the_page_says_so(app: TestApp) {
    app.get("/demo/files")
        .await
        .assert_ok()
        .assert_select("#files-off")
        .assert_dont_select("form[action='/demo/files']");
}

/// The multipart form's request: `upload` with `bytes`.
fn upload(name: &str, bytes: Vec<u8>) -> Multipart {
    Multipart::new().file("upload", name, "text/plain", bytes)
}

#[rwfw_macros::test(app = with_storage)]
async fn the_server_side_form_saves_the_file(app: TestApp) {
    signed_in(&app).await;
    app.get("/demo/files")
        .await
        .assert_ok()
        .assert_select(
            "form[action='/demo/files/form'][enctype='multipart/form-data'] input[name=_csrf]",
        )
        .assert_select("form[action='/demo/files/form'] input[type=file][name=upload]");

    let bytes = b"sent by a plain form".to_vec();
    app.post("/demo/files/form")
        .multipart(upload("plain.txt", bytes.clone()))
        .csrf_in_body()
        .await
        .assert_redirect("/demo/files");
    assert_eq!(rows(&app).await, 1);
    app.storage().assert_no_pending().await;
    let locator = sql!("SELECT locator FROM demo_files")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<String>("", "locator")
        .unwrap();
    assert_eq!(app.storage().bytes(&locator).unwrap().as_ref(), bytes);

    let page = app.get("/demo/files").await.assert_ok();
    let page = page.assert_select_text("#files a", "plain.txt");
    let link = page.select("#files a")[0]
        .attr("href")
        .unwrap()
        .replace("&amp;", "&");
    assert_eq!(app.get(&link).await.assert_ok().bytes().as_ref(), bytes);
}

#[rwfw_macros::test(app = with_storage)]
async fn a_file_over_the_limit_goes_back_with_the_error_and_nothing_stays(app: TestApp) {
    signed_in(&app).await;
    let response = app
        .post("/demo/files/form")
        .from("/demo/files")
        .multipart(upload("huge.bin", vec![7u8; 1024 * 1024 + 1]))
        .csrf_in_body()
        .await
        .assert_redirect("/demo/files")
        .assert_errors(&["upload"]);
    // On its own form only, not on the direct upload's.
    response
        .follow()
        .await
        .assert_ok()
        .assert_select("#upload-error")
        .assert_dont_select("#file-error");
    assert_eq!(rows(&app).await, 0);
    app.storage().assert_no_pending().await;
}

#[rwfw_macros::test(app = with_storage)]
async fn the_server_side_form_needs_the_token(app: TestApp) {
    signed_in(&app).await;
    app.post("/demo/files/form")
        .multipart(upload("plain.txt", b"abc".to_vec()))
        .without_csrf()
        .await
        .assert_forbidden();
    assert_eq!(rows(&app).await, 0);
    app.storage().assert_no_pending().await;
}

#[rwfw_macros::test(app = with_storage)]
async fn delete_removes_the_row_and_then_the_object(app: TestApp) {
    signed_in(&app).await;
    app.post("/demo/files/form")
        .multipart(upload("gone.txt", b"bye".to_vec()))
        .csrf_in_body()
        .await
        .assert_redirect("/demo/files");
    let row = sql!("SELECT id, locator FROM demo_files")
        .one(app.db())
        .await
        .unwrap();
    let id: i64 = row.try_get("", "id").unwrap();
    let locator: String = row.try_get("", "locator").unwrap();

    app.get("/demo/files")
        .await
        .assert_ok()
        .assert_select(&format!(
            "form[action='/demo/files/{id}/delete'] input[name=_csrf]"
        ));
    app.post(&format!("/demo/files/{id}/delete"))
        .await
        .assert_redirect("/demo/files");
    assert_eq!(rows(&app).await, 0);
    // The row is gone with the commit; the object goes at the maintenance's round.
    app.storage().assert_stored(&locator);
    app.storage().sweep().await;
    app.storage().assert_missing(&locator);
    app.get("/demo/files")
        .await
        .assert_ok()
        .assert_see("No files yet.");
}
