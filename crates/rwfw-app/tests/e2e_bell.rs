//! R26: the bell in a real headless Chromium (`chromiumoxide`), as `e2e.rs` drives it: a
//! notification reloads the bell's frame and not the page, opening it marks it seen and holds
//! its reloads, "mark all as read" reaches every tab, another user in the same browser does not
//! see the bell of the one before, and the safety net reloads it on a visit. A test binary of its
//! own: its notification puts the bell in every signed-in page, which would add a stream to the
//! pages `e2e.rs` counts.
//!
//! Gated behind `RWFW_E2E=1`, as `e2e.rs`.

use std::path::PathBuf;
use std::time::Duration;

use chromiumoxide::cdp::browser_protocol::network::CookieParam;
use chromiumoxide::cdp::browser_protocol::target::CreateTargetParams;
use chromiumoxide::{Browser, BrowserConfig, Page};
use futures::StreamExt;
use rwfw_core::app::RwfwApp;
use rwfw_core::auth::SESSION_COOKIE;
use rwfw_core::config::{AppConfig, STRICT_CONTENT_SECURITY_POLICY};
use rwfw_core::notifications::{DatabaseMessage, Notification, Recipient, Via, notification};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, UserFactory};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! e2e_only {
    () => {
        if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
            eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
            return;
        }
    };
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pinged {
    n: i64,
}

#[notification(name = "bell_e2e.pinged")]
impl Notification for Pinged {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(format!("Ping {}", self.n)).url("/home")
    }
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

/// The dogfood served under the strict CSP, past the slack of "changed since".
async fn served() -> (TestApp, String) {
    let app = TestApp::builder()
        .config(
            "security.content_security_policy",
            STRICT_CONTENT_SECURITY_POLICY,
        )
        .boot(build, rwfw_app::run_migrations)
        .await;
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
            "rwfw-e2e-bell-{}-{}",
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

    /// A page in a window of its own: a tab behind another one is hidden, and a render of Turbo
    /// caught half way there waits until it comes back, with the frame's next ones behind it.
    async fn page(&self) -> Page {
        let page = self
            .browser
            .new_page(
                CreateTargetParams::builder()
                    .url("about:blank")
                    .new_window(true)
                    .build()
                    .expect("a window"),
            )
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

/// A user with a session: the id and the session's cookie.
async fn user(app: &TestApp) -> (Uuid, String) {
    let user = UserFactory::new().create(app).await;
    app.sign_in(user.id).await;
    let session = app.cookie(SESSION_COOKIE).expect("the session");
    (user.id, session)
}

async fn sign_in(page: &Page, base: &str, session: &str) {
    let mut cookie = CookieParam::new(SESSION_COOKIE, session);
    cookie.url = Some(format!("{base}/"));
    page.set_cookie(cookie).await.expect("set the session");
}

/// Open `/home` and wait for the bell's frame and its stream.
async fn open_home(page: &Page, base: &str) {
    page.goto(format!("{base}/home")).await.expect("goto /home");
    page.wait_for_navigation().await.expect("home loaded");
    wait_until(
        page,
        "!!document.querySelector('turbo-frame[id^=\"rwfw-bell-\"] details[data-rwfw-bell]') \
         && !!document.querySelector('rwfw-stream[connected]')",
    )
    .await;
    page.evaluate("window.__mark = 'same document';")
        .await
        .expect("mark the document");
}

async fn send(app: &TestApp, user: Uuid, n: i64) {
    app.notifications()
        .handle()
        .clone()
        .send(Recipient::user(user), Pinged { n })
        .await
        .unwrap();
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
        "({ url: location.href, bell: (document.querySelector('turbo-frame[id^=\"rwfw-bell-\"]') \
         || { innerHTML: '' }).innerHTML.slice(0, 600) })",
    )
    .await;
    panic!("never true: {condition}; page: {at}");
}

const BADGE: &str = "document.querySelector('[data-rwfw-bell-badge]')";
const BELL: &str = "document.querySelector('details[data-rwfw-bell]')";

fn badge_is(text: &str) -> String {
    format!("{BADGE} && !{BADGE}.hidden && {BADGE}.textContent.trim() === '{text}'")
}

fn listed(title: &str) -> String {
    format!(
        "[...document.querySelectorAll('.rwfw-bell-title')].some((t) => t.textContent.trim() === '{title}')"
    )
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
async fn a_notification_reloads_the_bell_and_not_the_page() {
    e2e_only!();
    let (app, base) = served().await;
    let (ana, session) = user(&app).await;
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_home(&page, &base).await;
    assert_eq!(eval(&page, &format!("{BADGE}.hidden")).await, true);

    send(&app, ana, 1).await;
    wait_until(&page, &badge_is("1")).await;
    wait_until(&page, &listed("Ping 1")).await;
    assert_clean(&page).await;
    chromium.close().await;
}

#[rwfw_macros::test]
async fn opening_the_bell_marks_it_seen_and_holds_its_reloads() {
    e2e_only!();
    let (app, base) = served().await;
    let (ana, session) = user(&app).await;
    send(&app, ana, 1).await;
    send(&app, ana, 2).await;
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_home(&page, &base).await;
    wait_until(&page, &badge_is("2")).await;

    page.evaluate("document.querySelector('summary.rwfw-bell-button').click()")
        .await
        .expect("open the bell");
    wait_until(&page, &format!("{BELL}.open && {BADGE}.hidden")).await;
    let notify = app.notifications().handle().clone();
    for _ in 0..50 {
        if notify.unseen(app.db(), ana).await.unwrap() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(notify.unseen(app.db(), ana).await.unwrap(), 0);

    // One arrives while it is open: the list stays as it is, and the bell open.
    send(&app, ana, 3).await;
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    assert_eq!(eval(&page, &format!("{BELL}.open")).await, true);
    assert_eq!(eval(&page, &listed("Ping 3")).await, false);

    // Closed, it reloads.
    page.evaluate("document.querySelector('summary.rwfw-bell-button').click()")
        .await
        .expect("close the bell");
    wait_until(&page, &listed("Ping 3")).await;
    wait_until(&page, &badge_is("1")).await;
    assert_eq!(eval(&page, &format!("{BELL}.open")).await, false);
    assert_clean(&page).await;
    chromium.close().await;
}

#[rwfw_macros::test]
async fn mark_all_as_read_reaches_every_tab() {
    e2e_only!();
    let (app, base) = served().await;
    let (ana, session) = user(&app).await;
    send(&app, ana, 1).await;
    send(&app, ana, 2).await;
    let chromium = Chromium::launch().await;
    let first = chromium.page().await;
    sign_in(&first, &base, &session).await;
    open_home(&first, &base).await;
    let second = chromium.page().await;
    open_home(&second, &base).await;
    wait_until(&first, &badge_is("2")).await;
    wait_until(&second, &badge_is("2")).await;

    first
        .evaluate(
            "document.querySelector('summary.rwfw-bell-button').click(); \
             document.querySelector('.rwfw-bell-all button').click()",
        )
        .await
        .expect("mark all as read");
    wait_until(&first, "!document.querySelector('.rwfw-bell-unread')").await;
    wait_until(&second, "!document.querySelector('.rwfw-bell-unread')").await;
    wait_until(&second, &format!("{BADGE}.hidden")).await;
    assert_clean(&first).await;
    assert_clean(&second).await;
    chromium.close().await;
}

#[rwfw_macros::test]
async fn another_user_in_the_same_browser_does_not_see_the_bell_before() {
    e2e_only!();
    let (app, base) = served().await;
    let (ana, ana_session) = user(&app).await;
    let (bia, bia_session) = user(&app).await;
    send(&app, ana, 1).await;
    send(&app, bia, 2).await;
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &ana_session).await;
    open_home(&page, &base).await;
    wait_until(&page, &listed("Ping 1")).await;

    let before = eval(
        &page,
        "document.querySelector('turbo-frame[id^=\"rwfw-bell-\"]').id",
    )
    .await;

    // Bia signs in in this browser; the tab visits a page with Turbo. Her page's frame has
    // another id: Turbo drops Ana's permanent frame instead of keeping it.
    sign_in(&page, &base, &bia_session).await;
    page.evaluate("window.Turbo.visit('/home')")
        .await
        .expect("visit");
    let changed = format!(
        "document.querySelector('turbo-frame[id^=\"rwfw-bell-\"]') \
         && document.querySelector('turbo-frame[id^=\"rwfw-bell-\"]').id !== {before}"
    );
    wait_until(&page, &changed).await;
    assert_eq!(eval(&page, &listed("Ping 1")).await, false);
    wait_until(&page, &listed("Ping 2")).await;
    assert_eq!(eval(&page, &listed("Ping 1")).await, false);
    assert_eq!(
        eval(
            &page,
            "document.querySelectorAll('turbo-frame[id^=\"rwfw-bell-\"]').length"
        )
        .await,
        1
    );
    assert_clean(&page).await;
    chromium.close().await;
}

#[rwfw_macros::test]
async fn the_safety_net_reloads_an_old_bell_on_a_visit() {
    e2e_only!();
    let (app, base) = served().await;
    let (ana, session) = user(&app).await;
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_home(&page, &base).await;

    // A row whose notice never came (written by hand, no bus).
    let db = app.db();
    let backend = sea_orm::ConnectionTrait::get_database_backend(db);
    let (id, delivery, user) = (
        Uuid::now_v7().to_string(),
        Uuid::now_v7().to_string(),
        ana.to_string(),
    );
    let uuid = |text: String| match backend {
        sea_orm::DatabaseBackend::Sqlite => sql!("{text}"),
        _ => sql!("{text}::uuid"),
    };
    let (id, delivery, user) = (uuid(id), uuid(delivery), uuid(user));
    let at = Sql::time(chrono::Utc::now());
    sql!(
        "INSERT INTO rwfw_notifications (id, delivery_id, user_id, notification, title, created_at)
         VALUES ({id}, {delivery}, {user}, 'bell_e2e.pinged', 'Quiet row', {at})"
    )
    .execute(db)
    .await
    .unwrap();

    // A visit soon after the load leaves the bell as it is.
    page.evaluate("window.Turbo.visit('/home')")
        .await
        .expect("visit");
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert_eq!(eval(&page, &listed("Quiet row")).await, false);
    // A minute later, the visit reloads it.
    page.evaluate(
        "const realNow = Date.now.bind(Date); Date.now = () => realNow() + 61000; \
         window.Turbo.visit('/home')",
    )
    .await
    .expect("visit later");
    wait_until(&page, &listed("Quiet row")).await;
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));
    chromium.close().await;
}

#[rwfw_macros::test]
async fn an_export_lands_in_the_bell_of_who_asked() {
    e2e_only!();
    let (app, base) = served().await;
    let (_ana, session) = user(&app).await;
    let chromium = Chromium::launch().await;
    let page = chromium.page().await;
    sign_in(&page, &base, &session).await;
    open_home(&page, &base).await;

    // The dogfood: start an export from its form, and land on its page.
    page.evaluate("window.Turbo.visit('/demo/poll')")
        .await
        .expect("visit");
    wait_until(&page, "!!document.querySelector('#start-export button')").await;
    page.evaluate("document.querySelector('#start-export button').click()")
        .await
        .expect("start the export");
    wait_until(
        &page,
        "location.pathname.startsWith('/demo/exports/') \
         && [...document.querySelectorAll('rwfw-stream')].every((s) => s.hasAttribute('connected'))",
    )
    .await;

    app.jobs().drain().await.assert_all_completed();
    wait_until(&page, &badge_is("1")).await;
    wait_until(
        &page,
        "[...document.querySelectorAll('.rwfw-bell-title')]\
         .some((t) => /^Export #\\d+ is ready$/.test(t.textContent.trim()))",
    )
    .await;
    assert_clean(&page).await;
    chromium.close().await;
}
