//! R22: mail on the test's database, through the `memory` transports of the harness. SQLite by
//! default; Postgres with `RWFW_TEST_DATABASE_URL`. The app's clock is frozen at
//! 2026-12-14T10:00:00Z.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::response::Html;
use axum::routing::get;
use chrono::{DateTime, Utc};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::jobs::{Failures, JobId};
use rwfw_core::mail::{
    Address, Delivery, Envelope, FailReason, MailContext, MailError, MailFailure, MailFault,
    MailId, MailSendError, MailState, Mailable, Value, context, mailable,
};
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::{ConnectionTrait, DatabaseBackend, TransactionTrait};
use serde::{Deserialize, Serialize};

struct Shop;

#[async_trait::async_trait]
impl Module for Shop {
    fn name(&self) -> &str {
        "shop"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new().route(declare("/orders/{id}"), get(order_page))
    }

    fn web_root(&self) -> Option<PathBuf> {
        Some(fixtures().join("mail"))
    }
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// A page with the same `route()` as the mail `shop.letter`: relative here.
async fn order_page(State(state): State<AppState>) -> Html<String> {
    Html(
        state
            .view
            .render_to_string("shop/order", context! {})
            .unwrap(),
    )
}

/// The recipients `Welcome::context` ran for, once per run.
static CONTEXTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn contexts_of(email: &str) -> usize {
    CONTEXTS
        .lock()
        .unwrap()
        .iter()
        .filter(|to| *to == email)
        .count()
}

/// The `failed` that ran: the recipient, the reason and `maybe_delivered`.
static FAILURES: Mutex<Vec<(String, FailReason, bool)>> = Mutex::new(Vec::new());

fn failures_of(email: &str) -> Vec<(FailReason, bool)> {
    FAILURES
        .lock()
        .unwrap()
        .iter()
        .filter(|(to, ..)| to == email)
        .map(|(_, reason, maybe)| (*reason, *maybe))
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Welcome {
    to: Address,
    name: String,
    token: String,
}

#[mailable(name = "shop.welcome", attempts = 3)]
impl Mailable for Welcome {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject(format!("Welcome, {}", self.name))
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        CONTEXTS.lock().unwrap().push(self.to.email().to_string());
        Ok(context! { name => self.name, token => self.token })
    }

    fn preview() -> Self {
        Welcome {
            to: Address::parse("ana@example.com").unwrap(),
            name: "Ana".into(),
            token: "t0k3n".into(),
        }
    }

    async fn failed(self, _ctx: &MailContext, failure: MailFailure) -> Result<(), MailError> {
        FAILURES.lock().unwrap().push((
            self.to.email().to_string(),
            failure.reason(),
            failure.maybe_delivered(),
        ));
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Notice {
    to: Address,
    text: String,
    locale: Option<String>,
    skip: bool,
}

#[mailable(
    name = "shop.notice",
    on_uncertain = "skip",
    attempts = 2,
    sensitive = false
)]
impl Mailable for Notice {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone())
            .subject("A notice")
            .header("X-Campaign", "winter")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        if self.skip {
            return Err(MailError::skip("nothing to say"));
        }
        Ok(context! { text => self.text })
    }

    fn preview() -> Self {
        Notice {
            to: Address::parse("ana@example.com").unwrap(),
            text: "hello".into(),
            locale: None,
            skip: false,
        }
    }

    fn locale(&self) -> Option<String> {
        self.locale.clone()
    }

    async fn failed(self, _ctx: &MailContext, failure: MailFailure) -> Result<(), MailError> {
        FAILURES.lock().unwrap().push((
            self.to.email().to_string(),
            failure.reason(),
            failure.maybe_delivered(),
        ));
        Ok(())
    }
}

/// An HTML-only mail with every kind of recipient, an extra header and an attachment.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Letter {
    to: Vec<Address>,
    #[serde(default)]
    cc: Vec<Address>,
    #[serde(default)]
    bcc: Vec<Address>,
    #[serde(default)]
    header: Option<(String, String)>,
    #[serde(default)]
    attach: bool,
}

#[mailable(name = "shop.letter", attempts = 3)]
impl Mailable for Letter {
    fn envelope(&self) -> Envelope {
        let mut to = self.to.iter().cloned();
        let mut envelope = Envelope::to(to.next().expect("a recipient")).subject("Your order");
        for address in to {
            envelope = envelope.also_to(address);
        }
        for address in &self.cc {
            envelope = envelope.cc(address.clone());
        }
        for address in &self.bcc {
            envelope = envelope.bcc(address.clone());
        }
        if let Some((name, value)) = &self.header {
            envelope = envelope.header(name.clone(), value.clone());
        }
        envelope
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        if self.attach {
            ctx.attach("report.csv", "text/csv", b"order,total\n7,10.00\n".to_vec());
        }
        Ok(context! { order_id => 7 })
    }

    fn preview() -> Self {
        letter("ana@example.com")
    }
}

fn letter(email: &str) -> Letter {
    Letter {
        to: vec![Address::parse(email).unwrap()],
        cc: Vec::new(),
        bcc: Vec::new(),
        header: None,
        attach: false,
    }
}

/// A text-only mail, sensitive with its subject in the ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Plain {
    to: Address,
    text: String,
    locale: Option<String>,
}

#[mailable(name = "shop.plain", ledger_subject = true)]
impl Mailable for Plain {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Plain words")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! { text => self.text })
    }

    fn preview() -> Self {
        Plain {
            to: Address::parse("ana@example.com").unwrap(),
            text: "hello".into(),
            locale: None,
        }
    }

    fn locale(&self) -> Option<String> {
        self.locale.clone()
    }
}

/// A mail whose `context` may give up for good, and whose `failed` may send another mail.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Receipt {
    to: Address,
    fatal: bool,
    /// Who `failed` tells, with a `Receipt` that dies too.
    notify: Option<Address>,
}

#[mailable(name = "shop.receipt", attempts = 2)]
impl Mailable for Receipt {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Your receipt")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        if self.fatal {
            return Err(MailError::fatal("the order is gone"));
        }
        Ok(context! {})
    }

    fn preview() -> Self {
        Receipt {
            to: Address::parse("ana@example.com").unwrap(),
            fatal: false,
            notify: None,
        }
    }

    async fn failed(self, ctx: &MailContext, failure: MailFailure) -> Result<(), MailError> {
        FAILURES.lock().unwrap().push((
            self.to.email().to_string(),
            failure.reason(),
            failure.maybe_delivered(),
        ));
        if let Some(notify) = self.notify {
            ctx.state()
                .mail
                .send(Receipt {
                    to: notify,
                    fatal: true,
                    notify: None,
                })
                .await?;
        }
        Ok(())
    }
}

/// A mail whose subject comes from `titled.subject.txt.j2`; the envelope's is not the one sent.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Titled {
    to: Address,
    name: String,
    locale: Option<String>,
}

#[mailable(name = "shop.titled", ledger_subject = true)]
impl Mailable for Titled {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Envelope subject")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! { name => self.name })
    }

    fn preview() -> Self {
        titled("ana@example.com", "42", None)
    }

    fn locale(&self) -> Option<String> {
        self.locale.clone()
    }
}

/// A mail whose envelope and `failed` speak the mail's language, and whose `context` gives up.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Worded {
    to: Address,
    locale: Option<String>,
}

/// The language `Worded::failed` ran in, by recipient.
static SPOKEN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn language() -> String {
    rwfw_core::i18n::current()
        .expect("a mail has a language")
        .t("rwfw.locale.name")
}

#[mailable(
    name = "shop.worded",
    template = "shop/mail/plain",
    attempts = 1,
    ledger_subject = true
)]
impl Mailable for Worded {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject(language())
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Err(MailError::fatal("the order is gone"))
    }

    fn preview() -> Self {
        Worded {
            to: Address::parse("ana@example.com").unwrap(),
            locale: None,
        }
    }

    fn locale(&self) -> Option<String> {
        self.locale.clone()
    }

    async fn failed(self, _ctx: &MailContext, _failure: MailFailure) -> Result<(), MailError> {
        let to = self.to.email().to_string();
        SPOKEN.lock().unwrap().push((to, language()));
        Ok(())
    }
}

/// The same templates as `shop.titled`, sensitive with no subject in the ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Hidden {
    to: Address,
    name: String,
}

#[mailable(name = "shop.hidden", template = "shop/mail/titled")]
impl Mailable for Hidden {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Envelope subject")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! { name => self.name })
    }

    fn preview() -> Self {
        Hidden {
            to: Address::parse("ana@example.com").unwrap(),
            name: "42".into(),
        }
    }
}

fn titled(email: &str, name: &str, locale: Option<&str>) -> Titled {
    Titled {
        to: Address::parse(email).unwrap(),
        name: name.into(),
        locale: locale.map(str::to_string),
    }
}

/// A mail whose `context` writes a row in `shop_stamps`, which the test creates.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stamp {
    to: Address,
}

#[mailable(name = "shop.stamp")]
impl Mailable for Stamp {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Stamped")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let email = self.to.email().to_string();
        let attempt = i32::try_from(ctx.attempt()).unwrap_or(i32::MAX);
        sql!("INSERT INTO shop_stamps (email, attempt) VALUES ({email}, {attempt})")
            .execute(ctx.db())
            .await?;
        Ok(context! {})
    }

    fn preview() -> Self {
        Stamp {
            to: Address::parse("ana@example.com").unwrap(),
        }
    }
}

fn welcome(email: &str) -> Welcome {
    Welcome {
        to: Address::parse(email).unwrap(),
        name: "Ana".into(),
        token: "abc".into(),
    }
}

fn notice(email: &str) -> Notice {
    Notice {
        to: Address::parse(email).unwrap(),
        text: "the shop closes at 6".into(),
        locale: None,
        skip: false,
    }
}

/// The app: the module `shop`, and a web root with the asset the mail `shop.letter` links.
async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config)
        .web_root(fixtures().join("mail-app"))
        .module(Box::new(Shop))
        .build()
        .await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Shop)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-14T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn configured() -> TestAppBuilder {
    TestApp::builder()
        .config("app.title", "Shop")
        .config("app.url", "https://shop.example.com/")
        .config("mail.from", "Shop <noreply@shop.example.com>")
}

async fn boot() -> TestApp {
    boot_with(configured()).await
}

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    let app = builder.boot(build, run_migrations).await;
    app.freeze();
    app.travel_to(start());
    app
}

/// Two SMTP transports of the config: the harness makes both `memory`, with their names.
async fn boot_two() -> TestApp {
    boot_with(
        configured()
            .config("mail.transports.primary.driver", "smtp")
            .config("mail.transports.primary.host", "smtp.example.com")
            .config(
                "mail.transports.primary.password_env",
                "RWFW_TEST_UNSET_PASSWORD",
            )
            .config("mail.transports.primary.username", "shop")
            .config("mail.transports.backup.driver", "smtp")
            .config("mail.transports.backup.host", "smtp.backup.example.com")
            .config("mail.send_by", vec!["primary", "backup"]),
    )
    .await
}

async fn boot_redirected() -> TestApp {
    boot_with(
        configured()
            .config("mail.redirect_to", "qa@shop.example.com")
            .config("mail.redirect_header", true),
    )
    .await
}

#[rwfw_macros::test(app = boot)]
async fn a_mail_goes_through_the_queue_and_the_ledger(app: TestApp) {
    let mail = app.mail();
    let id = app
        .mail()
        .handle()
        .send(welcome("ana@example.com"))
        .await
        .unwrap();
    mail.assert_queued::<Welcome>(|w| w.to.email() == "ana@example.com")
        .await;
    mail.assert_nothing_sent();
    assert_eq!(mail.ledger(id).await.state, MailState::Queued);

    app.jobs().run_due().await.assert_all_completed();

    let sent = mail.last_to("ana@example.com");
    assert_eq!(sent.mailable(), "shop.welcome");
    assert_eq!(sent.subject(), "Welcome, Ana");
    assert_eq!(sent.from().email(), "noreply@shop.example.com");
    // The links are absolute, on app.url.
    assert_eq!(
        sent.link_containing("/start").as_deref(),
        Some("https://shop.example.com/start?token=abc")
    );
    let html = sent.html().unwrap();
    // The CSS of the layout went inline.
    assert!(html.contains("style="), "{html}");
    // Without a .txt.j2, the text part comes from the HTML.
    let text = sent.text();
    assert!(text.contains("Welcome, Ana"), "{text}");
    assert!(!text.contains("<h1>"), "{text}");
    mail.assert_sent::<Welcome>(|sent| sent.is_to("ana@example.com"));

    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Sent);
    assert_eq!(row.transport.as_deref(), Some("memory"));
    // A mail is sensitive by default: the subject stays out of the ledger.
    assert_eq!(row.subject, "<sensitive>");
    assert_eq!(row.sent_at, Some(start()));
    assert!(
        row.message_id.ends_with("@shop.example.com>"),
        "{}",
        row.message_id
    );
}

#[rwfw_macros::test(app = boot)]
async fn a_rolled_back_transaction_takes_the_mail_with_it(app: TestApp) {
    let tx = app.db().begin().await.unwrap();
    app.mail()
        .handle()
        .send_in(&tx, welcome("gone@example.com"))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    app.mail().assert_not_queued::<Welcome>().await;
    app.jobs().run_due().await;
    app.mail().assert_nothing_sent();
}

#[rwfw_macros::test(app = boot)]
async fn the_text_template_and_the_locale(app: TestApp) {
    let mail = app.mail();
    let mut pt = notice("pt@example.com");
    pt.locale = Some("pt-BR".into());
    app.mail().handle().send(pt).await.unwrap();
    app.mail()
        .handle()
        .send(notice("en@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();

    let en = mail.last_to("en@example.com");
    // Not sensitive: the subject is in the ledger.
    assert_eq!(mail.ledger(en.mail_id()).await.subject, "A notice");
    // A .txt.j2 is not escaped.
    assert!(en.text().contains("Notice: the shop closes at 6 & more"));
    assert_eq!(en.header("X-Campaign"), Some("winter"));
    let pt = mail.last_to("pt@example.com");
    assert!(pt.text().contains("Aviso: the shop closes at 6"));
    // The HTML has no pt-BR template: it falls back to notice.html.j2.
    assert!(pt.html().unwrap().contains("the shop closes at 6"));
    assert_eq!(pt.header("Content-Language"), Some("pt-BR"));
}

#[rwfw_macros::test(app = boot)]
async fn a_skip_in_the_context_sends_nothing(app: TestApp) {
    let mut skipped = notice("skip@example.com");
    skipped.skip = true;
    let id = app.mail().handle().send(skipped).await.unwrap();
    app.jobs().run_due().await.assert_all_completed();
    app.mail().assert_nothing_sent();
    let row = app.mail().ledger(id).await;
    assert_eq!(row.state, MailState::Skipped);
    assert!(failures_of("skip@example.com").is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn a_transport_down_is_retried(app: TestApp) {
    let mail = app.mail();
    mail.fail_next(MailFault::Down);
    let id = app
        .mail()
        .handle()
        .send(welcome("retry@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_ran(1);
    mail.assert_nothing_sent();
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Queued);
    assert!(row.last_error.is_some());

    app.travel(chrono::Duration::hours(1));
    app.jobs().drain().await;
    assert_eq!(mail.sent().len(), 1);
    assert_eq!(mail.ledger(id).await.state, MailState::Sent);
}

#[rwfw_macros::test(app = boot)]
async fn refused_recipients_end_the_mail_and_run_failed(app: TestApp) {
    let mail = app.mail();
    mail.fail_next(MailFault::RefusedRecipients);
    let id = mail
        .handle()
        .send(welcome("nobody@example.com"))
        .await
        .unwrap();
    app.jobs().drain().await;
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Failed);
    assert_eq!(row.reason.as_deref(), Some("rejected"));
    assert_eq!(
        failures_of("nobody@example.com"),
        vec![(FailReason::Rejected, false)]
    );
    // The error the ledger keeps does not carry the address.
    let error = row.last_error.unwrap_or_default();
    assert!(!error.contains("nobody@example.com"), "{error}");
}

#[rwfw_macros::test(app = boot)]
async fn an_uncertain_send_with_skip_is_not_sent_again(app: TestApp) {
    let mail = app.mail();
    mail.fail_next(MailFault::Uncertain);
    let id = app
        .mail()
        .handle()
        .send(notice("maybe@example.com"))
        .await
        .unwrap();
    app.jobs().drain().await;
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Uncertain);
    assert_eq!(row.reason.as_deref(), Some("uncertain"));
    assert_eq!(
        failures_of("maybe@example.com"),
        vec![(FailReason::Uncertain, true)]
    );
    app.travel(chrono::Duration::hours(1));
    app.jobs().drain().await;
    // The memory transport kept the uncertain message, and nothing more went out.
    assert_eq!(mail.sent().len(), 1);
}

#[rwfw_macros::test(app = boot_two)]
async fn a_transport_that_does_not_take_the_mail_hands_it_to_the_next(app: TestApp) {
    let mail = app.mail();
    mail.transport("primary").fail_next(MailFault::NotTaken);
    let id = app
        .mail()
        .handle()
        .send(welcome("two@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    assert!(mail.transport("primary").sent().is_empty());
    assert_eq!(mail.transport("backup").sent().len(), 1);
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Sent);
    assert_eq!(row.transport.as_deref(), Some("backup"));
}

#[rwfw_macros::test(app = boot_redirected)]
async fn redirect_to_sends_every_mail_to_one_mailbox(app: TestApp) {
    let mail = app.mail();
    mail.handle()
        .send(welcome("customer@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    let sent = mail.last_to("qa@shop.example.com");
    assert_eq!(sent.envelope_recipients(), ["qa@shop.example.com"]);
    assert_eq!(
        sent.header("X-Rwfw-Original-To"),
        Some("customer@example.com")
    );
}

#[rwfw_macros::test(app = boot)]
async fn render_shows_the_mail_without_sending_it(app: TestApp) {
    let mail = app.mail();
    let rendered = mail.render(Welcome::preview()).await;
    assert_eq!(rendered.subject(), "Welcome, Ana");
    assert!(rendered.html().unwrap().contains("Welcome, Ana"));
    mail.assert_nothing_sent();
    mail.assert_not_queued::<Welcome>().await;
}

#[rwfw_macros::test(app = boot)]
async fn a_cancelled_job_cancels_its_mail(app: TestApp) {
    let mail = app.mail();
    let id = app
        .mail()
        .handle()
        .send(welcome("later@example.com"))
        .await
        .unwrap();
    let job = mail.ledger(id).await.job_id.unwrap();
    let cancelled = app
        .jobs()
        .handle()
        .cancel_in(app.db(), rwfw_core::jobs::JobId(job))
        .await
        .unwrap();
    assert!(cancelled);
    app.jobs().maintain().await;
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Cancelled);
    mail.assert_nothing_sent();
}

#[rwfw_macros::test(app = boot)]
async fn the_dev_page_lists_and_renders_the_mails(app: TestApp) {
    app.get("/__rwfw/mail")
        .from_ip("127.0.0.1")
        .await
        .assert_ok()
        .assert_see("shop.welcome")
        .assert_see("shop.notice")
        .assert_see("pt-BR");
    app.get("/__rwfw/mail/shop.notice?locale=pt-BR")
        .from_ip("127.0.0.1")
        .await
        .assert_ok()
        .assert_see("Aviso: hello")
        // The iframe's src, with the `/` escaped as the templates escape it.
        .assert_see("html?locale=pt-BR");
    let html = app
        .get("/__rwfw/mail/shop.welcome/html")
        .from_ip("127.0.0.1")
        .await
        .assert_ok()
        .assert_see("Welcome, Ana");
    let policy = html.header("content-security-policy").unwrap_or_default();
    assert!(policy.starts_with("sandbox"), "{policy}");
    // The preview's context rolled back, and nothing went in the queue.
    app.mail().assert_not_queued::<Welcome>().await;
    app.get("/__rwfw/mail/shop.nothing")
        .from_ip("127.0.0.1")
        .await
        .assert_not_found();
}

#[rwfw_macros::test(app = boot)]
async fn the_dev_page_sends_a_preview_to_the_dev_transport(app: TestApp) {
    let response = app
        .post("/__rwfw/mail/shop.welcome/send")
        .from_ip("127.0.0.1")
        .form(&[("x", "y")])
        .await;
    assert_eq!(response.status(), 303, "{}", response.text());
    let location = response.header("location").unwrap_or_default().to_string();
    assert!(
        location.starts_with("/__rwfw/mail/shop.welcome?sent="),
        "{location}"
    );
    app.mail()
        .assert_queued::<Welcome>(|w| w.to.email() == "ana@example.com")
        .await;
}

#[rwfw_macros::test(app = boot)]
async fn the_dev_page_is_only_for_the_loopback(app: TestApp) {
    app.get("/__rwfw/mail").await.assert_not_found();
    // A proxy on this machine stands for a client elsewhere.
    app.get("/__rwfw/mail")
        .from_ip("127.0.0.1")
        .header("x-forwarded-for", "203.0.113.5")
        .await
        .assert_not_found();
    // A header the client's address does not read.
    app.get("/__rwfw/mail")
        .from_ip("127.0.0.1")
        .header("forwarded", "for=203.0.113.5")
        .await
        .assert_not_found();
}

/// `<app> __rwfw <args>`, on the app's clock: what it printed, or the error with it.
async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let config = app.config().clone();
    let mut out = Vec::new();
    let result = app
        .clock()
        .scope(rwfw_core::command::run_with(
            &args,
            &config,
            run_migrations,
            Vec::new,
            &mut out,
        ))
        .await;
    let text = String::from_utf8(out).unwrap();
    match result {
        Ok(()) => Ok(text),
        Err(error) => Err(format!("{text}{error:#}")),
    }
}

#[rwfw_macros::test(app = boot)]
async fn the_commands_list_show_and_retry_a_mail(app: TestApp) {
    let mail = app.mail();
    mail.fail_next(MailFault::RefusedRecipients);
    let id = mail.handle().send(notice("cli@example.com")).await.unwrap();
    mail.handle()
        .send(notice("other@example.com"))
        .await
        .unwrap();
    app.jobs().drain().await;
    let id_text = id.to_string();

    let failed = command(&app, &["mail:list", "--state", "failed"])
        .await
        .unwrap();
    assert!(failed.contains(&id_text), "{failed}");
    assert!(failed.contains("cli@example.com"), "{failed}");
    assert!(!failed.contains("other@example.com"), "{failed}");
    let by_recipient = command(&app, &["mail:list", "--to", "OTHER@example.com"])
        .await
        .unwrap();
    assert!(by_recipient.contains("other@example.com"), "{by_recipient}");
    assert!(!by_recipient.contains("cli@example.com"), "{by_recipient}");

    let shown = command(&app, &["mail:show", &id_text]).await.unwrap();
    assert!(shown.contains("failed"), "{shown}");
    assert!(shown.contains("rejected"), "{shown}");
    assert!(shown.contains("job"), "{shown}");

    // The mail has a `failed`, which ran: the retry asks for --force.
    let refused = command(&app, &["mail:retry", &id_text]).await.unwrap_err();
    assert!(refused.contains("--force"), "{refused}");
    let retried = command(&app, &["mail:retry", &id_text, "--force"])
        .await
        .unwrap();
    assert!(retried.contains("Retried job"), "{retried}");
    assert_eq!(mail.ledger(id).await.state, MailState::Queued);
    app.jobs().drain().await;
    assert_eq!(mail.ledger(id).await.state, MailState::Sent);

    let again = command(&app, &["mail:retry", &id_text, "--force"])
        .await
        .unwrap_err();
    assert!(again.contains("only failed and uncertain"), "{again}");
    let wrong = command(&app, &["mail:show", "nope"]).await.unwrap_err();
    assert!(wrong.contains("is not a mail id"), "{wrong}");
}

#[rwfw_macros::test(app = boot)]
async fn a_sensitive_mail_is_not_retried_without_its_data(app: TestApp) {
    let mail = app.mail();
    mail.fail_next(MailFault::RefusedRecipients);
    let id = mail
        .handle()
        .send(welcome("secret@example.com"))
        .await
        .unwrap();
    app.jobs().drain().await;
    let refused = command(&app, &["mail:retry", &id.to_string(), "--force"])
        .await
        .unwrap_err();
    assert!(refused.contains("sensitive"), "{refused}");
    assert_eq!(mail.ledger(id).await.state, MailState::Failed);
}

async fn boot_log() -> TestApp {
    boot_with(
        configured()
            .config("mail.transports.dev.driver", "log")
            .config("mail.transports.kept.driver", "memory")
            .config("mail.send_by", vec!["dev", "kept"]),
    )
    .await
}

#[rwfw_macros::test(app = boot_log)]
async fn send_test_goes_straight_through_a_transport(app: TestApp) {
    let sent = command(&app, &["mail:send-test", "--to", "ops@example.com"])
        .await
        .unwrap();
    assert!(sent.contains("Sent: the transport took it"), "{sent}");
    let memory = command(
        &app,
        &[
            "mail:send-test",
            "--to",
            "ops@example.com",
            "--transport",
            "kept",
        ],
    )
    .await
    .unwrap_err();
    assert!(memory.contains("driver: memory"), "{memory}");
    let missing = command(
        &app,
        &[
            "mail:send-test",
            "--to",
            "ops@example.com",
            "--transport",
            "nope",
        ],
    )
    .await
    .unwrap_err();
    assert!(missing.contains("does not exist"), "{missing}");
    // Nothing went through the queue or the ledger.
    app.mail().assert_nothing_sent();
}

async fn boot_allowed() -> TestApp {
    boot_with(configured().config("mail.allow_domains", vec!["shop.example.com"])).await
}

/// The job of the mail `id`.
async fn job_of(app: &TestApp, id: MailId) -> i64 {
    app.mail()
        .ledger(id)
        .await
        .job_id
        .expect("the mail has a job")
}

async fn job_info(app: &TestApp, job: i64) -> rwfw_core::jobs::JobInfo {
    app.jobs()
        .handle()
        .status_in(app.db(), JobId(job))
        .await
        .unwrap()
        .expect("the job exists")
}

/// Whether the job's row still has its args (the mail's data).
async fn has_args(app: &TestApp, job: i64) -> bool {
    sql!("SELECT CASE WHEN args IS NULL THEN 0 ELSE 1 END AS kept FROM rwfw_jobs WHERE id = {job}")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i32>("", "kept")
        .unwrap()
        == 1
}

/// Args that no worker reads back as the job's type.
async fn garble(app: &TestApp, job: i64) {
    let garbled = r#"{"garbled": true}"#;
    let statement = match app.db().get_database_backend() {
        DatabaseBackend::Sqlite => {
            sql!("UPDATE rwfw_jobs SET args = {garbled} WHERE id = {job}")
        }
        _ => sql!("UPDATE rwfw_jobs SET args = {garbled}::jsonb WHERE id = {job}"),
    };
    assert_eq!(statement.execute(app.db()).await.unwrap(), 1);
}

/// The states of the ledger's rows of `mailable`, sorted.
async fn ledger_states(app: &TestApp, mailable: &str) -> Vec<(String, Option<String>)> {
    let mut states: Vec<(String, Option<String>)> =
        sql!("SELECT state, reason FROM rwfw_mails WHERE mailable = {mailable}")
            .all(app.db())
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.try_get::<String>("", "state").unwrap(),
                    row.try_get::<Option<String>>("", "reason").unwrap(),
                )
            })
            .collect();
    states.sort();
    states
}

fn address(email: &str) -> Address {
    Address::parse(email).unwrap()
}

#[rwfw_macros::test(app = boot)]
async fn the_message_keeps_its_id_across_attempts_and_hides_the_bcc(app: TestApp) {
    let mail = app.mail();
    let mut value = letter("ana@example.com");
    value.cc = vec![address("bob@example.com")];
    value.bcc = vec![address("audit@example.com")];
    let id = mail.handle().send(value).await.unwrap();
    // The first copy may have been taken: `on_uncertain = resend` sends a second one.
    mail.fail_next(MailFault::Uncertain);
    assert_eq!(app.jobs().run_due().await.retrying(), 1);
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Queued);
    assert_eq!(row.uncertain_on.as_deref(), Some("memory"));
    app.travel(chrono::Duration::hours(1));
    app.jobs().drain().await;

    let sent = mail.sent();
    assert_eq!(sent.len(), 2);
    let message_id = format!("<{id}@shop.example.com>");
    assert_eq!(sent[0].message_id(), message_id);
    assert_eq!(sent[1].message_id(), message_id);
    assert_eq!(mail.ledger(id).await.message_id, message_id);
    let second = &sent[1];
    assert_eq!(
        second.envelope_recipients(),
        ["ana@example.com", "bob@example.com", "audit@example.com"]
    );
    let raw = String::from_utf8_lossy(second.raw()).to_string();
    let lines: Vec<String> = raw.lines().map(str::to_ascii_lowercase).collect();
    let has = |start: &str| lines.iter().any(|line| line.starts_with(start));
    assert!(
        has(&format!("message-id: {}", message_id.to_ascii_lowercase())),
        "{raw}"
    );
    assert!(has("auto-submitted: auto-generated"), "{raw}");
    // The date of the attempt, on the app's clock.
    assert!(has("date: mon, 14 dec 2026 11:00:00"), "{raw}");
    assert!(has("cc: bob@example.com"), "{raw}");
    assert!(!has("bcc:"), "{raw}");
    assert!(!raw.contains("audit@example.com"), "{raw}");
}

#[rwfw_macros::test(app = boot)]
async fn an_envelope_that_does_not_check_out_writes_nothing(app: TestApp) {
    let mail = app.mail();
    let tx = app.db().begin().await.unwrap();
    let mut crowded = letter("r0@example.com");
    crowded.to = (0..51)
        .map(|n| address(&format!("r{n}@example.com")))
        .collect();
    let error = mail.handle().send_in(&tx, crowded).await.unwrap_err();
    assert!(matches!(error, MailSendError::Invalid { .. }), "{error}");
    assert!(error.to_string().contains("51 recipients"), "{error}");
    let mut broken = letter("ana@example.com");
    broken.header = Some(("X-Note".into(), "a\r\nBcc: evil@example.com".into()));
    let error = mail.handle().send_in(&tx, broken).await.unwrap_err();
    assert!(error.to_string().contains("line break"), "{error}");
    // No statement ran: on Postgres the sender's transaction is still good.
    let id = mail
        .handle()
        .send_in(&tx, letter("ana@example.com"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(mail.ledger(id).await.state, MailState::Queued);
    assert_eq!(ledger_states(&app, "shop.letter").await.len(), 1);
}

#[rwfw_macros::test(app = boot)]
async fn an_html_mail_gets_its_text_its_absolute_links_and_its_attachment(app: TestApp) {
    let mail = app.mail();
    let mut value = letter("ana@example.com");
    value.attach = true;
    mail.handle().send(value).await.unwrap();
    app.jobs().run_due().await.assert_all_completed();

    let sent = mail.last_to("ana@example.com");
    let html = sent.html().unwrap();
    // route(), asset() and absolute_url() on app.url.
    assert!(
        html.contains(r#"href="https://shop.example.com/shop/orders/7""#),
        "{html}"
    );
    assert!(
        html.contains(r#"src="https://shop.example.com/assets/mark.svg?v="#),
        "{html}"
    );
    assert!(
        html.contains(r#"href="https://shop.example.com/help""#),
        "{html}"
    );
    // The CSS went into the elements, the media query stayed, the remote stylesheet left.
    assert!(html.contains("<h1 style="), "{html}");
    assert!(html.contains("@media"), "{html}");
    assert!(!html.contains("cdn.example.com"), "{html}");
    // The text part, made from the HTML: no hidden preheader, the links in notes.
    let text = sent.text();
    assert!(text.contains("Order 7"), "{text}");
    assert!(!text.contains("A hidden preheader"), "{text}");
    assert!(
        text.contains("https://shop.example.com/shop/orders/7"),
        "{text}"
    );
    assert_eq!(sent.attachments().len(), 1);
    assert_eq!(sent.attachments()[0].name(), "report.csv");
    assert_eq!(sent.attachments()[0].mime(), "text/csv");
    let raw = String::from_utf8_lossy(sent.raw()).to_string();
    assert!(raw.contains("multipart/mixed"), "{raw}");
    assert!(raw.contains("multipart/alternative"), "{raw}");
    assert!(raw.contains(r#"filename="report.csv""#), "{raw}");

    // A page writes the same route() relative.
    let page = app.get("/shop/orders/7").await.assert_ok();
    assert!(
        page.text().contains(r#"href="/shop/orders/7""#),
        "{}",
        page.text()
    );
}

#[rwfw_macros::test(app = boot)]
async fn a_text_only_mail_is_not_escaped_and_falls_back_by_language(app: TestApp) {
    let mail = app.mail();
    let plain = |email: &str, locale: Option<&str>| Plain {
        to: address(email),
        text: "Tom & Jerry <3".into(),
        locale: locale.map(str::to_string),
    };
    mail.handle()
        .send(plain("en@example.com", None))
        .await
        .unwrap();
    mail.handle()
        .send(plain("pt@example.com", Some("pt-br")))
        .await
        .unwrap();
    mail.handle()
        .send(plain("fr@example.com", Some("fr-CA")))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();

    let en = mail.last_to("en@example.com");
    assert!(en.html().is_none());
    assert_eq!(en.text().trim(), "Words: Tom & Jerry <3");
    assert_eq!(en.header("Content-Language"), None);
    let raw = String::from_utf8_lossy(en.raw()).to_string();
    assert!(!raw.contains("multipart"), "{raw}");
    // pt-br is pt-BR; without plain.pt-BR.txt.j2, plain.pt.txt.j2.
    let pt = mail.last_to("pt@example.com");
    assert_eq!(pt.text().trim(), "Palavras: Tom & Jerry <3");
    assert_eq!(pt.header("Content-Language"), Some("pt-BR"));
    // Neither fr-CA nor fr: the base.
    let fr = mail.last_to("fr@example.com");
    assert_eq!(fr.text().trim(), "Words: Tom & Jerry <3");
    assert_eq!(fr.header("Content-Language"), Some("fr-CA"));
    // Sensitive, with ledger_subject: the subject is in the ledger.
    assert_eq!(mail.ledger(en.mail_id()).await.subject, "Plain words");
}

#[rwfw_macros::test(app = boot)]
async fn the_job_of_a_mailable_carries_its_options(app: TestApp) {
    use rwfw_core::jobs::Job;
    use rwfw_core::mail::MailJob;

    // The type's options: what `#[mailable(..)]` set over the defaults of a mail.
    let options = <MailJob<Welcome> as Job>::options();
    assert_eq!(<MailJob<Welcome> as Job>::NAME, "mail:shop.welcome");
    assert_eq!(options.queue, "mail");
    assert_eq!(options.attempts, 3);
    assert!(options.sensitive);
    assert_eq!(options.timeout, Duration::from_secs(300));
    assert_eq!(options.expire_after, Some(Duration::from_secs(24 * 3600)));
    let options = <MailJob<Notice> as Job>::options();
    assert_eq!(options.attempts, 2);
    assert!(!options.sensitive);

    // The rows the enqueue wrote.
    let mail = app.mail();
    let welcome_id = mail
        .handle()
        .send(welcome("job@example.com"))
        .await
        .unwrap();
    let notice_id = mail.handle().send(notice("job@example.com")).await.unwrap();
    for (id, name, sensitive) in [
        (welcome_id, "mail:shop.welcome", 1),
        (notice_id, "mail:shop.notice", 0),
    ] {
        let job = job_of(&app, id).await;
        let info = job_info(&app, job).await;
        assert_eq!(info.name(), name);
        assert_eq!(info.queue(), "mail");
        let row = sql!(
            "SELECT CASE WHEN sensitive THEN 1 ELSE 0 END AS sensitive
               FROM rwfw_jobs WHERE id = {job}"
        )
        .one(app.db())
        .await
        .unwrap();
        assert_eq!(
            row.try_get::<i32>("", "sensitive").unwrap(),
            sensitive,
            "{name}"
        );
    }
}

#[rwfw_macros::test(app = boot_two)]
async fn a_transport_that_asks_to_wait_is_paused_and_the_next_takes_the_mail(app: TestApp) {
    let mail = app.mail();
    mail.transport("primary")
        .fail_next(MailFault::Throttled(Duration::from_secs(120)));
    let id = mail
        .handle()
        .send(welcome("wait@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(mail.ledger(id).await.transport.as_deref(), Some("backup"));
    app.budgets().assert_paused("rwfw.mail.primary").await;
    app.budgets().assert_not_paused("rwfw.mail.backup").await;
    // While the pause lasts, the next mail goes straight to the backup.
    let next = mail
        .handle()
        .send(welcome("next@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(mail.ledger(next).await.transport.as_deref(), Some("backup"));
    assert!(mail.transport("primary").sent().is_empty());
    assert_eq!(mail.transport("backup").sent().len(), 2);
}

#[rwfw_macros::test(app = boot_two)]
async fn a_deferred_mail_fails_the_attempt_without_pausing(app: TestApp) {
    let mail = app.mail();
    mail.transport("primary").fail_next(MailFault::Deferred);
    let id = mail
        .handle()
        .send(welcome("deferred@example.com"))
        .await
        .unwrap();
    assert_eq!(app.jobs().run_due().await.retrying(), 1);
    mail.assert_nothing_sent();
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Queued);
    assert!(row.last_error.unwrap_or_default().contains("deferred"));
    app.budgets().assert_not_paused("rwfw.mail.primary").await;
    app.budgets().assert_not_paused("rwfw.mail.backup").await;
    // The next attempt starts again with the first of send_by.
    app.travel(chrono::Duration::hours(1));
    app.jobs().drain().await;
    assert_eq!(mail.ledger(id).await.transport.as_deref(), Some("primary"));
}

#[rwfw_macros::test(app = boot_two)]
async fn a_refused_message_goes_to_the_next_and_dies_when_both_refuse(app: TestApp) {
    let mail = app.mail();
    mail.transport("primary")
        .fail_next(MailFault::RefusedMessage);
    let first = mail
        .handle()
        .send(welcome("content1@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(
        mail.ledger(first).await.transport.as_deref(),
        Some("backup")
    );

    mail.transport("primary")
        .fail_next(MailFault::RefusedMessage);
    mail.transport("backup")
        .fail_next(MailFault::RefusedMessage);
    let second = mail
        .handle()
        .send(welcome("content2@example.com"))
        .await
        .unwrap();
    app.jobs().drain().await;
    let row = mail.ledger(second).await;
    assert_eq!(row.state, MailState::Failed);
    assert_eq!(row.reason.as_deref(), Some("rejected"));
    assert_eq!(
        failures_of("content2@example.com"),
        vec![(FailReason::Rejected, false)]
    );
}

/// The panel's retry of a dead mail: the ledger opens again with the job, and the mail goes out.
#[rwfw_macros::test(app = boot_two)]
async fn a_dead_mail_retried_from_the_code_goes_out(app: TestApp) {
    let mail = app.mail();
    for transport in ["primary", "backup"] {
        mail.transport(transport)
            .fail_next(MailFault::RefusedMessage);
    }
    let id = mail
        .handle()
        .send(notice("again@example.com"))
        .await
        .unwrap();
    app.jobs().drain().await;
    assert_eq!(mail.ledger(id).await.state, MailState::Failed);
    let jobs = app.jobs().handle().clone();
    let dead = jobs.failures(Failures::dead()).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].name(), "mail:shop.notice");

    jobs.retry(dead[0].id()).await.unwrap();
    assert_eq!(mail.ledger(id).await.state, MailState::Queued);
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(mail.ledger(id).await.state, MailState::Sent);
    assert_eq!(mail.sent().len(), 1);
}

#[rwfw_macros::test(app = boot_two)]
async fn a_refused_message_with_the_other_transport_paused_does_not_kill_the_mail(app: TestApp) {
    let mail = app.mail();
    app.budgets()
        .pause("rwfw.mail.backup", Duration::from_secs(600))
        .await;
    mail.transport("primary")
        .fail_next(MailFault::RefusedMessage);
    let id = mail
        .handle()
        .send(welcome("skipped-backup@example.com"))
        .await
        .unwrap();
    assert_eq!(app.jobs().run_due().await.retrying(), 1);
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Queued);
    assert!(failures_of("skipped-backup@example.com").is_empty());
}

#[rwfw_macros::test(app = boot_two)]
async fn every_transport_paused_makes_the_mail_wait_without_spending_an_attempt(app: TestApp) {
    let mail = app.mail();
    app.budgets()
        .pause("rwfw.mail.primary", Duration::from_secs(600))
        .await;
    app.budgets()
        .pause("rwfw.mail.backup", Duration::from_secs(300))
        .await;
    let id = mail
        .handle()
        .send(welcome("idle@example.com"))
        .await
        .unwrap();
    let ran = app.jobs().run_due().await;
    assert_eq!(ran.len(), 1);
    assert_eq!(ran.completed() + ran.retrying() + ran.dead(), 0);
    // The context did not run, and the attempt went back.
    assert_eq!(contexts_of("idle@example.com"), 0);
    let info = job_info(&app, job_of(&app, id).await).await;
    assert_eq!(info.attempt(), 0);
    let wait = info.run_at() - app.now();
    assert!(
        wait > chrono::Duration::seconds(290) && wait <= chrono::Duration::seconds(300),
        "{wait}"
    );
    assert_eq!(mail.ledger(id).await.state, MailState::Queued);
    // The shortest pause ends: the backup takes it.
    app.travel(chrono::Duration::seconds(301));
    app.jobs().drain().await;
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Sent);
    assert_eq!(row.transport.as_deref(), Some("backup"));
}

#[rwfw_macros::test(app = boot)]
async fn a_mail_past_its_expire_dies_and_runs_failed(app: TestApp) {
    let mail = app.mail();
    let id = mail
        .handle()
        .send(welcome("late@example.com"))
        .await
        .unwrap();
    app.travel(chrono::Duration::hours(25));
    app.jobs().drain().await;
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Failed);
    assert_eq!(row.reason.as_deref(), Some("expired"));
    assert_eq!(
        failures_of("late@example.com"),
        vec![(FailReason::Expired, false)]
    );
    assert_eq!(contexts_of("late@example.com"), 0);
    mail.assert_nothing_sent();
}

#[rwfw_macros::test(app = boot_two)]
async fn five_transports_down_open_the_circuit_and_refused_recipients_do_not(app: TestApp) {
    let mail = app.mail();
    for n in 0..5 {
        mail.transport("primary").fail_next(MailFault::Down);
        mail.handle()
            .send(welcome(&format!("down{n}@example.com")))
            .await
            .unwrap();
    }
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(mail.transport("backup").sent().len(), 5);
    let primary = app.budgets().show("rwfw.mail.primary").await;
    assert!(primary.paused_until.is_some(), "{primary:?}");
    assert_eq!(primary.pause_reason.as_deref(), Some("circuit"));

    // The primary's circuit is open: these go to the backup, which refuses each recipient.
    for n in 0..5 {
        mail.transport("backup")
            .fail_next(MailFault::RefusedRecipients);
        mail.handle()
            .send(welcome(&format!("unknown{n}@example.com")))
            .await
            .unwrap();
    }
    app.jobs().drain().await;
    for n in 0..5 {
        assert_eq!(
            failures_of(&format!("unknown{n}@example.com")),
            vec![(FailReason::Rejected, false)]
        );
    }
    let backup = app.budgets().show("rwfw.mail.backup").await;
    assert_eq!(backup.paused_until, None, "{backup:?}");
    assert_eq!(backup.failures, 0, "{backup:?}");
}

#[rwfw_macros::test(app = boot_two)]
async fn an_uncertain_transport_goes_first_on_the_next_attempt(app: TestApp) {
    let mail = app.mail();
    mail.transport("primary").fail_next(MailFault::NotTaken);
    mail.transport("backup").fail_next(MailFault::Uncertain);
    let id = mail
        .handle()
        .send(welcome("twice@example.com"))
        .await
        .unwrap();
    assert_eq!(app.jobs().run_due().await.retrying(), 1);
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Queued);
    assert_eq!(row.uncertain_on.as_deref(), Some("backup"));
    // The next attempt starts with the backup, the second of send_by.
    app.travel(chrono::Duration::hours(1));
    app.jobs().drain().await;
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Sent);
    assert_eq!(row.transport.as_deref(), Some("backup"));
    assert!(mail.transport("primary").sent().is_empty());
    assert_eq!(mail.transport("backup").sent().len(), 2);

    // When the ambiguous transport then does not take the new copy, the next one does.
    mail.transport("primary").fail_next(MailFault::NotTaken);
    mail.transport("backup").fail_next(MailFault::Uncertain);
    let other = mail
        .handle()
        .send(welcome("thrice@example.com"))
        .await
        .unwrap();
    assert_eq!(app.jobs().run_due().await.retrying(), 1);
    mail.transport("backup").fail_next(MailFault::NotTaken);
    app.travel(chrono::Duration::hours(1));
    app.jobs().drain().await;
    let row = mail.ledger(other).await;
    assert_eq!(row.state, MailState::Sent);
    assert_eq!(row.transport.as_deref(), Some("primary"));
}

#[rwfw_macros::test(app = boot)]
async fn a_fatal_context_kills_the_mail_and_a_mail_sent_from_failed_does_not_loop(app: TestApp) {
    let mail = app.mail();
    let id = mail
        .handle()
        .send(Receipt {
            to: address("gone@example.com"),
            fatal: true,
            notify: Some(address("ops@example.com")),
        })
        .await
        .unwrap();
    app.jobs().drain().await;
    let row = mail.ledger(id).await;
    assert_eq!(row.state, MailState::Failed);
    assert_eq!(row.reason.as_deref(), Some("fatal"));
    assert!(
        row.last_error
            .unwrap_or_default()
            .contains("the order is gone")
    );
    assert_eq!(
        failures_of("gone@example.com"),
        vec![(FailReason::Fatal, false)]
    );
    // The receipt the hook sent died too, and its own `failed` did not run.
    assert_eq!(
        ledger_states(&app, "shop.receipt").await,
        vec![
            ("failed".to_string(), Some("fatal".to_string())),
            ("failed".to_string(), Some("fatal".to_string())),
        ]
    );
    assert!(failures_of("ops@example.com").is_empty());
    mail.assert_nothing_sent();
}

#[rwfw_macros::test(app = boot)]
async fn a_sensitive_mail_keeps_its_data_until_failed_runs(app: TestApp) {
    let mail = app.mail();
    let sent = mail
        .handle()
        .send(welcome("kept@example.com"))
        .await
        .unwrap();
    let public = mail
        .handle()
        .send(notice("public@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    // Sent: the data of a sensitive mail leave its job; `sensitive = false` keeps them.
    assert!(!has_args(&app, job_of(&app, sent).await).await);
    assert!(has_args(&app, job_of(&app, public).await).await);

    mail.fail_next(MailFault::RefusedRecipients);
    let dying = mail
        .handle()
        .send(welcome("dying@example.com"))
        .await
        .unwrap();
    let job = job_of(&app, dying).await;
    assert_eq!(app.jobs().run_due().await.dead(), 1);
    // Dead, with `failed` still to run: its data are there for it.
    assert!(has_args(&app, job).await);
    assert!(failures_of("dying@example.com").is_empty());
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(
        failures_of("dying@example.com"),
        vec![(FailReason::Rejected, false)]
    );
    assert!(!has_args(&app, job).await);
}

/// Runs the due jobs until `job` is dead: a job whose args do not decode waits 60 s, ten times.
async fn until_dead(app: &TestApp, job: i64) {
    for _ in 0..20 {
        app.jobs().run_due().await;
        if job_info(app, job).await.state() == rwfw_core::jobs::JobState::Dead {
            return;
        }
        app.travel(chrono::Duration::minutes(10));
    }
    panic!("job #{job} did not die");
}

#[rwfw_macros::test(app = boot)]
async fn the_maintenance_settles_a_mail_whose_job_died_without_its_hook(app: TestApp) {
    let mail = app.mail();
    let garbled = mail
        .handle()
        .send(welcome("garbled@example.com"))
        .await
        .unwrap();
    let job = job_of(&app, garbled).await;
    garble(&app, job).await;
    until_dead(&app, job).await;
    app.jobs().maintain().await;
    let row = mail.ledger(garbled).await;
    assert_eq!(row.state, MailState::Failed);
    assert_eq!(row.reason.as_deref(), Some("abandoned"));

    // A mail that may have gone out before its job died is `uncertain`.
    mail.fail_next(MailFault::Uncertain);
    let unsure = mail
        .handle()
        .send(welcome("unsure@example.com"))
        .await
        .unwrap();
    assert_eq!(app.jobs().run_due().await.retrying(), 1);
    assert_eq!(
        mail.ledger(unsure).await.uncertain_on.as_deref(),
        Some("memory")
    );
    let job = job_of(&app, unsure).await;
    garble(&app, job).await;
    until_dead(&app, job).await;
    app.jobs().maintain().await;
    let row = mail.ledger(unsure).await;
    assert_eq!(row.state, MailState::Uncertain);
    assert_eq!(row.reason.as_deref(), Some("abandoned"));
}

#[rwfw_macros::test(app = boot_allowed)]
async fn allow_domains_take_the_other_recipients_out(app: TestApp) {
    let mail = app.mail();
    let outside = mail
        .handle()
        .send(welcome("ana@example.com"))
        .await
        .unwrap();
    let mut mixed = letter("ana@example.com");
    mixed.cc = vec![address("staff@shop.example.com")];
    mail.handle().send(mixed).await.unwrap();
    app.jobs().run_due().await.assert_all_completed();
    // Every recipient outside: skipped, without `failed`.
    let row = mail.ledger(outside).await;
    assert_eq!(row.state, MailState::Skipped);
    assert!(failures_of("ana@example.com").is_empty());
    let sent = mail.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].envelope_recipients(), ["staff@shop.example.com"]);
}

#[rwfw_macros::test(app = boot)]
async fn the_ledger_forgets_the_final_mails_after_keep_days(app: TestApp) {
    let mail = app.mail();
    mail.handle()
        .send(welcome("old@example.com"))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    let later = mail
        .handle()
        .send(
            Delivery::new(welcome("future@example.com"))
                .run_at(start() + chrono::Duration::days(40)),
        )
        .await
        .unwrap();
    app.travel(chrono::Duration::days(31));
    app.jobs().maintain().await;
    assert_eq!(
        ledger_states(&app, "shop.welcome").await,
        vec![("queued".to_string(), None)]
    );
    assert_eq!(mail.ledger(later).await.state, MailState::Queued);
}

#[rwfw_macros::test]
async fn the_boot_refuses_a_send_by_without_its_transport() {
    let Err(refused) = configured()
        .config("mail.transports.relay.driver", "smtp")
        .config("mail.transports.relay.host", "smtp.example.com")
        .config("mail.send_by", vec!["relay", "nowhere"])
        .try_boot(build, run_migrations)
        .await
    else {
        panic!("the boot took a send_by without its transport");
    };
    assert!(format!("{refused:#}").contains("nowhere"), "{refused:#}");
}

/// The attempts whose `context` wrote a stamp, in order.
async fn stamps(app: &TestApp) -> Vec<i32> {
    sql!("SELECT attempt FROM shop_stamps ORDER BY attempt")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<i32>("", "attempt").unwrap())
        .collect()
}

#[rwfw_macros::test(app = boot)]
async fn the_context_commits_before_the_transport(app: TestApp) {
    sql!("CREATE TABLE shop_stamps (email TEXT NOT NULL, attempt INTEGER NOT NULL)")
        .execute(app.db())
        .await
        .unwrap();
    let mail = app.mail();
    mail.fail_next(MailFault::Down);
    let id = mail
        .handle()
        .send(Stamp {
            to: address("stamp@example.com"),
        })
        .await
        .unwrap();
    assert_eq!(app.jobs().run_due().await.retrying(), 1);
    // The transport did not take it; what the context wrote stays.
    assert_eq!(stamps(&app).await, vec![1]);
    app.travel(chrono::Duration::hours(1));
    app.jobs().drain().await;
    assert_eq!(stamps(&app).await, vec![1, 2]);
    assert_eq!(mail.ledger(id).await.state, MailState::Sent);
}

#[rwfw_macros::test(app = boot)]
async fn a_row_found_sending_follows_on_uncertain_and_a_sent_one_completes(app: TestApp) {
    let mail = app.mail();
    let resend = mail
        .handle()
        .send(welcome("resend@example.com"))
        .await
        .unwrap();
    let skip = mail
        .handle()
        .send(notice("skip-uncertain@example.com"))
        .await
        .unwrap();
    // An earlier run passed the point of no return and left no outcome.
    sql!(
        "UPDATE rwfw_mails SET state = 'sending', run = 0, transport = 'memory'
          WHERE state = 'queued'"
    )
    .execute(app.db())
    .await
    .unwrap();
    app.jobs().drain().await;
    // `on_uncertain = resend`: sent again.
    let row = mail.ledger(resend).await;
    assert_eq!(row.state, MailState::Sent);
    mail.last_to("resend@example.com");
    // `on_uncertain = skip`: not sent again, and `failed` knows it may have arrived.
    let row = mail.ledger(skip).await;
    assert_eq!(row.state, MailState::Uncertain);
    assert_eq!(row.reason.as_deref(), Some("uncertain"));
    assert_eq!(
        failures_of("skip-uncertain@example.com"),
        vec![(FailReason::Uncertain, true)]
    );
    assert!(
        !mail
            .sent()
            .iter()
            .any(|sent| sent.is_to("skip-uncertain@example.com"))
    );

    // A row already `sent`: the job completes without sending.
    let done = mail
        .handle()
        .send(welcome("done@example.com"))
        .await
        .unwrap();
    sql!("UPDATE rwfw_mails SET state = 'sent' WHERE state = 'queued'")
        .execute(app.db())
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(mail.ledger(done).await.state, MailState::Sent);
    assert!(
        !mail
            .sent()
            .iter()
            .any(|sent| sent.is_to("done@example.com"))
    );
    assert_eq!(contexts_of("done@example.com"), 0);
}

#[rwfw_macros::test(app = boot)]
async fn a_subject_template_replaces_the_envelopes_subject(app: TestApp) {
    let mail = app.mail();
    let id = mail
        .handle()
        .send(titled("en@example.com", "42", None))
        .await
        .unwrap();
    // The enqueue knows the envelope only.
    assert_eq!(mail.ledger(id).await.subject, "Envelope subject");
    app.jobs().run_due().await.assert_all_completed();
    let sent = mail.last_to("en@example.com");
    // The template's trailing newline is trimmed.
    assert_eq!(sent.subject(), "Order 42");
    assert_eq!(sent.header("Subject"), Some("Order 42"));
    // The ledger keeps the sent subject (this mail has `ledger_subject`).
    assert_eq!(mail.ledger(id).await.subject, "Order 42");
    // The harness's render and the dev page show it too.
    assert_eq!(mail.render(Titled::preview()).await.subject(), "Order 42");
}

#[rwfw_macros::test(app = boot)]
async fn the_locale_picks_the_subject_template(app: TestApp) {
    let mail = app.mail();
    mail.handle()
        .send(titled("pt@example.com", "7", Some("pt-br")))
        .await
        .unwrap();
    mail.handle()
        .send(titled("fr@example.com", "7", Some("fr-CA")))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(mail.last_to("pt@example.com").subject(), "Pedido 7");
    // Neither fr-CA nor fr: the base template.
    assert_eq!(mail.last_to("fr@example.com").subject(), "Order 7");
}

/// Sent from outside a request, where there is no current locale, and dead at once.
#[rwfw_macros::test(app = boot)]
async fn the_envelope_and_failed_run_in_the_mails_language(app: TestApp) {
    let mail = app.mail();
    for (email, locale, name) in [
        ("pt-worded@example.com", Some("pt-br"), "Português (Brasil)"),
        ("en-worded@example.com", None, "English"),
    ] {
        let id = mail
            .handle()
            .send(Worded {
                to: Address::parse(email).unwrap(),
                locale: locale.map(str::to_string),
            })
            .await
            .unwrap();
        assert_eq!(mail.ledger(id).await.subject, name);
        assert_eq!(app.jobs().run_due().await.dead(), 1);
        // `failed` runs in the next pass.
        app.jobs().run_due().await.assert_all_completed();
        let spoken = SPOKEN.lock().unwrap().clone();
        assert!(
            spoken.contains(&(email.to_string(), name.to_string())),
            "{spoken:?}"
        );
    }
}

#[rwfw_macros::test(app = boot)]
async fn a_subject_from_a_template_is_one_line(app: TestApp) {
    let mail = app.mail();
    mail.handle()
        .send(titled("a@example.com", "7\r\nBcc: x", None))
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(mail.last_to("a@example.com").subject(), "Order 7  Bcc: x");
}

#[rwfw_macros::test(app = boot)]
async fn an_empty_or_long_subject_from_a_template_is_an_error(app: TestApp) {
    let mail = app.mail();
    let id = mail
        .handle()
        .send(titled("empty@example.com", "", None))
        .await
        .unwrap();
    app.jobs().run_due().await;
    mail.assert_nothing_sent();
    let row = mail.ledger(id).await;
    let error = row.last_error.unwrap_or_default();
    assert!(
        error.contains("shop/mail/titled.subject.txt.j2") && error.contains("the subject is empty"),
        "{error}"
    );
    let id = mail
        .handle()
        .send(titled("long@example.com", &"x".repeat(1000), None))
        .await
        .unwrap();
    app.jobs().run_due().await;
    mail.assert_nothing_sent();
    let error = mail.ledger(id).await.last_error.unwrap_or_default();
    assert!(error.contains("at most 998"), "{error}");
}

#[rwfw_macros::test(app = boot)]
async fn without_a_subject_template_the_subject_is_the_envelopes(app: TestApp) {
    let mail = app.mail();
    mail.handle().send(notice("en@example.com")).await.unwrap();
    app.jobs().run_due().await.assert_all_completed();
    let sent = mail.last_to("en@example.com");
    assert_eq!(sent.subject(), "A notice");
    assert_eq!(mail.ledger(sent.mail_id()).await.subject, "A notice");
}

#[rwfw_macros::test(app = boot)]
async fn a_sensitive_mail_with_a_subject_template_logs_sensitive(app: TestApp) {
    let mail = app.mail();
    let id = mail
        .handle()
        .send(Hidden {
            to: Address::parse("s@example.com").unwrap(),
            name: "9".into(),
        })
        .await
        .unwrap();
    app.jobs().run_due().await.assert_all_completed();
    assert_eq!(mail.last_to("s@example.com").subject(), "Order 9");
    assert_eq!(mail.ledger(id).await.subject, "<sensitive>");
}
