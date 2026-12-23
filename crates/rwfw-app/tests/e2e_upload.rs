//! R27: the demo's `<x-upload>` in a real headless Chromium (`chromiumoxide`), as `e2e_bell.rs`
//! drives the bell. A file chosen on `/demo/files` (by the CDP, `DOM.setFileInputFiles`) goes to
//! the disk by the ticket, its token fills the hidden field, "Save" lists it and its link serves
//! the same bytes; a file over the limit says so and leaves the field empty; a "Save" clicked
//! while the file is still going waits and goes out by itself. The second form of the page (a
//! plain multipart one, without Turbo), a file too big for it, an expired link (410) and a PDF
//! served inline under its `sandbox`. A test binary of its own, with the
//! storage on, which the other e2e do not have.
//!
//! Gated behind `RWFW_E2E=1`, as `e2e.rs`.

use std::path::PathBuf;
use std::time::Duration;

use chromiumoxide::cdp::browser_protocol::dom::SetFileInputFilesParams;
use chromiumoxide::cdp::browser_protocol::network::CookieParam;
use chromiumoxide::{Browser, BrowserConfig, Page};
use futures::StreamExt;
use rwfw_core::app::RwfwApp;
use rwfw_core::auth::SESSION_COOKIE;
use rwfw_core::config::{AppConfig, STRICT_CONTENT_SECURITY_POLICY};
use rwfw_core::sql::sql;
use rwfw_core::storage::Serve;
use rwfw_core::testing::{Multipart, TestApp, UserFactory};
use sha2::{Digest, Sha256};

macro_rules! e2e_only {
    () => {
        if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
            eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
            return;
        }
    };
}

async fn build(config: AppConfig) -> anyhow::Result<axum::Router> {
    let mut app = RwfwApp::new(config)
        .web_root(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web"))
        .template_embed(rwfw_app::embed::template_embed())
        .asset_embed(rwfw_app::embed::asset_embed());
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.build().await
}

/// The dogfood served under the strict CSP, with the storage on (the disk is `memory` under the
/// harness), past the slack of "changed since".
async fn served() -> (TestApp, String) {
    let app = TestApp::builder()
        .config(
            "security.content_security_policy",
            STRICT_CONTENT_SECURITY_POLICY,
        )
        .config("storage.default", "files")
        .config("storage.disks.files.driver", "local")
        .config("storage.disks.files.root", "storage/files")
        .boot(build, rwfw_app::run_migrations)
        .await;
    // The bus listens before a page opens, as in `e2e_bell.rs`: on Postgres its first listen is a
    // gap to every subscription, and the page's refresh would take away a form's errors.
    let _bus = app.bus().await;
    let base = app.serve().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    (app, base)
}

struct ProfileDir(PathBuf);

impl Drop for ProfileDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Chromium {
    browser: Browser,
    task: tokio::task::JoinHandle<()>,
    _profile: ProfileDir,
}

impl Chromium {
    async fn launch() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let profile = ProfileDir(std::env::temp_dir().join(format!(
            "rwfw-e2e-upload-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        let config = BrowserConfig::builder()
            .no_sandbox()
            .arg("--disable-dev-shm-usage")
            .user_data_dir(&profile.0)
            .build()
            .expect("browser config");
        let (browser, mut handler) = Browser::launch(config)
            .await
            .unwrap_or_else(|error| panic!("RWFW_E2E=1 but Chromium did not launch: {error}"));
        let task = tokio::spawn(async move { while handler.next().await.is_some() {} });
        Self {
            browser,
            task,
            _profile: profile,
        }
    }

    async fn page(&self) -> Page {
        let page = self
            .browser
            .new_page("about:blank")
            .await
            .expect("new page");
        page.evaluate_on_new_document(
            "window.__errors = []; window.__violations = [];
             window.addEventListener('error', (e) => window.__errors.push(String(e.message)));
             const original = console.error.bind(console);
             console.error = (...args) => { window.__errors.push(args.map(String).join(' ')); original(...args); };
             document.addEventListener('securitypolicyviolation',
               (e) => window.__violations.push(e.violatedDirective + ' ' + e.blockedURI));",
        )
        .await
        .expect("record errors");
        page
    }

    async fn close(mut self) {
        let _ = self.browser.close().await;
        self.task.abort();
    }
}

async fn sign_in(page: &Page, base: &str, session: &str) {
    let mut cookie = CookieParam::new(SESSION_COOKIE, session);
    cookie.url = Some(format!("{base}/"));
    page.set_cookie(cookie).await.expect("set the session");
}

async fn eval(page: &Page, script: &str) -> serde_json::Value {
    let json: String = page
        .evaluate(format!("JSON.stringify(({script}) ?? null)"))
        .await
        .unwrap_or_else(|error| panic!("evaluate {script}: {error}"))
        .into_value()
        .unwrap_or_else(|error| panic!("value of {script}: {error}"));
    serde_json::from_str(&json).unwrap()
}

async fn wait_until(page: &Page, condition: &str) {
    let script = format!("Boolean({condition})");
    for _ in 0..80 {
        let met = page
            .evaluate(script.as_str())
            .await
            .ok()
            .and_then(|value| value.into_value::<bool>().ok())
            .unwrap_or(false);
        if met {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let at = eval(
        page,
        "({ url: location.href, form: (document.querySelector('form[action=\"/demo/files\"]') \
         || { innerHTML: '' }).innerHTML.slice(0, 900), errors: window.__errors, \
         violations: window.__violations, \
         files: [...document.querySelectorAll('input[type=file]')].map((i) => i.files.length), \
         requests: performance.getEntriesByType('resource').map((e) => e.name + ' ' + e.responseStatus) })",
    )
    .await;
    panic!("never true: {condition}; page: {at}");
}

/// A user with a session: the cookie.
async fn user(app: &TestApp) -> String {
    let user = UserFactory::new().create(app).await;
    app.sign_in(user.id).await;
    app.cookie(SESSION_COOKIE).expect("the session")
}

/// A file of `len` bytes in the temp dir, deleted when dropped. The bytes repeat a pattern that
/// is not constant, so a wrong byte shows.
struct TempFile {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl TempFile {
    fn new(name: &str, len: usize) -> Self {
        let path =
            std::env::temp_dir().join(format!("rwfw-e2e-upload-{}-{name}", std::process::id()));
        let bytes: Vec<u8> = (0..len).map(|i| ((i * 31 + i / 251) % 256) as u8).collect();
        std::fs::write(&path, &bytes).expect("write the file");
        Self { path, bytes }
    }

    fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    fn sha256(&self) -> String {
        Sha256::digest(&self.bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn open_files(page: &Page, base: &str) {
    page.goto(format!("{base}/demo/files"))
        .await
        .expect("goto /demo/files");
    page.wait_for_navigation().await.expect("files loaded");
    // The module of upload.js has run once it has set its flag.
    wait_until(
        page,
        "window.__rwfwUpload && !!document.querySelector('rwfw-upload input[type=file]')",
    )
    .await;
    page.evaluate("window.__mark = 'same document';")
        .await
        .expect("mark the document");
}

/// Choose `file` in the file input, as a person does: the browser fires `change`.
async fn choose(page: &Page, file: &TempFile) {
    let input = page
        .find_element("rwfw-upload input[type=file]")
        .await
        .expect("the file input");
    let mut params = SetFileInputFilesParams::new(vec![file.path.to_string_lossy().into_owned()]);
    params.node_id = Some(input.node_id);
    params.backend_node_id = Some(input.backend_node_id);
    page.execute(params).await.expect("choose the file");
}

const TOKEN: &str = "document.querySelector('input[name=file]').value";
const UPLOAD: &str = "document.querySelector('rwfw-upload')";
const OUTPUT: &str = "document.querySelector('rwfw-upload output')";

/// The upload ended well: the hidden field has the ticket's token and nothing is busy.
const UPLOADED: &str = "document.querySelector('input[name=file]').value !== '' \
                        && !document.querySelector('rwfw-upload').hasAttribute('aria-busy')";

fn listed(name: &str) -> String {
    format!(
        "[...document.querySelectorAll('#files a')].some((a) => a.textContent.trim() === '{name}')"
    )
}

async fn save(page: &Page) {
    page.evaluate(
        "document.querySelector('form[action=\"/demo/files\"] button[type=submit]').click()",
    )
    .await
    .expect("click Save");
}

/// The link of `file` in the list, fetched in the page (its cookie, its CSP): the sha256 of what
/// the server sends.
async fn downloaded_sha256(page: &Page, name: &str) -> String {
    // `evaluate` awaits the promise of the async function.
    page.evaluate(format!(
        "(async () => {{
           const link = [...document.querySelectorAll('#files a')]
             .find((a) => a.textContent.trim() === '{name}');
           const response = await fetch(link.href);
           if (!response.ok) return 'status ' + response.status;
           const digest = await crypto.subtle.digest('SHA-256', await response.arrayBuffer());
           return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, '0')).join('');
         }})()"
    ))
    .await
    .expect("fetch the link")
    .into_value::<String>()
    .expect("the sha256")
}

async fn assert_clean(page: &Page) {
    assert_eq!(eval(page, "window.__mark").await, "same document");
    assert_eq!(eval(page, "window.__errors").await, serde_json::json!([]));
    assert_eq!(
        eval(page, "window.__violations").await,
        serde_json::json!([])
    );
}

#[rwfw_macros::test]
async fn a_file_chosen_is_uploaded_saved_and_downloaded_the_same() {
    e2e_only!();
    let (app, base) = served().await;
    let session = user(&app).await;
    let file = TempFile::new("big.bin", 200 * 1024);
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_files(&page, &base).await;

    choose(&page, &file).await;
    wait_until(&page, UPLOADED).await;
    assert_eq!(
        eval(&page, &format!("{OUTPUT}.textContent")).await,
        file.name()
    );
    assert_eq!(
        eval(&page, &format!("{UPLOAD}.querySelector('progress').hidden")).await,
        true
    );

    save(&page).await;
    wait_until(&page, &listed(&file.name())).await;
    assert_eq!(downloaded_sha256(&page, &file.name()).await, file.sha256());
    app.storage().assert_no_pending().await;
    assert_clean(&page).await;
    chromium.close().await;
}

/// The fetches of the page itself (`/demo/files`) since it loaded: a stream's refresh is one.
const PAGE_FETCHES: &str = "performance.getEntriesByType('resource')\
                            .filter((e) => new URL(e.name).pathname === '/demo/files').length";

#[rwfw_macros::test]
async fn a_refresh_of_the_page_keeps_the_uploaded_file_and_its_token() {
    e2e_only!();
    let (app, base) = served().await;
    let session = user(&app).await;
    let file = TempFile::new("kept.bin", 50 * 1024);
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_files(&page, &base).await;

    choose(&page, &file).await;
    wait_until(&page, UPLOADED).await;
    let token = eval(&page, TOKEN).await;
    let fetches = eval(&page, PAGE_FETCHES).await.as_u64().unwrap();
    // What a bus that listens again sends (a Postgres connection lost and back, or the first
    // listen): every live page GETs itself and morphs. The hidden token is not "typed", so
    // without the <rwfw-upload> kept whole it would come back empty.
    app.bus().await.gap().await;
    wait_until(&page, &format!("{PAGE_FETCHES} > {fetches}")).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(eval(&page, TOKEN).await, token);
    assert_eq!(
        eval(&page, &format!("{OUTPUT}.textContent")).await,
        file.name()
    );

    save(&page).await;
    wait_until(&page, &listed(&file.name())).await;
    assert_eq!(downloaded_sha256(&page, &file.name()).await, file.sha256());
    app.storage().assert_no_pending().await;
    assert_clean(&page).await;
    chromium.close().await;
}

#[rwfw_macros::test]
async fn a_file_over_the_limit_says_so_and_leaves_the_field_empty() {
    e2e_only!();
    let (app, base) = served().await;
    let session = user(&app).await;
    let file = TempFile::new("huge.bin", 2 * 1024 * 1024);
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_files(&page, &base).await;

    choose(&page, &file).await;
    wait_until(
        &page,
        &format!(
            "{OUTPUT}.textContent.includes('larger than') && !{UPLOAD}.hasAttribute('aria-busy')"
        ),
    )
    .await;
    assert_eq!(eval(&page, TOKEN).await, "");
    assert_eq!(
        eval(&page, &format!("{OUTPUT}.textContent")).await,
        "the file is larger than 1048576 bytes"
    );

    // Save with nothing sent: the form stays where it is, the field empty.
    save(&page).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        eval(&page, "document.querySelectorAll('#files li a').length").await,
        0
    );
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([])
    );
    chromium.close().await;
}

#[rwfw_macros::test]
async fn a_save_clicked_while_the_file_goes_waits_and_goes_out_by_itself() {
    e2e_only!();
    let (app, base) = served().await;
    let session = user(&app).await;
    let file = TempFile::new("slow.bin", 900 * 1024);
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_files(&page, &base).await;

    // The send starts a second late: the click comes while the upload is busy, whatever the speed
    // of the disk.
    page.evaluate(
        "const send = XMLHttpRequest.prototype.send;
         XMLHttpRequest.prototype.send = function (body) {
           setTimeout(() => send.call(this, body), 1000);
         };",
    )
    .await
    .expect("slow the send");
    choose(&page, &file).await;
    wait_until(&page, &format!("{UPLOAD}.hasAttribute('aria-busy')")).await;
    save(&page).await;
    wait_until(
        &page,
        &format!("{OUTPUT}.textContent === 'Wait for the upload to finish.'"),
    )
    .await;
    // The form did not go with an empty field: nothing is listed yet.
    assert_eq!(eval(&page, &listed(&file.name())).await, false);

    wait_until(&page, &listed(&file.name())).await;
    assert_eq!(downloaded_sha256(&page, &file.name()).await, file.sha256());
    app.storage().assert_no_pending().await;
    assert_clean(&page).await;
    chromium.close().await;
}

const PLAIN_FORM: &str = "form[action=\"/demo/files/form\"]";

/// Choose `file` in the plain form's input.
async fn choose_plain(page: &Page, file: &TempFile) {
    let input = page
        .find_element(format!("{PLAIN_FORM} input[type=file]"))
        .await
        .expect("the plain form's file input");
    let mut params = SetFileInputFilesParams::new(vec![file.path.to_string_lossy().into_owned()]);
    params.node_id = Some(input.node_id);
    params.backend_node_id = Some(input.backend_node_id);
    page.execute(params).await.expect("choose the file");
}

async fn open_plain(page: &Page, base: &str) {
    page.goto(format!("{base}/demo/files"))
        .await
        .expect("goto /demo/files");
    page.wait_for_navigation().await.expect("files loaded");
    wait_until(
        page,
        &format!("!!document.querySelector('{PLAIN_FORM} input[type=file]')"),
    )
    .await;
}

#[rwfw_macros::test]
async fn the_plain_form_without_turbo_saves_the_file_and_it_downloads_the_same() {
    e2e_only!();
    let (app, base) = served().await;
    let session = user(&app).await;
    let file = TempFile::new("plain.bin", 300 * 1024);
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_plain(&page, &base).await;
    page.evaluate("window.__mark = 'before';").await.unwrap();

    choose_plain(&page, &file).await;
    page.evaluate(format!(
        "document.querySelector('{PLAIN_FORM} button[type=submit]').click()"
    ))
    .await
    .expect("click Upload");
    wait_until(&page, &listed(&file.name())).await;
    // A full navigation: the mark of the old document is gone.
    assert_eq!(
        eval(&page, "window.__mark ?? null").await,
        serde_json::Value::Null
    );
    assert_eq!(downloaded_sha256(&page, &file.name()).await, file.sha256());
    app.storage().assert_no_pending().await;
    chromium.close().await;
}

#[rwfw_macros::test]
async fn a_file_too_large_for_the_plain_form_comes_back_with_the_error() {
    e2e_only!();
    let (app, base) = served().await;
    let session = user(&app).await;
    // Over MAX_BYTES (1 MiB), far below `storage.form_max_mb` (50).
    let file = TempFile::new("huge-plain.bin", 3 * 1024 * 1024);
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_plain(&page, &base).await;

    choose_plain(&page, &file).await;
    page.evaluate(format!(
        "document.querySelector('{PLAIN_FORM} button[type=submit]').click()"
    ))
    .await
    .expect("click Upload");
    // The page, not a reset connection: the field's error is on it.
    wait_until(
        &page,
        "document.querySelector('#upload-error') \
         && document.querySelector('#upload-error').offsetParent !== null",
    )
    .await;
    let message = eval(&page, "document.querySelector('#upload-error').textContent").await;
    assert!(
        message.as_str().is_some_and(|m| m.contains("larger than")),
        "{message}"
    );
    assert_eq!(
        eval(&page, "document.querySelectorAll('#files li a').length").await,
        0
    );
    app.storage().assert_no_pending().await;
    chromium.close().await;
}

#[rwfw_macros::test]
async fn an_expired_link_is_a_410() {
    e2e_only!();
    let (app, base) = served().await;
    let session = user(&app).await;
    let file = TempFile::new("old.bin", 10 * 1024);
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_plain(&page, &base).await;
    choose_plain(&page, &file).await;
    page.evaluate(format!(
        "document.querySelector('{PLAIN_FORM} button[type=submit]').click()"
    ))
    .await
    .expect("click Upload");
    wait_until(&page, &listed(&file.name())).await;
    let link = eval(
        &page,
        &format!(
            "[...document.querySelectorAll('#files a')].find((a) => a.textContent.trim() === '{}').href",
            file.name()
        ),
    )
    .await;
    let link = link.as_str().unwrap().to_string();

    // Past `storage.url_minutes` (60): gone. The link was not fetched before: the browser would
    // answer from its cache (`private, max-age`) without asking the server.
    app.travel(chrono::Duration::hours(3));
    // Navigate by the page itself: `goto` waits for a load event an error page may not fire.
    page.evaluate(format!("location.href = {}", serde_json::json!(link)))
        .await
        .expect("open the link");
    wait_until(
        &page,
        "performance.getEntriesByType('navigation')[0]?.responseStatus === 410",
    )
    .await;
    let status = eval(
        &page,
        "performance.getEntriesByType('navigation')[0].responseStatus",
    )
    .await;
    assert_eq!(status, 410);
    chromium.close().await;
}

/// A PDF's bytes, enough for a type check: the storage serves what it was given.
const PDF: &[u8] = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]>>endobj\n\
trailer<</Root 1 0 R>>\n%%EOF\n";

#[rwfw_macros::test]
async fn a_pdf_served_inline_is_sandboxed_and_the_navigation_completes() {
    e2e_only!();
    let (app, base) = served().await;
    let session = user(&app).await;
    app.post("/demo/files/form")
        .multipart(Multipart::new().file("upload", "doc.pdf", "application/pdf", PDF))
        .csrf_in_body()
        .await
        .assert_redirect("/demo/files");
    let locator = sql!("SELECT locator FROM demo_files")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<String>("", "locator")
        .unwrap();
    let path = app
        .state()
        .storage
        .url(&locator, Serve::inline())
        .expect("the inline URL")
        .replace("&amp;", "&");

    let served = app.get(&path).await.assert_ok();
    assert_eq!(served.bytes().as_ref(), PDF);
    let csp = served
        .header("content-security-policy")
        .unwrap()
        .to_string();
    assert!(csp.contains("sandbox"), "{csp}");
    let disposition = served.header("content-disposition").unwrap().to_string();
    assert!(disposition.starts_with("inline"), "{disposition}");

    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    let navigation =
        tokio::time::timeout(Duration::from_secs(20), page.goto(format!("{base}{path}"))).await;
    // Not asserting on the viewer: only that the navigation did not hang.
    assert!(
        navigation.is_ok(),
        "the navigation to the PDF never completed"
    );
    chromium.close().await;
}
