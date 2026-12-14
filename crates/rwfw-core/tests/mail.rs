//! R22: mail on the test's database, through the `memory` transports of the harness. SQLite by
//! default; Postgres with `RWFW_TEST_DATABASE_URL`. The app's clock is frozen at
//! 2026-12-14T10:00:00Z.

use std::path::PathBuf;
use std::sync::Mutex;

use axum::Router;
use chrono::{DateTime, Utc};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::mail::{
    Address, Envelope, FailReason, MailContext, MailError, MailFailure, MailFault, MailState,
    Mailable, Value, context, mailable,
};
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::TransactionTrait;
use serde::{Deserialize, Serialize};

struct Shop;

#[async_trait::async_trait]
impl Module for Shop {
    fn name(&self) -> &str {
        "shop"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn web_root(&self) -> Option<PathBuf> {
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mail"))
    }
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

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Shop)).build().await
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
            .config("mail.transports.primary.password_env", "RWFW_TEST_UNSET_PASSWORD")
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
    let id = app.mail().handle().send(welcome("ana@example.com")).await.unwrap();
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
    assert!(row.message_id.ends_with("@shop.example.com>"), "{}", row.message_id);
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
    app.mail().handle().send(notice("en@example.com")).await.unwrap();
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
    let id = app.mail().handle().send(welcome("retry@example.com")).await.unwrap();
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
    let id = app.mail().handle().send(notice("maybe@example.com")).await.unwrap();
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
    let id = app.mail().handle().send(welcome("two@example.com")).await.unwrap();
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
    let id = app.mail().handle().send(welcome("later@example.com")).await.unwrap();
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
    assert!(location.starts_with("/__rwfw/mail/shop.welcome?sent="), "{location}");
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
    mail.handle().send(notice("other@example.com")).await.unwrap();
    app.jobs().drain().await;
    let id_text = id.to_string();

    let failed = command(&app, &["mail:list", "--state", "failed"]).await.unwrap();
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
    let retried = command(&app, &["mail:retry", &id_text, "--force"]).await.unwrap();
    assert!(retried.contains("Retried job"), "{retried}");
    assert_eq!(mail.ledger(id).await.state, MailState::Queued);
    app.jobs().drain().await;
    assert_eq!(mail.ledger(id).await.state, MailState::Sent);

    let again = command(&app, &["mail:retry", &id_text, "--force"]).await.unwrap_err();
    assert!(again.contains("only failed and uncertain"), "{again}");
    let wrong = command(&app, &["mail:show", "nope"]).await.unwrap_err();
    assert!(wrong.contains("is not a mail id"), "{wrong}");
}

#[rwfw_macros::test(app = boot)]
async fn a_sensitive_mail_is_not_retried_without_its_data(app: TestApp) {
    let mail = app.mail();
    mail.fail_next(MailFault::RefusedRecipients);
    let id = mail.handle().send(welcome("secret@example.com")).await.unwrap();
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
        &["mail:send-test", "--to", "ops@example.com", "--transport", "kept"],
    )
    .await
    .unwrap_err();
    assert!(memory.contains("driver: memory"), "{memory}");
    let missing = command(
        &app,
        &["mail:send-test", "--to", "ops@example.com", "--transport", "nope"],
    )
    .await
    .unwrap_err();
    assert!(missing.contains("does not exist"), "{missing}");
    // Nothing went through the queue or the ledger.
    app.mail().assert_nothing_sent();
}
