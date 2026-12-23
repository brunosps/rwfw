//! R27, stage 5: `storage::Form`, the multipart form read by the server. SQLite by default;
//! Postgres with `RWFW_TEST_DATABASE_URL`. Under the harness every disk is `memory`.
//!
//! The body without `Content-Length`, the idle client and the answer after the rest of the body
//! go through a socket ([`TestApp::serve`]), since `TestRequest` hands the body in one piece.

use std::time::Duration;

use axum::Router;
use axum::extract::State;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::MigrationReport;
use rwfw_core::module::Module;
use rwfw_core::storage::{FileRule, Form, Rules};
use rwfw_core::testing::{Multipart, TestApp, TestAppBuilder};
use rwfw_core::view::shared::SharedProps;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use validator::Validate;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRpixels";
const PDF: &[u8] = b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\n";
const KIB: usize = 1024;

#[derive(Debug, serde::Deserialize, Validate)]
struct TicketInput {
    #[validate(length(min = 1, message = "Title is required"))]
    title: String,
    #[serde(default)]
    tags: Vec<String>,
}

/// A ticket with an optional attachment (64 KiB, PDF or image) and up to three photos.
async fn tickets(State(state): State<AppState>, form: Form) -> Result<axum::Json<Value>, AppError> {
    let rules = Rules::new()
        .file(
            "attachment",
            FileRule::new("tickets")
                .max_bytes(64 * KIB as u64)
                .types(["application/pdf", "image/*"])
                .optional(),
        )
        .file(
            "photos",
            FileRule::new("photos")
                .types(["image/*"])
                .max_count(3)
                .optional(),
        );
    let mut form = form.read(&state.storage, rules).await?;
    let input: TicketInput = form.parse()?;
    let fields = form.fields().to_vec();
    let mut files = Vec::new();
    let attachment = form.take("attachment");
    let photos = form.take_all("photos");
    for (field, pending) in attachment
        .into_iter()
        .map(|pending| ("attachment", pending))
        .chain(photos.into_iter().map(|pending| ("photos", pending)))
    {
        let file = pending.claim_in(&state.db).await?;
        files.push(json!({
            "field": field,
            "key": file.key(),
            "size": file.size(),
            "type": file.content_type(),
            "filename": file.filename(),
        }));
    }
    Ok(axum::Json(json!({
        "title": input.title,
        "tags": input.tags,
        "fields": fields,
        "files": files,
    })))
}

/// A report with a required document of any type but SVG, up to `storage.max_file_mb`.
async fn reports(State(state): State<AppState>, form: Form) -> Result<axum::Json<Value>, AppError> {
    let rules = Rules::new().file("doc", FileRule::new("reports"));
    let mut form = form.read(&state.storage, rules).await?;
    let doc = form.take("doc").expect("a required file");
    let file = doc.claim_in(&state.db).await?;
    Ok(axum::Json(
        json!({ "key": file.key(), "size": file.size() }),
    ))
}

async fn page(axum::Extension(shared): axum::Extension<SharedProps>) -> axum::Json<Value> {
    axum::Json(shared.0)
}

struct Forms;

#[async_trait::async_trait]
impl Module for Forms {
    fn name(&self) -> &str {
        "f"
    }

    fn routes(&self) -> Router<AppState> {
        use axum::routing::{get, post};
        Router::new()
            .route("/page", get(page))
            .route("/tickets", post(tickets))
            .route("/reports", post(reports))
    }
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Forms)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = rwfw_core::migration::run_pending_migrations(&db, &[]).await;
    let _ = db.close().await;
    report
}

fn configured() -> TestAppBuilder {
    TestApp::builder()
        .config("storage.default", "files")
        .config("storage.disks.files.driver", "local")
        .config("storage.disks.files.root", "storage/files")
        .config("storage.form_max_mb", 1)
        .config("storage.max_file_mb", 1)
}

async fn boot() -> TestApp {
    boot_with(configured()).await
}

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder.boot(build, run_migrations).await
}

/// Nothing left behind: no object, no pending row (a dropped `Pending` goes in the background).
async fn eventually_empty(app: &TestApp) {
    for _ in 0..200 {
        if app.storage().files("files").is_empty() && app.storage().pending().await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "left behind: {:?}, {:?}",
        app.storage().files("files"),
        app.storage().pending().await
    );
}

async fn page_props(app: &TestApp) -> Value {
    app.get("/f/page").await.assert_ok().json_value()
}

#[tokio::test]
async fn text_and_files_come_in_any_order() {
    let app = boot().await;
    let response = app
        .post("/f/tickets")
        .accept_json()
        .multipart(
            Multipart::new()
                .file("photos", "a.png", "image/png", PNG)
                .text("tags", "a")
                .file(
                    "attachment",
                    "relatório \"final\".pdf",
                    "application/pdf",
                    PDF,
                )
                .text("title", "Oi")
                .file("photos", "b.png", "", PNG)
                .text("tags", "b"),
        )
        .await
        .assert_ok();
    let body = response.json_value();
    assert_eq!(body["title"], "Oi");
    assert_eq!(body["tags"], json!(["a", "b"]));
    assert_eq!(
        body["fields"],
        json!([["tags", "a"], ["title", "Oi"], ["tags", "b"]])
    );
    let files = body["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0]["field"], "attachment");
    assert_eq!(files[0]["type"], "application/pdf");
    // The name is kept cleaned: the quotes go.
    assert_eq!(files[0]["filename"], "relatório final.pdf");
    assert_eq!(files[0]["size"], PDF.len());
    assert!(files[0]["key"].as_str().unwrap().starts_with("tickets/"));
    // The photo sent without a type takes the one of its name.
    assert_eq!(files[2]["type"], "image/png");
    for file in files {
        app.storage().assert_stored(file["key"].as_str().unwrap());
    }
    assert_eq!(
        app.storage()
            .bytes(files[0]["key"].as_str().unwrap())
            .unwrap()
            .as_ref(),
        PDF
    );
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn a_file_without_a_rule_is_an_error_of_its_field() {
    let app = boot().await;
    let response = app
        .post("/f/tickets")
        .accept_json()
        .multipart(
            Multipart::new()
                .text("title", "Oi")
                .file("attachment", "a.pdf", "application/pdf", PDF)
                .file("other", "b.pdf", "application/pdf", PDF),
        )
        .await
        .assert_unprocessable();
    response.assert_json("/errors/other/0", "this field does not take a file");
    eventually_empty(&app).await;
}

#[tokio::test]
async fn max_count_and_take_all() {
    let app = boot().await;
    let photos = |count: usize| {
        (0..count).fold(Multipart::new().text("title", "Oi"), |form, n| {
            form.file("photos", &format!("{n}.png"), "image/png", PNG)
        })
    };
    let response = app
        .post("/f/tickets")
        .accept_json()
        .multipart(photos(3))
        .await
        .assert_ok();
    assert_eq!(response.json_value()["files"].as_array().unwrap().len(), 3);
    let app = boot().await;
    app.post("/f/tickets")
        .accept_json()
        .multipart(photos(4))
        .await
        .assert_unprocessable()
        .assert_json("/errors/photos/0", "send at most 3 files");
    eventually_empty(&app).await;
    // One file where the rule takes one.
    app.post("/f/tickets")
        .accept_json()
        .multipart(
            Multipart::new()
                .text("title", "Oi")
                .file("attachment", "a.pdf", "application/pdf", PDF)
                .file("attachment", "b.pdf", "application/pdf", PDF),
        )
        .await
        .assert_unprocessable()
        .assert_json("/errors/attachment/0", "send one file");
    eventually_empty(&app).await;
}

#[tokio::test]
async fn an_empty_optional_file_is_skipped_and_a_required_one_is_asked_for() {
    let app = boot().await;
    let response = app
        .post("/f/tickets")
        .accept_json()
        .multipart(Multipart::new().text("title", "Oi").no_file("attachment"))
        .await
        .assert_ok();
    assert_eq!(response.json_value()["files"], json!([]));
    app.post("/f/reports")
        .accept_json()
        .multipart(Multipart::new().no_file("doc"))
        .await
        .assert_unprocessable()
        .assert_json("/errors/doc/0", "choose a file");
    // A chosen file that is empty is an error; a text in a file's field is a text.
    app.post("/f/reports")
        .accept_json()
        .multipart(Multipart::new().file("doc", "a.txt", "text/plain", ""))
        .await
        .assert_unprocessable()
        .assert_json("/errors/doc/0", "the file is empty");
    app.post("/f/reports")
        .accept_json()
        .multipart(Multipart::new().text("doc", "not a file"))
        .await
        .assert_unprocessable()
        .assert_json("/errors/doc/0", "choose a file");
    eventually_empty(&app).await;
}

#[tokio::test]
async fn the_type_and_the_bytes_are_checked() {
    let app = boot().await;
    app.post("/f/tickets")
        .accept_json()
        .multipart(Multipart::new().text("title", "Oi").file(
            "attachment",
            "a.csv",
            "text/csv",
            "a,b\n",
        ))
        .await
        .assert_unprocessable()
        .assert_json(
            "/errors/attachment/0",
            "files of type text/csv are not accepted",
        );
    app.post("/f/tickets")
        .accept_json()
        .multipart(Multipart::new().text("title", "Oi").file(
            "photos",
            "a.png",
            "image/png",
            "<html><script>",
        ))
        .await
        .assert_unprocessable()
        .assert_json("/errors/photos/0", "the file is not image/png");
    eventually_empty(&app).await;
}

#[tokio::test]
async fn a_field_error_in_the_middle_deletes_reads_the_rest_and_goes_back() {
    let app = boot().await;
    let response = app
        .post("/f/tickets")
        .from("/f/page")
        .multipart(
            Multipart::new()
                .text("title", "Oi")
                .file("photos", "a.png", "image/png", PNG)
                .file(
                    "attachment",
                    "big.pdf",
                    "application/pdf",
                    [PDF, &vec![b'x'; 100 * KIB]].concat(),
                )
                .text("note", "after the file"),
        )
        .await
        .assert_redirect("/f/page")
        .assert_errors(&["attachment"]);
    drop(response);
    let page = page_props(&app).await;
    assert_eq!(
        page["errors"]["attachment"],
        "the file is larger than 65536 bytes"
    );
    // The field after the failing file was read too.
    assert_eq!(
        page["old"],
        json!({ "title": "Oi", "note": "after the file" })
    );
    eventually_empty(&app).await;
}

#[tokio::test]
async fn parse_runs_the_validator_and_old_comes_back() {
    let app = boot().await;
    app.post("/f/tickets")
        .from("/f/page")
        .multipart(
            Multipart::new()
                .text("title", "")
                .text("tags", "a")
                .text("tags", "b")
                .file("attachment", "a.pdf", "application/pdf", PDF),
        )
        .await
        .assert_redirect("/f/page")
        .assert_errors(&["title"]);
    let page = page_props(&app).await;
    assert_eq!(page["errors"]["title"], "Title is required");
    assert_eq!(page["old"], json!({ "title": "", "tags": ["a", "b"] }));
    // The file of the refused form is deleted when the form drops.
    eventually_empty(&app).await;
}

#[tokio::test]
async fn the_limits_of_the_text() {
    let app = boot_with(configured().config("storage.form_max_mb", 2)).await;
    let long = "a".repeat(64 * KIB + 1);
    app.post("/f/tickets")
        .accept_json()
        .multipart(Multipart::new().text("title", &long))
        .await
        .assert_unprocessable()
        .assert_json("/errors/title/0", "the text is longer than 64 KiB");
    let fits = "a".repeat(60 * KIB);
    let many = (0..18).fold(Multipart::new().text("title", "Oi"), |form, _| {
        form.text("tags", &fits)
    });
    app.post("/f/tickets")
        .accept_json()
        .multipart(many)
        .await
        .assert_unprocessable()
        .assert_json("/errors/tags/0", "the form's text is longer than 1 MiB");
}

#[tokio::test]
async fn at_most_100_parts() {
    let app = boot().await;
    let form = |tags: usize| {
        (0..tags).fold(Multipart::new().text("title", "Oi"), |form, n| {
            form.text("tags", &n.to_string())
        })
    };
    let response = app
        .post("/f/tickets")
        .accept_json()
        .multipart(form(99))
        .await
        .assert_ok();
    assert_eq!(response.json_value()["tags"].as_array().unwrap().len(), 99);
    app.post("/f/tickets")
        .accept_json()
        .multipart(form(100))
        .await
        .assert_status(413)
        .assert_json("/error", "the form has more than 100 parts");
}

#[tokio::test]
async fn a_content_length_over_the_limit_is_refused_before_reading() {
    let app = boot().await;
    app.post("/f/reports")
        .accept_json()
        .multipart(Multipart::new().file(
            "doc",
            "a.bin",
            "application/octet-stream",
            vec![0u8; 1024 * KIB + 1],
        ))
        .await
        .assert_status(413)
        .assert_json("/error", "the form is larger than 1 MB");
    // Nothing was written: the row of a `put` would still be there or its object.
    assert!(app.storage().files("files").is_empty());
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn csrf_in_the_body_lets_the_whole_form_through() {
    let app = boot().await;
    let doc = vec![7u8; 200 * KIB];
    let response = app
        .post("/f/reports")
        .accept_json()
        .csrf_in_body()
        .multipart(Multipart::new().file("doc", "a.bin", "application/octet-stream", doc.clone()))
        .await
        .assert_ok();
    let key = response.json_value()["key"].as_str().unwrap().to_string();
    assert_eq!(app.storage().bytes(&key).unwrap().as_ref(), doc.as_slice());
    // Without the token, neither in the body nor in the header.
    app.post("/f/reports")
        .without_csrf()
        .multipart(Multipart::new().file("doc", "a.bin", "application/octet-stream", doc))
        .await
        .assert_forbidden();
}

#[tokio::test]
async fn a_form_without_javascript_goes_back_to_its_back_field() {
    let app = boot().await;
    // No `Referer`: the `_back` field says where; `_csrf` and `_back` stay out of `old`.
    app.post("/f/tickets")
        .csrf_in_body()
        .multipart(
            Multipart::new()
                .text("_back", "/f/page")
                .text("title", "")
                .text("tags", "a"),
        )
        .await
        .assert_redirect("/f/page")
        .assert_errors(&["title"]);
    let page = page_props(&app).await;
    assert_eq!(page["old"], json!({ "title": "", "tags": "a" }));
}

#[tokio::test]
async fn another_body_is_a_415() {
    let app = boot().await;
    app.post("/f/reports")
        .accept_json()
        .form(&[("doc", "x")])
        .await
        .assert_status(415);
    // The token in a form-encoded body passes the CSRF check too.
    app.post("/f/reports")
        .accept_json()
        .csrf_in_body()
        .form(&[("doc", "x")])
        .await
        .assert_status(415);
}

// --- through a socket -----------------------------------------------------------------------

const BOUNDARY: &str = "rwfw-socket-test";

/// A raw HTTP/1.1 exchange with the served app: the head, then each piece of the body after
/// its pause. Returns the status and the body of the answer, and whether something came back
/// before the last piece was sent.
struct Socket {
    stream: tokio::net::TcpStream,
}

impl Socket {
    async fn open(app: &TestApp) -> Self {
        let url = app.serve().await;
        let address = url.trim_start_matches("http://");
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        Socket { stream }
    }

    async fn head(&mut self, path: &str, length: Option<usize>) {
        let length = match length {
            Some(length) => format!("Content-Length: {length}\r\n"),
            None => "Transfer-Encoding: chunked\r\n".to_string(),
        };
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
             Accept: application/json\r\n\
             Content-Type: multipart/form-data; boundary={BOUNDARY}\r\n\
             Cookie: rwfw_csrf=tok\r\nX-CSRF-Token: tok\r\n{length}\r\n"
        );
        self.stream.write_all(head.as_bytes()).await.unwrap();
    }

    /// Whether the server answered within `wait`, without reading the answer.
    async fn answered_within(&mut self, wait: Duration) -> bool {
        let mut peek = [0u8; 1];
        matches!(
            tokio::time::timeout(wait, self.stream.peek(&mut peek)).await,
            Ok(Ok(n)) if n > 0
        )
    }

    /// The status and body of the answer.
    async fn answer(self) -> (u16, String) {
        read_answer(self.stream).await
    }
}

/// Read the answer to its end (or to an error, once something came).
async fn read_answer(mut reader: impl tokio::io::AsyncRead + Unpin) -> (u16, String) {
    let mut raw = Vec::new();
    let read = async {
        let mut buffer = [0u8; 8192];
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => raw.extend_from_slice(&buffer[..n]),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .expect("an answer within 10 s");
    let text = String::from_utf8_lossy(&raw).to_string();
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status in {text:?}"));
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status, body)
}

fn part_head(name: &str, filename: Option<&str>) -> Vec<u8> {
    let filename = filename.map_or(String::new(), |name| format!("; filename=\"{name}\""));
    format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"{filename}\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes()
}

fn closing() -> Vec<u8> {
    format!("\r\n--{BOUNDARY}--\r\n").into_bytes()
}

fn chunk(bytes: &[u8]) -> Vec<u8> {
    let mut out = format!("{:x}\r\n", bytes.len()).into_bytes();
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
    out
}

#[tokio::test]
async fn a_body_without_length_is_cut_at_the_limit() {
    let app = boot().await;
    let mut socket = Socket::open(&app).await;
    socket.head("/f/reports", None).await;
    let mut body = part_head("doc", Some("a.bin"));
    body.extend_from_slice(&vec![1u8; 1024 * KIB]);
    // The server answers at the limit without reading the rest: the writes go on in their own
    // task, and may fail, while the answer is read before the connection closes.
    let (reader, mut writer) = socket.stream.into_split();
    let writing = tokio::spawn(async move {
        for piece in body.chunks(64 * KIB) {
            if writer.write_all(&chunk(piece)).await.is_err() {
                break;
            }
        }
        writer
    });
    let (status, body) = read_answer(reader).await;
    drop(writing.await);
    assert_eq!(status, 413, "{body}");
    assert!(body.contains("the form is larger than 1 MB"), "{body}");
    eventually_empty(&app).await;
}

#[tokio::test]
async fn a_field_error_answers_after_the_rest_of_the_body() {
    let app = boot().await;
    let mut first = part_head("title", None);
    first.extend_from_slice(b"Oi\r\n");
    first.extend_from_slice(&part_head("attachment", Some("big.pdf")));
    first.extend_from_slice(PDF);
    first.extend_from_slice(&vec![b'x'; 200 * KIB]);
    let mut rest = vec![b'x'; 300 * KIB];
    rest.extend_from_slice(&closing());
    let mut socket = Socket::open(&app).await;
    socket
        .head("/f/tickets", Some(first.len() + rest.len()))
        .await;
    socket.stream.write_all(&first).await.unwrap();
    // The attachment is over its 64 KiB already: the answer waits for the rest of the body.
    assert!(!socket.answered_within(Duration::from_millis(500)).await);
    socket.stream.write_all(&rest).await.unwrap();
    let (status, body) = socket.answer().await;
    assert_eq!(status, 422, "{body}");
    assert!(
        body.contains("the file is larger than 65536 bytes"),
        "{body}"
    );
    eventually_empty(&app).await;
}

#[tokio::test]
async fn an_idle_client_is_cut() {
    let app = boot_with(configured().config("storage.read_idle_secs", 1)).await;
    let mut socket = Socket::open(&app).await;
    socket.head("/f/reports", Some(10 * KIB)).await;
    let mut start = part_head("doc", Some("a.bin"));
    start.extend_from_slice(&[1u8; 100]);
    socket.stream.write_all(&start).await.unwrap();
    let started = std::time::Instant::now();
    let (status, body) = socket.answer().await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("the form stopped arriving for 1 s"), "{body}");
    assert!(started.elapsed() >= Duration::from_millis(900));
    eventually_empty(&app).await;
}

#[tokio::test]
async fn a_big_file_streams_in_small_pieces_and_the_next_part_comes() {
    let app = boot_with(
        configured()
            .config("storage.form_max_mb", 4)
            .config("storage.max_file_mb", 4),
    )
    .await;
    let doc: Vec<u8> = (0..3 * 1024 * KIB).map(|i| (i % 251) as u8).collect();
    let mut body = part_head("doc", Some("a.bin"));
    body.extend_from_slice(&doc);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(&part_head("title", None));
    body.extend_from_slice(b"Oi");
    body.extend_from_slice(&closing());
    let mut socket = Socket::open(&app).await;
    socket.head("/f/reports", None).await;
    for piece in body.chunks(16 * KIB) {
        socket.stream.write_all(&chunk(piece)).await.unwrap();
    }
    socket.stream.write_all(b"0\r\n\r\n").await.unwrap();
    let (status, answer) = socket.answer().await;
    assert_eq!(status, 200, "{answer}");
    let answer: Value = serde_json::from_str(answer.trim()).unwrap_or_else(|_| {
        // A chunked answer: the JSON is between the sizes.
        let start = answer.find('{').unwrap();
        let end = answer.rfind('}').unwrap();
        serde_json::from_str(&answer[start..=end]).unwrap()
    });
    let key = answer["key"].as_str().unwrap();
    assert_eq!(app.storage().bytes(key).unwrap().as_ref(), doc.as_slice());
}

#[tokio::test]
async fn headers_that_never_end_are_cut() {
    let app = boot_with(configured().config("storage.form_max_mb", 4)).await;
    let mut socket = Socket::open(&app).await;
    socket.head("/f/reports", None).await;
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"a.bin\"\r\nX-Pad: "
    )
    .into_bytes();
    body.extend_from_slice(&vec![b'p'; 3 * 1024 * KIB]);
    let (reader, mut writer) = socket.stream.into_split();
    let writing = tokio::spawn(async move {
        for piece in body.chunks(16 * KIB) {
            if writer.write_all(&chunk(piece)).await.is_err() {
                break;
            }
        }
        writer
    });
    let (status, answer) = read_answer(reader).await;
    drop(writing.await);
    assert_eq!(status, 400, "{answer}");
    assert!(
        answer.contains("a part of the form has headers longer than 1 MiB"),
        "{answer}"
    );
    eventually_empty(&app).await;
}
