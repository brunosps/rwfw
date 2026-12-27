//! R26: notifications on the test's database. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`. The app's clock is frozen at 2026-12-22T10:00:00Z.

use std::path::PathBuf;
use std::sync::Mutex;

use axum::Router;
use chrono::{DateTime, Utc};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::i18n;
use rwfw_core::jobs::QueueError;
use rwfw_core::mail::{
    Address, Envelope, MailContext, MailError, Mailable, Value, context, mailable,
};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::notifications::{
    Channel, DatabaseMessage, Feed, MailMessage, MailOut, MailTo, Mark, Notification, Notify,
    NotifyContext, NotifyError, NotifyFailure, Origin, Outcome, Recipient, Skip, To, Via,
    notification,
};
use rwfw_core::scope::Scope;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, TestAppBuilder, UserFactory};
use sea_orm::{ConnectionTrait, DatabaseBackend, TransactionTrait};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// --- the notifications --------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct OrderShipped {
    order: i64,
    number: String,
}

#[notification(name = "shop.order_shipped")]
impl Notification for OrderShipped {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, to: &Recipient) -> DatabaseMessage {
        let title = match to.language() {
            Some("pt-BR") => format!("Pedido {} enviado", self.number),
            _ => format!("Order {} shipped", self.number),
        };
        DatabaseMessage::new(title)
            .body("It arrives in 5 days.")
            .url(format!("/shop/orders/{}", self.order))
            .data(serde_json::json!({ "order": self.order }))
    }

    fn to_mail(&self, to: &MailTo) -> MailOut {
        MailOut::message(
            MailMessage::new(format!("Order {} shipped", self.number))
                .greeting(format!("Hello {},", to.name().unwrap_or("there")))
                .line("It arrives in 5 days.")
                .action("See the order", format!("/shop/orders/{}", self.order)),
        )
    }
}

/// Says the language it is called in: in the bell's title and in the mail's subject.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Speaking {}

fn spoken() -> String {
    i18n::current().map_or_else(|| "none".into(), |locale| locale.tag().to_string())
}

#[notification(name = "shop.speaking")]
impl Notification for Speaking {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(spoken())
    }

    fn to_mail(&self, _to: &MailTo) -> MailOut {
        MailOut::message(MailMessage::new(spoken()).line("Hello."))
    }
}

/// The bell alone, with the title and the url given.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Linked {
    title: String,
    url: String,
    #[serde(default)]
    about: Option<String>,
}

#[notification(name = "shop.linked")]
impl Notification for Linked {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        let message = DatabaseMessage::new(self.title.clone()).url(self.url.clone());
        match &self.about {
            Some(about) => message.about(about.clone()),
            None => message,
        }
    }
}

/// Only to `only`: an empty `via` for everyone else.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Picky {
    only: Uuid,
}

#[notification(name = "shop.picky")]
impl Notification for Picky {
    fn via(&self, to: &Recipient) -> Via<Self> {
        if to.user_id() == Some(self.only) {
            Via::new().database()
        } else {
            Via::new()
        }
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new("Just you")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PaymentFailed {
    invoice: i64,
}

#[notification(name = "billing.payment_failed", mandatory, queue = "billing_alerts")]
impl Notification for PaymentFailed {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(format!("Payment of invoice {} failed", self.invoice))
    }

    fn to_mail(&self, _to: &MailTo) -> MailOut {
        MailOut::message(MailMessage::new("Your payment failed"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OrderDispatched {
    order: i64,
}

#[notification(name = "shop.order_dispatched", renamed_from = "shop.order_sent")]
impl Notification for OrderDispatched {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(format!("Order {} dispatched", self.order))
    }

    fn to_mail(&self, _to: &MailTo) -> MailOut {
        MailOut::message(MailMessage::new(format!("Order {} dispatched", self.order)))
    }
}

fn never(_: &AppConfig) -> bool {
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Switched;

#[notification(name = "shop.switched", when = never)]
impl Notification for Switched {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new("Off")
    }
}

/// A channel of the app no test registers.
struct Push;

impl Channel for Push {
    const NAME: &'static str = "push";
    type Message = String;

    async fn send(
        &self,
        _ctx: &NotifyContext<'_>,
        _to: &Recipient,
        _message: String,
    ) -> Result<(), NotifyFailure> {
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pushed;

#[notification(name = "shop.pushed")]
impl Notification for Pushed {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().to::<Push>()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new("Pushed")
    }
}

impl To<Push> for Pushed {
    fn to(&self, _to: &Recipient) -> Option<String> {
        Some("pushed".into())
    }
}

/// A value as large as the test asks for.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Bulky {
    blob: String,
}

#[notification(name = "shop.bulky")]
impl Notification for Bulky {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new("Bulky")
    }

    fn to_mail(&self, _to: &MailTo) -> MailOut {
        MailOut::message(MailMessage::new("Bulky"))
    }
}

/// The orders `should_send` finds cancelled.
static CANCELLED: Mutex<Vec<i64>> = Mutex::new(Vec::new());

/// Sent with the mail, unless its order was cancelled before the worker ran.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Cancellable {
    order: i64,
}

#[notification(name = "shop.cancellable")]
impl Notification for Cancellable {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().mail()
    }

    fn to_mail(&self, _to: &MailTo) -> MailOut {
        MailOut::message(MailMessage::new(format!("Order {}", self.order)))
    }

    async fn should_send(
        &self,
        _to: &Recipient,
        _ctx: &NotifyContext<'_>,
    ) -> Result<bool, AppError> {
        Ok(!CANCELLED.lock().unwrap().contains(&self.order))
    }
}

/// A mail whose button leaves the app.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct BadAction;

#[notification(name = "shop.bad_action")]
impl Notification for BadAction {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().mail()
    }

    fn to_mail(&self, _to: &MailTo) -> MailOut {
        MailOut::message(MailMessage::new("Click").action("Go", "https://evil.example.com/"))
    }
}

/// A Mailable of the app.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Receipt {
    to: Address,
    number: String,
}

#[mailable(name = "shop.receipt")]
impl Mailable for Receipt {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject(format!("Receipt {}", self.number))
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! { number => self.number })
    }

    fn preview() -> Self {
        Self {
            to: Address::new("ana@example.com").unwrap(),
            number: "1".into(),
        }
    }
}

/// A Mailable that is not sensitive.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LooseReceipt {
    to: Address,
    number: String,
}

#[mailable(
    name = "shop.loose_receipt",
    template = "shop/mail/receipt",
    sensitive = false
)]
impl Mailable for LooseReceipt {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject(format!("Receipt {}", self.number))
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! { number => self.number })
    }

    fn preview() -> Self {
        Self {
            to: Address::new("ana@example.com").unwrap(),
            number: "1".into(),
        }
    }
}

/// Its mail is a Mailable of the app: to the recipient, to someone else, or not sensitive.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Receipted {
    number: String,
    how: String,
}

#[notification(name = "shop.receipted")]
impl Notification for Receipted {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().mail()
    }

    fn to_mail(&self, to: &MailTo) -> MailOut {
        let number = self.number.clone();
        match self.how.as_str() {
            "elsewhere" => MailOut::mailable(Receipt {
                to: Address::new("someone@example.com").unwrap(),
                number,
            }),
            "loose" => MailOut::mailable(LooseReceipt {
                to: to.address().clone(),
                number,
            }),
            _ => MailOut::mailable(Receipt {
                to: to.address().clone(),
                number,
            }),
        }
    }
}

/// What the channel `pager` got: the message, the idempotency key, the attempt, and whether
/// the row `should_send` wrote through the job's connection was visible from the pool.
static PAGED: Mutex<Vec<(String, String, u32, bool)>> = Mutex::new(Vec::new());
/// The markers whose `via` no longer has the pager: a deploy took it out.
static UNPAGED: Mutex<Vec<i64>> = Mutex::new(Vec::new());

/// A channel of the app.
struct Pager;

impl Channel for Pager {
    const NAME: &'static str = "pager";
    type Message = String;

    async fn send(
        &self,
        ctx: &NotifyContext<'_>,
        _to: &Recipient,
        message: String,
    ) -> Result<(), NotifyFailure> {
        let pool = &ctx.state().db;
        let marker = message.len() as i64;
        let visible = sql!("SELECT 1 AS one FROM paged_marks WHERE marker = {marker}")
            .optional(pool)
            .await?
            .is_some();
        PAGED.lock().unwrap().push((
            message.clone(),
            ctx.idempotency_key(),
            ctx.attempt(),
            visible,
        ));
        match message.as_str() {
            "fail-once" if ctx.attempt() == 1 => Err(anyhow::anyhow!("the pager is down").into()),
            "refused" => Err(NotifyFailure::fatal(anyhow::anyhow!(
                "the pager refused it"
            ))),
            _ => Ok(()),
        }
    }
}

fn paged(text: &str) -> Vec<(String, String, u32, bool)> {
    PAGED
        .lock()
        .unwrap()
        .iter()
        .filter(|(message, ..)| message == text)
        .cloned()
        .collect()
}

/// To the pager, with `text` (`none` sends nothing). `should_send` writes a mark through the
/// job's connection, which the pager looks for from the pool.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Paged {
    text: String,
}

#[notification(name = "shop.paged", attempts = 3)]
impl Notification for Paged {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        if UNPAGED.lock().unwrap().contains(&(self.text.len() as i64)) {
            Via::new()
        } else {
            Via::new().to::<Pager>()
        }
    }

    async fn should_send(
        &self,
        _to: &Recipient,
        ctx: &NotifyContext<'_>,
    ) -> Result<bool, AppError> {
        let marker = self.text.len() as i64;
        sql!("INSERT INTO paged_marks (marker) VALUES ({marker})")
            .execute(ctx.db())
            .await?;
        Ok(true)
    }
}

impl To<Pager> for Paged {
    fn to(&self, _to: &Recipient) -> Option<String> {
        (self.text != "none").then(|| self.text.clone())
    }
}

// --- the app ------------------------------------------------------------------------------

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// mod-auth's table of users, as the core reads it, and the pager's marks.
struct Accounts;

#[async_trait::async_trait]
impl Module for Accounts {
    fn name(&self) -> &str {
        "auth"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::with_sqlite(
                "202612220101",
                "create_auth_users",
                "CREATE TABLE auth_users (id UUID PRIMARY KEY, name VARCHAR(255) NOT NULL,
                     email VARCHAR(255) NOT NULL UNIQUE, password_hash VARCHAR(255),
                     created_at TIMESTAMPTZ NOT NULL, updated_at TIMESTAMPTZ NOT NULL,
                     email_verified_at TIMESTAMPTZ, second_factor_at TIMESTAMPTZ, blocked_at TIMESTAMPTZ, blocked_by TEXT, blocked_reason TEXT)",
                "CREATE TABLE auth_users (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL,
                     email TEXT NOT NULL UNIQUE, password_hash TEXT, created_at TEXT NOT NULL,
                     updated_at TEXT NOT NULL, email_verified_at TEXT,
                     second_factor_at TEXT, blocked_at TEXT, blocked_by TEXT, blocked_reason TEXT)",
            ),
            Migration::new(
                "202612220102",
                "create_paged_marks",
                "CREATE TABLE paged_marks (marker BIGINT NOT NULL)",
            ),
        ]
    }
}

/// The Mailables of the shop.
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
        Some(fixtures().join("notifications"))
    }
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config)
        .module(Box::new(Accounts))
        .module(Box::new(Shop))
        .notification_channel(Pager)
        .build()
        .await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Accounts), Box::new(Shop)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-22T10:00:00Z")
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

fn shipped(number: &str) -> OrderShipped {
    OrderShipped {
        order: 7,
        number: number.into(),
    }
}

fn address(email: &str) -> Address {
    Address::new(email).unwrap()
}

/// The jobs of a name, with their queue and args.
async fn jobs_named(app: &TestApp, name: &str) -> Vec<(String, serde_json::Value)> {
    let db = app.db();
    let table = match db.get_database_backend() {
        DatabaseBackend::Sqlite => sql!("rwfw_jobs"),
        _ => sql!("public.rwfw_jobs"),
    };
    let args = match db.get_database_backend() {
        DatabaseBackend::Sqlite => sql!("args"),
        _ => sql!("args::text"),
    };
    sql!("SELECT queue, {args} AS args FROM {table} WHERE name = {name} ORDER BY id")
        .all(db)
        .await
        .unwrap()
        .iter()
        .map(|row| {
            let queue: String = row.try_get("", "queue").unwrap();
            let args: String = row.try_get("", "args").unwrap();
            (queue, serde_json::from_str(&args).unwrap())
        })
        .collect()
}

/// A preference written by hand: the API that writes them is tested on its own.
async fn prefer(app: &TestApp, user: Uuid, notification: &str, channel: &str, enabled: bool) {
    let db = app.db();
    let user = user.to_string();
    let flag = i32::from(enabled);
    let (table, user, enabled) = match db.get_database_backend() {
        DatabaseBackend::Sqlite => (
            sql!("rwfw_notification_prefs"),
            sql!("{user}"),
            sql!("{flag}"),
        ),
        _ => (
            sql!("public.rwfw_notification_prefs"),
            sql!("{user}::uuid"),
            sql!("{enabled}"),
        ),
    };
    let at = rwfw_core::sql::Sql::time(start());
    sql!(
        "INSERT INTO {table} (user_id, notification, channel, enabled, updated_at)
         VALUES ({user}, {notification}, {channel}, {enabled}, {at})"
    )
    .execute(db)
    .await
    .unwrap();
}

// --- the send -----------------------------------------------------------------------------

#[rwfw_macros::test(app = boot)]
async fn a_user_gets_a_row_and_a_job_for_the_mail(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    let sent = notify
        .send(Recipient::user(user), shipped("1042"))
        .await
        .unwrap();
    assert!(!sent.off);
    assert_eq!((sent.stored, sent.queued), (1, 1));
    assert!(sent.opted_out.is_empty());

    let notifications = app.notifications();
    notifications
        .assert_notified::<OrderShipped>(Recipient::user(user))
        .await;
    notifications
        .assert_notified_where::<OrderShipped>(Recipient::user(user), |n| n.number == "1042")
        .await;
    notifications.assert_not_notified::<Linked>().await;
    let rows = notifications.stored(user).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.delivery, sent.id);
    assert_eq!(row.notification, "shop.order_shipped");
    assert_eq!(row.title, "Order 1042 shipped");
    assert_eq!(row.body.as_deref(), Some("It arrives in 5 days."));
    assert_eq!(row.url.as_deref(), Some("/shop/orders/7"));
    assert_eq!(row.data, Some(serde_json::json!({ "order": 7 })));
    assert_eq!(row.tenant, "");
    assert_eq!(row.created_at, start());
    assert_eq!(row.read_at, None);

    let jobs = jobs_named(&app, "notification:shop.order_shipped").await;
    assert_eq!(jobs.len(), 1);
    let (queue, args) = &jobs[0];
    assert_eq!(queue, "notifications");
    assert_eq!(args["channel"], "mail");
    assert_eq!(args["delivery"], sent.id.to_string());
    assert_eq!(args["notification"]["number"], "1042");
}

#[rwfw_macros::test(app = boot)]
async fn the_row_and_the_job_go_with_the_transaction(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    let tx = app.db().begin().await.unwrap();
    let sent = notify
        .send_in(&tx, Recipient::user(user), shipped("1"))
        .await
        .unwrap();
    assert_eq!((sent.stored, sent.queued), (1, 1));
    tx.rollback().await.unwrap();
    assert!(app.notifications().stored(user).await.is_empty());
    assert!(
        jobs_named(&app, "notification:shop.order_shipped")
            .await
            .is_empty()
    );
    app.notifications().assert_nothing_notified().await;

    let tx = app.db().begin().await.unwrap();
    notify
        .send_in(&tx, Recipient::user(user), shipped("2"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let rows = app.notifications().stored(user).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Order 2 shipped");
    app.notifications()
        .assert_notified_where::<OrderShipped>(Recipient::user(user), |n| n.number == "2")
        .await;
}

#[rwfw_macros::test(app = boot)]
async fn an_address_without_an_account_gets_only_the_mail(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let to = Recipient::email(address("guest@example.com"));
    let sent = notify.send(to.clone(), shipped("3")).await.unwrap();
    assert_eq!((sent.stored, sent.queued), (0, 1));
    let jobs = jobs_named(&app, "notification:shop.order_shipped").await;
    assert_eq!(jobs[0].1["to"]["to"]["email"]["email"], "guest@example.com");
    app.notifications()
        .assert_notified::<OrderShipped>(Recipient::email(address("GUEST@example.com")))
        .await;
}

#[rwfw_macros::test(app = boot)]
async fn a_recipient_twice_gets_it_once(app: TestApp) {
    let (ana, bia) = (someone(&app).await, someone(&app).await);
    let notify = app.notifications().handle().clone();
    let sent = notify
        .send(
            vec![
                Recipient::user(ana),
                Recipient::user(bia),
                Recipient::user(ana).locale("pt-BR"),
                Recipient::email(address("guest@example.com")),
                Recipient::email(address("Guest@Example.com")),
                // A user and an address with the same mail are two recipients.
                Recipient::user(bia).mail_to(address("guest@example.com")),
            ],
            shipped("4"),
        )
        .await
        .unwrap();
    assert_eq!((sent.stored, sent.queued), (2, 3));
    // The first of the repeats stays: Ana's row is not in pt-BR.
    assert_eq!(
        app.notifications().stored(ana).await[0].title,
        "Order 4 shipped"
    );
}

#[rwfw_macros::test(app = boot)]
async fn the_language_of_the_recipient_reaches_to_database(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::user(user).locale("pt-BR"), shipped("5"))
        .await
        .unwrap();
    app.notifications()
        .assert_stored(user, |row| row.title == "Pedido 5 enviado")
        .await;
    let jobs = jobs_named(&app, "notification:shop.order_shipped").await;
    assert_eq!(jobs[0].1["to"]["locale"], "pt-BR");
}

/// The recipient's language, else the sender's, else `app.locale`; the job keeps the sender's.
#[rwfw_macros::test(app = boot)]
async fn a_notification_speaks_to_the_recipient_then_as_the_sender_then_as_the_app(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let portuguese = app.state().locale_for("pt-BR");
    let english = app.state().default_locale();
    for (sender, recipient, spoken) in [
        (None, None, "en"),
        (Some(portuguese.clone()), None, "pt-BR"),
        (Some(english), Some("pt-br"), "pt-BR"),
        (Some(portuguese), Some("en"), "en"),
        // No catalog has it: `app.locale`.
        (None, Some("ja"), "en"),
    ] {
        let user = UserFactory::new().create(&app).await;
        let mut to = Recipient::user(user.id);
        if let Some(tag) = recipient {
            to = to.locale(tag);
        }
        let send = notify.send(to, Speaking {});
        match sender.clone() {
            Some(locale) => locale.scope(send).await,
            None => send.await,
        }
        .unwrap();
        app.jobs().drain().await.assert_all_completed();
        let case = format!("{sender:?} to {recipient:?}");
        assert_eq!(
            app.notifications().stored(user.id).await[0].title,
            spoken,
            "{case}"
        );
        assert_eq!(app.mail().last_to(&user.email).subject(), spoken, "{case}");
    }
}

#[rwfw_macros::test(app = boot)]
async fn an_empty_via_writes_nothing(app: TestApp) {
    let (ana, bia) = (someone(&app).await, someone(&app).await);
    let notify = app.notifications().handle().clone();
    let sent = notify
        .send(Recipient::user(bia), Picky { only: ana })
        .await
        .unwrap();
    assert_eq!((sent.stored, sent.queued), (0, 0));
    app.notifications().assert_nothing_notified().await;
    let sent = notify
        .send(
            [Recipient::user(ana), Recipient::user(bia)],
            Picky { only: ana },
        )
        .await
        .unwrap();
    assert_eq!(sent.stored, 1);
    assert!(app.notifications().stored(bia).await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn no_recipient_sends_nothing(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let sent = notify
        .send(Vec::<Recipient>::new(), shipped("6"))
        .await
        .unwrap();
    assert_eq!((sent.stored, sent.queued), (0, 0));
}

#[rwfw_macros::test]
async fn max_recipients_and_the_batches() {
    let app = boot_with(configured().config("notifications.max_recipients", 600)).await;
    let notify = app.notifications().handle().clone();
    let mut users: Vec<Uuid> = Vec::new();
    for _ in 0..601 {
        users.push(someone(&app).await);
    }
    let error = notify
        .send(
            users.iter().map(|user| Recipient::user(*user)),
            shipped("7"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            NotifyError::TooManyRecipients {
                count: 601,
                max: 600,
                ..
            }
        ),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "notification shop.order_shipped: 601 recipients, over notifications.max_recipients \
         (600)"
    );
    app.notifications().assert_nothing_notified().await;

    // 600 rows go in two INSERTs of 500 and 100, the jobs in one.
    let sent = notify
        .send(
            users[..600].iter().map(|user| Recipient::user(*user)),
            shipped("8"),
        )
        .await
        .unwrap();
    assert_eq!((sent.stored, sent.queued), (600, 600));
    assert_eq!(app.notifications().stored(users[599]).await.len(), 1);
    assert_eq!(
        jobs_named(&app, "notification:shop.order_shipped")
            .await
            .len(),
        600
    );
}

#[rwfw_macros::test(app = boot)]
async fn a_url_outside_the_app_refuses_before_any_sql(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    let tx = app.db().begin().await.unwrap();
    for url in [
        "/\t/x",
        "//evil.example.com",
        "/\\evil",
        "https:x",
        "javascript:x",
    ] {
        let error = notify
            .send_in(
                &tx,
                Recipient::user(user),
                Linked {
                    title: "Hi".into(),
                    url: url.into(),
                    about: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "notification shop.linked: the url must be a path of the app, starting with /",
            "{url:?}"
        );
    }
    // The transaction is whole: on Postgres, an error of SQL would have aborted it.
    tx.execute_unprepared("SELECT 1").await.unwrap();
    notify
        .send_in(
            &tx,
            Recipient::user(user),
            Linked {
                title: "Hi".into(),
                url: "/inbox".into(),
                about: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let rows = app.notifications().stored(user).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].url.as_deref(), Some("/inbox"));
}

#[rwfw_macros::test(app = boot)]
async fn a_long_title_is_cut_and_an_empty_one_refuses(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(
            Recipient::user(user),
            Linked {
                title: "é".repeat(250),
                url: "/x".into(),
                about: None,
            },
        )
        .await
        .unwrap();
    let title = app.notifications().stored(user).await[0].title.clone();
    assert_eq!(title.chars().count(), 200);
    assert!(title.ends_with("é…"), "{title}");

    let error = notify
        .send(
            Recipient::user(user),
            Linked {
                title: " ".into(),
                url: "/x".into(),
                about: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, NotifyError::InvalidMessage { .. }),
        "{error}"
    );
}

#[rwfw_macros::test(app = boot)]
async fn a_channel_the_app_did_not_register_refuses(app: TestApp) {
    let user = Uuid::new_v4();
    let notify = app.notifications().handle().clone();
    let error = notify
        .send(Recipient::user(user), Pushed)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "notification shop.pushed: the channel push is not registered \
         (RwfwApp::notification_channel)"
    );
    assert!(app.notifications().stored(user).await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn a_notification_that_is_off_does_nothing(app: TestApp) {
    let user = Uuid::new_v4();
    let notify = app.notifications().handle().clone();
    let sent = notify.send(Recipient::user(user), Switched).await.unwrap();
    assert!(sent.off);
    assert_eq!((sent.stored, sent.queued), (0, 0));
    assert!(app.notifications().stored(user).await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn a_value_over_8_kb_refuses(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let error = notify
        .send(
            Recipient::user(Uuid::new_v4()),
            Bulky {
                blob: "x".repeat(9000),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, NotifyError::TooLarge { .. }), "{error}");
}

#[rwfw_macros::test]
async fn a_refusal_of_the_queue_comes_before_any_row() {
    let app = boot_with(configured().config("jobs.max_args_bytes", 400)).await;
    let user = Uuid::new_v4();
    let notify = app.notifications().handle().clone();
    let tx = app.db().begin().await.unwrap();
    let error = notify
        .send_in(
            &tx,
            Recipient::user(user),
            Bulky {
                blob: "x".repeat(500),
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, NotifyError::Queue(QueueError::ArgsTooLarge { .. })),
        "{error}"
    );
    tx.execute_unprepared("SELECT 1").await.unwrap();
    tx.commit().await.unwrap();
    assert!(app.notifications().stored(user).await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn the_rows_take_the_tenant_of_the_scope(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(
            Recipient::user(user),
            rwfw_core::notifications::Notify::new(shipped("9")).scope(Scope::new().tenant("acme")),
        )
        .await
        .unwrap();
    assert_eq!(app.notifications().stored(user).await[0].tenant, "acme");

    let error = notify
        .send(
            Recipient::user(user),
            rwfw_core::notifications::Notify::new(shipped("10")).scope(Scope::unscoped("a report")),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, NotifyError::Queue(QueueError::Unscoped("a report"))),
        "{error}"
    );
}

// --- the opt-out --------------------------------------------------------------------------

#[rwfw_macros::test(app = boot)]
async fn a_channel_turned_off_is_left_out(app: TestApp) {
    let (ana, bia, caio) = (
        someone(&app).await,
        someone(&app).await,
        someone(&app).await,
    );
    prefer(&app, ana, "shop.order_shipped", "database", false).await;
    // `*` turns every mail off; the row of the name wins over it.
    prefer(&app, bia, "*", "mail", false).await;
    prefer(&app, caio, "*", "mail", false).await;
    prefer(&app, caio, "shop.order_shipped", "mail", true).await;
    // Another notification's row changes nothing.
    prefer(&app, caio, "shop.linked", "database", false).await;

    let notify = app.notifications().handle().clone();
    let sent = notify
        .send(
            [
                Recipient::user(ana),
                Recipient::user(bia),
                Recipient::user(caio),
            ],
            shipped("11"),
        )
        .await
        .unwrap();
    assert_eq!((sent.stored, sent.queued), (2, 2));
    let mut out: Vec<(Option<Uuid>, &str)> = sent
        .opted_out
        .iter()
        .map(|out| (out.recipient.user_id(), out.channel))
        .collect();
    out.sort();
    let mut expected = vec![(Some(ana), "database"), (Some(bia), "mail")];
    expected.sort();
    assert_eq!(out, expected);
    assert!(app.notifications().stored(ana).await.is_empty());
    assert_eq!(app.notifications().stored(bia).await.len(), 1);
    let jobs = jobs_named(&app, "notification:shop.order_shipped").await;
    let to: Vec<String> = jobs
        .iter()
        .map(|(_, args)| args["to"]["to"]["user"]["id"].as_str().unwrap().to_string())
        .collect();
    let mut expected = vec![ana.to_string(), caio.to_string()];
    expected.sort();
    let mut to = to;
    to.sort();
    assert_eq!(to, expected);
}

#[rwfw_macros::test(app = boot)]
async fn a_mandatory_notification_ignores_the_opt_out(app: TestApp) {
    let user = someone(&app).await;
    prefer(&app, user, "*", "database", false).await;
    prefer(&app, user, "billing.payment_failed", "mail", false).await;
    let notify = app.notifications().handle().clone();
    let sent = notify
        .send(Recipient::user(user), PaymentFailed { invoice: 3 })
        .await
        .unwrap();
    assert_eq!((sent.stored, sent.queued), (1, 1));
    let jobs = jobs_named(&app, "notification:billing.payment_failed").await;
    assert_eq!(jobs[0].0, "billing_alerts");
}

#[rwfw_macros::test(app = boot)]
async fn the_old_name_of_a_renamed_notification_counts(app: TestApp) {
    let (ana, bia) = (someone(&app).await, someone(&app).await);
    prefer(&app, ana, "shop.order_sent", "database", false).await;
    // The new name wins over the old.
    prefer(&app, bia, "shop.order_sent", "database", false).await;
    prefer(&app, bia, "shop.order_dispatched", "database", true).await;
    let notify = app.notifications().handle().clone();
    let sent = notify
        .send(
            [Recipient::user(ana), Recipient::user(bia)],
            OrderDispatched { order: 1 },
        )
        .await
        .unwrap();
    assert_eq!(sent.stored, 1);
    assert!(app.notifications().stored(ana).await.is_empty());
    assert_eq!(app.notifications().stored(bia).await.len(), 1);
}

// --- the notice ---------------------------------------------------------------------------

#[rwfw_macros::test(app = boot)]
async fn each_user_with_a_row_hears_once(app: TestApp) {
    let (ana, bia) = (someone(&app).await, someone(&app).await);
    let bus = app.bus().await;
    let notify = app.notifications().handle().clone();
    let tx = app.db().begin().await.unwrap();
    notify
        .send_in(
            &tx,
            [
                Recipient::user(ana),
                Recipient::user(bia),
                Recipient::email(address("guest@example.com")),
            ],
            shipped("12"),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let channel = format!("rwfw.notifications.{ana}");
    bus.wait_for(&channel).await;
    bus.wait_for(&format!("rwfw.notifications.{bia}")).await;
    bus.settle().await;
    let delivered = bus.delivered();
    let to_ana = delivered
        .iter()
        .filter(|message| message.channel() == channel)
        .count();
    assert_eq!(to_ana, 1);
    assert!(
        delivered
            .iter()
            .all(|message| !message.channel().contains("guest")),
        "{delivered:?}"
    );
}

// --- the job: the mail --------------------------------------------------------------------

#[rwfw_macros::test(app = boot)]
async fn the_mail_goes_through_the_mail_of_r22(app: TestApp) {
    let user = UserFactory::new().name("Ana").create(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::user(user.id), shipped("1042"))
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();

    let sent = app.mail().last_to(&user.email);
    assert_eq!(sent.mailable(), "rwfw.notification");
    assert_eq!(sent.subject(), "Order 1042 shipped");
    assert_eq!(sent.to()[0].name(), Some("Ana"));
    let text = sent.text();
    assert!(text.contains("Hello Ana,"), "{text}");
    assert!(text.contains("It arrives in 5 days."), "{text}");
    assert_eq!(
        sent.link_containing("/shop/orders/7").as_deref(),
        Some("https://shop.example.com/shop/orders/7")
    );
    let outcomes = app.notifications().outcomes();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].channel, "mail");
    let Outcome::Queued(id) = outcomes[0].outcome else {
        panic!("{outcomes:?}");
    };
    assert_eq!(id, sent.mail_id());
    // The ledger keeps the notification's name.
    assert_eq!(app.mail().ledger(id).await.mailable, "shop.order_shipped");
}

#[rwfw_macros::test(app = boot)]
async fn an_address_without_an_account_gets_the_mail(app: TestApp) {
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::email(address("guest@example.com")), shipped("1"))
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    let sent = app.mail().last_to("guest@example.com");
    assert!(sent.text().contains("Hello there,"), "{}", sent.text());
}

#[rwfw_macros::test(app = boot)]
async fn the_address_fixed_at_the_send_stays(app: TestApp) {
    let user = UserFactory::new().create(&app).await;
    let old = address(&user.email);
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::user(user.id).mail_to(old), shipped("2"))
        .await
        .unwrap();
    // The account's address changes before the worker runs.
    let (id, new) = (user.id, "taken@example.com");
    sql!("UPDATE auth_users SET email = {new} WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    app.mail().last_to(&user.email);
    assert!(app.mail().sent().iter().all(|mail| !mail.is_to(new)));
}

#[rwfw_macros::test(app = boot)]
async fn a_mail_turned_off_after_the_send_is_skipped(app: TestApp) {
    let user = UserFactory::new().create(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::user(user.id), shipped("3"))
        .await
        .unwrap();
    notify
        .send(Recipient::user(user.id), PaymentFailed { invoice: 3 })
        .await
        .unwrap();
    prefer(&app, user.id, "*", "mail", false).await;
    app.jobs().drain().await.assert_all_completed();
    app.notifications().assert_skipped::<OrderShipped>(
        Recipient::user(user.id),
        "mail",
        Skip::OptedOut,
    );
    // The mandatory one goes anyway.
    let sent = app.mail().sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject(), "Your payment failed");
}

#[rwfw_macros::test(app = boot)]
async fn a_user_that_is_gone_is_skipped(app: TestApp) {
    let gone = someone(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::user(gone), shipped("4"))
        .await
        .unwrap();
    // The account is deleted before the worker runs.
    sql!("DELETE FROM auth_users WHERE id = {gone}")
        .execute(app.db())
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    app.notifications()
        .assert_skipped::<OrderShipped>(Recipient::user(gone), "mail", Skip::NoUser);
    app.mail().assert_nothing_sent();
}

#[rwfw_macros::test]
async fn an_unconfirmed_address_is_skipped_when_confirmation_is_required() {
    let app = boot_with(configured().config("auth.email_confirmation", "required")).await;
    let pending = UserFactory::new().unverified().create(&app).await;
    let confirmed = UserFactory::new().create(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(
            [Recipient::user(pending.id), Recipient::user(confirmed.id)],
            shipped("5"),
        )
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    app.notifications().assert_skipped::<OrderShipped>(
        Recipient::user(pending.id),
        "mail",
        Skip::Unconfirmed,
    );
    app.mail().last_to(&confirmed.email);
    assert_eq!(app.mail().sent().len(), 1);
}

/// R40: the bell keeps it, and no mail goes to the account, but for an address fixed at the send.
#[rwfw_macros::test(app = boot)]
async fn a_blocked_account_gets_no_mail(app: TestApp) {
    let user = UserFactory::new().create(&app).await;
    let (id, now) = (user.id, Sql::now());
    sql!("UPDATE auth_users SET blocked_at = {now} WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    let notify = app.notifications().handle().clone();
    let to = Recipient::user(user.id);
    notify.send(to.clone(), shipped("5")).await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    app.notifications()
        .assert_skipped::<OrderShipped>(to.clone(), "mail", Skip::Blocked);
    app.mail().assert_nothing_sent();
    app.assert_database_count("rwfw_notifications", 1).await;

    let fixed = to.mail_to(address("old@example.com"));
    notify.send(fixed, shipped("6")).await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    app.mail().last_to("old@example.com");
}

#[rwfw_macros::test(app = boot)]
async fn should_send_has_the_last_word(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let to = Recipient::email(address("buyer@example.com"));
    notify
        .send(to.clone(), Cancellable { order: 7001 })
        .await
        .unwrap();
    notify
        .send(to.clone(), Cancellable { order: 7002 })
        .await
        .unwrap();
    CANCELLED.lock().unwrap().push(7001);
    app.jobs().drain().await.assert_all_completed();
    app.notifications()
        .assert_skipped::<Cancellable>(to, "mail", Skip::ShouldSend);
    let sent = app.mail().sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject(), "Order 7002");
}

#[rwfw_macros::test(app = boot)]
async fn a_button_outside_the_app_kills_the_job(app: TestApp) {
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::email(address("buyer@example.com")), BadAction)
        .await
        .unwrap();
    let ran = app.jobs().drain().await;
    assert_eq!(ran.dead(), 1);
    app.mail().assert_nothing_sent();
    let outcomes = app.notifications().outcomes();
    assert!(
        matches!(&outcomes[0].outcome, Outcome::Failed(error) if error.contains("invalid_url")),
        "{outcomes:?}"
    );
}

#[rwfw_macros::test(app = boot)]
async fn a_mailable_of_the_app_goes_to_the_recipient_alone(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let to = Recipient::email(address("buyer@example.com"));
    for how in ["own", "elsewhere", "loose"] {
        notify
            .send(
                to.clone(),
                Receipted {
                    number: how.into(),
                    how: how.into(),
                },
            )
            .await
            .unwrap();
    }
    let ran = app.jobs().drain().await;
    assert_eq!(ran.dead(), 2);
    let sent = app.mail().sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].mailable(), "shop.receipt");
    assert_eq!(sent[0].subject(), "Receipt own");
    assert!(sent[0].text().contains("Receipt own"));
    let failed: Vec<String> = app
        .notifications()
        .outcomes()
        .into_iter()
        .filter_map(|run| match run.outcome {
            Outcome::Failed(error) => Some(error),
            _ => None,
        })
        .collect();
    assert!(
        failed
            .iter()
            .any(|error| error.contains("recipient_mismatch")),
        "{failed:?}"
    );
    assert!(
        failed.iter().any(|error| error.contains("not_sensitive")),
        "{failed:?}"
    );
}

#[rwfw_macros::test(app = boot)]
async fn the_job_of_a_renamed_notification_runs_under_its_old_name(app: TestApp) {
    let notify = app.notifications().handle().clone();
    notify
        .send(
            Recipient::email(address("buyer@example.com")),
            OrderDispatched { order: 8 },
        )
        .await
        .unwrap();
    // A job enqueued by the binary before the rename.
    let (old, new) = (
        "notification:shop.order_sent",
        "notification:shop.order_dispatched",
    );
    sql!("UPDATE rwfw_jobs SET name = {old} WHERE name = {new}")
        .execute(app.db())
        .await
        .unwrap();
    let ran = app.jobs().drain().await;
    ran.assert_all_completed();
    assert!(ran.names().contains(&old), "{:?}", ran.names());
    assert_eq!(
        app.mail().last_to("buyer@example.com").subject(),
        "Order 8 dispatched"
    );
}

// --- the job: a channel of the app --------------------------------------------------------

#[rwfw_macros::test(app = boot)]
async fn a_channel_of_the_app_gets_its_message_with_the_transaction_closed(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(
            Recipient::user(user),
            Paged {
                text: "hello".into(),
            },
        )
        .await
        .unwrap();
    // On Postgres the pass runs the job in its transaction, as the worker does.
    app.jobs().drain().await.assert_all_completed();
    let got = paged("hello");
    assert_eq!(got.len(), 1);
    let (_, key, attempt, visible) = &got[0];
    assert_eq!(*attempt, 1);
    // What should_send wrote through the job's connection was committed before the send.
    assert!(visible);
    assert!(key.ends_with(&format!(":{user}:pager")), "{key}");
    assert_eq!(app.notifications().outcomes()[0].outcome, Outcome::Sent);
}

#[rwfw_macros::test(app = boot)]
async fn nothing_for_the_channel_skips(app: TestApp) {
    let to = Recipient::email(address("pager@example.com"));
    let notify = app.notifications().handle().clone();
    notify
        .send(
            to.clone(),
            Paged {
                text: "none".into(),
            },
        )
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    app.notifications()
        .assert_skipped::<Paged>(to, "pager", Skip::NoMessage);
}

#[rwfw_macros::test(app = boot)]
async fn the_idempotency_key_is_the_same_in_every_attempt(app: TestApp) {
    let to = Recipient::email(address("Pager@Example.com"));
    let notify = app.notifications().handle().clone();
    notify
        .send(
            to,
            Paged {
                text: "fail-once".into(),
            },
        )
        .await
        .unwrap();
    let ran = app.jobs().drain().await;
    assert_eq!(ran.retrying(), 1);
    app.travel(chrono::TimeDelta::hours(1));
    app.jobs().drain().await.assert_all_completed();
    let got = paged("fail-once");
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].1, got[1].1);
    assert_eq!((got[0].2, got[1].2), (1, 2));
    // An address is not in the key: its hash is.
    assert!(!got[0].1.contains("example.com"), "{}", got[0].1);
}

#[rwfw_macros::test(app = boot)]
async fn a_fatal_failure_does_not_retry(app: TestApp) {
    let notify = app.notifications().handle().clone();
    notify
        .send(
            Recipient::email(address("pager@example.com")),
            Paged {
                text: "refused".into(),
            },
        )
        .await
        .unwrap();
    let ran = app.jobs().drain().await;
    assert_eq!(ran.dead(), 1);
    assert_eq!(paged("refused").len(), 1);
}

#[rwfw_macros::test(app = boot)]
async fn a_channel_a_deploy_took_out_of_via_is_skipped(app: TestApp) {
    let to = Recipient::email(address("pager@example.com"));
    let text = "x-moved-elsewhere";
    let notify = app.notifications().handle().clone();
    notify
        .send(to.clone(), Paged { text: text.into() })
        .await
        .unwrap();
    UNPAGED.lock().unwrap().push(text.len() as i64);
    app.jobs().drain().await.assert_all_completed();
    app.notifications()
        .assert_skipped::<Paged>(to, "pager", Skip::ViaChanged);
    assert!(paged(text).is_empty());
}

// --- the preferences ----------------------------------------------------------------------

#[rwfw_macros::test(app = boot)]
async fn the_catalog_has_the_notifications_that_are_on(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let catalog = notify.catalog();
    let names: Vec<&str> = catalog.iter().map(|entry| entry.name).collect();
    assert!(!names.contains(&"shop.switched"), "{names:?}");
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
    let shipped = catalog
        .iter()
        .find(|entry| entry.name == "shop.order_shipped")
        .unwrap();
    assert_eq!(shipped.channels, ["database", "mail", "pager"]);
    assert!(!shipped.mandatory);
    let payment = catalog
        .iter()
        .find(|entry| entry.name == "billing.payment_failed")
        .unwrap();
    assert!(payment.mandatory);
}

#[rwfw_macros::test(app = boot)]
async fn set_preference_refuses_what_has_no_switch(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let user = Uuid::new_v4();
    let error = notify
        .set_preference(app.db(), user, "billing.payment_failed", "mail", false)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "notification billing.payment_failed is mandatory: it has no preference"
    );
    let error = notify
        .set_preference(app.db(), user, "shop.nothing", "mail", false)
        .await
        .unwrap_err();
    assert!(
        matches!(error, NotifyError::UnknownNotification(_)),
        "{error}"
    );
    let error = notify
        .set_preference(app.db(), user, "*", "sms", false)
        .await
        .unwrap_err();
    assert!(
        matches!(error, NotifyError::UnknownPreferenceChannel(_)),
        "{error}"
    );
    // `*` and an app's channel are switches.
    notify
        .set_preference(app.db(), user, "*", "pager", false)
        .await
        .unwrap();
}

#[rwfw_macros::test(app = boot)]
async fn the_preferences_say_where_each_switch_comes_from(app: TestApp) {
    let notify = app.notifications().handle().clone();
    let user = someone(&app).await;
    let db = app.db();
    notify
        .set_preference(db, user, "*", "mail", false)
        .await
        .unwrap();
    notify
        .set_preference(db, user, "shop.order_shipped", "mail", true)
        .await
        .unwrap();
    // A row of the old name counts for the new one.
    prefer(&app, user, "shop.order_sent", "database", false).await;
    let preferences = notify.preferences(db, user).await.unwrap();
    let find = |notification: &str, channel: &str| {
        preferences
            .iter()
            .find(|p| p.notification == notification && p.channel == channel)
            .unwrap_or_else(|| panic!("{notification} {channel}: {preferences:?}"))
            .clone()
    };
    let shipped_mail = find("shop.order_shipped", "mail");
    assert!(shipped_mail.enabled);
    assert_eq!(shipped_mail.origin, Origin::Name);
    let shipped_db = find("shop.order_shipped", "database");
    assert!(shipped_db.enabled);
    assert_eq!(shipped_db.origin, Origin::Default);
    let dispatched_mail = find("shop.order_dispatched", "mail");
    assert!(!dispatched_mail.enabled);
    assert_eq!(dispatched_mail.origin, Origin::All);
    let dispatched_db = find("shop.order_dispatched", "database");
    assert!(!dispatched_db.enabled);
    assert_eq!(dispatched_db.origin, Origin::Name);
    let payment = find("billing.payment_failed", "mail");
    assert!(payment.enabled && payment.locked);

    // The switch the API wrote is the one the send reads.
    notify
        .set_preference(db, user, "shop.order_shipped", "database", false)
        .await
        .unwrap();
    let sent = notify
        .send(Recipient::user(user), shipped("20"))
        .await
        .unwrap();
    assert_eq!((sent.stored, sent.queued), (0, 1));

    // Cleared, the switch goes back to `*` or the default.
    notify
        .clear_preference(db, user, "shop.order_shipped", "mail")
        .await
        .unwrap();
    let preferences = notify.preferences(db, user).await.unwrap();
    let mail = preferences
        .iter()
        .find(|p| p.notification == "shop.order_shipped" && p.channel == "mail")
        .unwrap();
    assert_eq!((mail.enabled, mail.origin), (false, Origin::All));
}

// --- the list and the marks ---------------------------------------------------------------

/// `count` rows for `user`, one second apart, the newest last.
/// A user of `auth_users`: a `Recipient::user` that is not one fails the test.
async fn someone(app: &TestApp) -> Uuid {
    UserFactory::new().create(app).await.id
}

async fn rows_for(app: &TestApp, user: Uuid, count: usize) {
    let notify = app.notifications().handle().clone();
    for n in 0..count {
        notify
            .send(Recipient::user(user), shipped(&format!("{n}")))
            .await
            .unwrap();
        app.travel(chrono::TimeDelta::seconds(1));
    }
}

#[rwfw_macros::test(app = boot)]
async fn the_list_pages_by_key(app: TestApp) {
    let user = someone(&app).await;
    rows_for(&app, user, 3).await;
    // Two more in the same instant: the id orders them.
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::user(user), shipped("3"))
        .await
        .unwrap();
    notify
        .send(Recipient::user(user), shipped("4"))
        .await
        .unwrap();
    let all = app.notifications().stored(user).await;
    assert_eq!(all.len(), 5);

    let db = app.db();
    let first = notify.list(db, user, Feed::first(2)).await.unwrap();
    let second = notify
        .list(db, user, Feed::first(2).after(first.next.unwrap()))
        .await
        .unwrap();
    let third = notify
        .list(db, user, Feed::first(2).after(second.next.unwrap()))
        .await
        .unwrap();
    assert_eq!(third.next, None);
    let titles = |page: &rwfw_core::notifications::FeedPage| {
        page.items
            .iter()
            .map(|n| n.title.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&first), ["Order 4 shipped", "Order 3 shipped"]);
    assert_eq!(titles(&second), ["Order 2 shipped", "Order 1 shipped"]);
    assert_eq!(titles(&third), ["Order 0 shipped"]);
    let paged: Vec<Uuid> = [first, second, third]
        .iter()
        .flat_map(|page| page.items.iter().map(|n| n.id))
        .collect();
    assert_eq!(paged, all.iter().map(|n| n.id).collect::<Vec<_>>());

    // Another user's rows are not in it.
    rows_for(&app, someone(&app).await, 1).await;
    let page = notify.list(db, user, Feed::first(100)).await.unwrap();
    assert_eq!(page.items.len(), 5);
}

#[rwfw_macros::test(app = boot)]
async fn the_list_filters_by_tenant(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    for tenant in ["acme", "globex", "acme"] {
        notify
            .send(
                Recipient::user(user),
                Notify::new(shipped(tenant)).scope(Scope::new().tenant(tenant)),
            )
            .await
            .unwrap();
    }
    notify
        .send(Recipient::user(user), shipped("none"))
        .await
        .unwrap();
    let db = app.db();
    let acme = notify
        .list(db, user, Feed::first(10).tenant("acme"))
        .await
        .unwrap();
    assert_eq!(acme.items.len(), 2);
    assert!(acme.items.iter().all(|n| n.tenant == "acme"));
    let none = notify
        .list(db, user, Feed::first(10).tenant(""))
        .await
        .unwrap();
    assert_eq!(none.items.len(), 1);
    assert_eq!(
        notify
            .list(db, user, Feed::first(10))
            .await
            .unwrap()
            .items
            .len(),
        4
    );
}

#[rwfw_macros::test]
async fn a_mark_is_text_and_back() {
    let mark: Mark = "2026-12-22T10:00:00.123456789Z_0193f1a2-0000-7000-8000-000000000001"
        .parse()
        .unwrap();
    assert_eq!(
        mark.to_string(),
        "2026-12-22T10:00:00.123456789Z_0193f1a2-0000-7000-8000-000000000001"
    );
    assert_eq!(
        serde_json::to_value(mark).unwrap(),
        serde_json::json!(mark.to_string())
    );
    for bad in [
        "",
        "x",
        "2026-12-22T10:00:00Z",
        "2026-12-22T10:00:00Z_nope",
        "_0193f1a2",
    ] {
        assert!(bad.parse::<Mark>().is_err(), "{bad}");
    }
}

#[rwfw_macros::test(app = boot)]
async fn seen_goes_up_to_what_the_bell_showed(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    let db = app.db();
    rows_for(&app, user, 3).await;
    assert_eq!(notify.unseen(db, user).await.unwrap(), 3);
    let shown = notify.list(db, user, Feed::first(10)).await.unwrap();
    assert!(shown.items.iter().all(|n| !n.seen && !n.read));
    // One arrives after the bell was rendered.
    rows_for(&app, user, 1).await;
    notify
        .mark_seen(db, user, Some(shown.items[0].mark()))
        .await
        .unwrap();
    assert_eq!(notify.unseen(db, user).await.unwrap(), 1);
    let page = notify.list(db, user, Feed::first(10)).await.unwrap();
    let seen: Vec<bool> = page.items.iter().map(|n| n.seen).collect();
    assert_eq!(seen, [false, true, true, true]);
    assert!(page.items.iter().all(|n| !n.read));

    // A mark never moves back.
    notify
        .mark_seen(db, user, Some(shown.items[2].mark()))
        .await
        .unwrap();
    assert_eq!(notify.unseen(db, user).await.unwrap(), 1);
    // A mark from the future goes only up to the newest row.
    let future: Mark = format!("2030-01-01T00:00:00Z_{}", Uuid::max())
        .parse()
        .unwrap();
    notify.mark_seen(db, user, Some(future)).await.unwrap();
    assert_eq!(notify.unseen(db, user).await.unwrap(), 0);
    rows_for(&app, user, 1).await;
    assert_eq!(notify.unseen(db, user).await.unwrap(), 1);
    // Without rows, nothing to mark.
    notify.mark_seen(db, Uuid::new_v4(), None).await.unwrap();
}

#[rwfw_macros::test(app = boot)]
async fn the_badge_counts_up_to_100(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    for n in 0..102 {
        notify
            .send(Recipient::user(user), shipped(&format!("{n}")))
            .await
            .unwrap();
    }
    assert_eq!(notify.unseen(app.db(), user).await.unwrap(), 100);
}

#[rwfw_macros::test(app = boot)]
async fn reading_one_row(app: TestApp) {
    let (ana, bia) = (someone(&app).await, someone(&app).await);
    let notify = app.notifications().handle().clone();
    let db = app.db();
    rows_for(&app, ana, 2).await;
    let rows = app.notifications().stored(ana).await;
    let (newest, older) = (rows[0].id, rows[1].id);

    assert_eq!(notify.mark_read(db, bia, newest).await.unwrap(), None);
    assert_eq!(
        notify.mark_read(db, ana, Uuid::new_v4()).await.unwrap(),
        None
    );
    let read = notify.mark_read(db, ana, newest).await.unwrap().unwrap();
    assert_eq!(read.url.as_deref(), Some("/shop/orders/7"));
    // Read already: the url again.
    let again = notify.mark_read(db, ana, newest).await.unwrap().unwrap();
    assert_eq!(again.url.as_deref(), Some("/shop/orders/7"));
    let rows = app.notifications().stored(ana).await;
    assert!(rows[0].read && rows[0].seen && rows[0].read_at.is_some());
    assert!(!rows[1].read);
    assert_eq!(notify.unseen(db, ana).await.unwrap(), 1);

    // A url changed by hand goes back where the click came from.
    let (id, bad) = (older.to_string(), "//evil.example.com/x");
    let cast = match db.get_database_backend() {
        DatabaseBackend::Sqlite => sql!("{id}"),
        _ => sql!("{id}::uuid"),
    };
    sql!("UPDATE rwfw_notifications SET url = {bad} WHERE id = {cast}")
        .execute(db)
        .await
        .unwrap();
    let read = notify.mark_read(db, ana, older).await.unwrap().unwrap();
    assert_eq!(read.url, None);
}

#[rwfw_macros::test(app = boot)]
async fn mark_all_read_moves_a_mark_and_no_row(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    let db = app.db();
    rows_for(&app, user, 3).await;
    let bus = app.bus().await;
    notify.mark_all_read(db, user, None).await.unwrap();
    let channel = format!("rwfw.notifications.{user}");
    bus.wait_for(&channel).await;

    let rows = app.notifications().stored(user).await;
    assert!(rows.iter().all(|n| n.read && n.seen && n.read_at.is_none()));
    assert_eq!(notify.unseen(db, user).await.unwrap(), 0);
    let marks = sql!("SELECT COUNT(*) AS n FROM rwfw_notification_marks")
        .one(db)
        .await
        .unwrap();
    assert_eq!(marks.try_get::<i64>("", "n").unwrap(), 1);

    // One that comes after is neither read nor seen.
    rows_for(&app, user, 1).await;
    let rows = app.notifications().stored(user).await;
    assert!(!rows[0].read && !rows[0].seen);
    assert_eq!(notify.unseen(db, user).await.unwrap(), 1);
    // An older mark does not move it back.
    notify
        .mark_all_read(db, user, Some(rows[3].mark()))
        .await
        .unwrap();
    let again = app.notifications().stored(user).await;
    assert!(again[1..].iter().all(|n| n.read));
    assert!(!again[0].read);
}

// --- forgetting ---------------------------------------------------------------------------

/// The rows of a table for `user`.
async fn count(app: &TestApp, table: &'static str, user: Uuid) -> i64 {
    let db = app.db();
    let user = user.to_string();
    let user = match db.get_database_backend() {
        DatabaseBackend::Sqlite => sql!("{user}"),
        _ => sql!("{user}::uuid"),
    };
    sql!("SELECT COUNT(*) AS n FROM {table:raw} WHERE user_id = {user}")
        .one(db)
        .await
        .unwrap()
        .try_get("", "n")
        .unwrap()
}

#[rwfw_macros::test(app = boot)]
async fn forget_user_takes_rows_marks_and_preferences(app: TestApp) {
    let (ana, bia) = (someone(&app).await, someone(&app).await);
    let notify = app.notifications().handle().clone();
    let db = app.db();
    rows_for(&app, ana, 2).await;
    rows_for(&app, bia, 1).await;
    notify.mark_all_read(db, ana, None).await.unwrap();
    notify
        .set_preference(db, ana, "*", "mail", false)
        .await
        .unwrap();
    assert_eq!(notify.forget_user(db, ana).await.unwrap(), 2);
    for table in [
        "rwfw_notifications",
        "rwfw_notification_marks",
        "rwfw_notification_prefs",
    ] {
        assert_eq!(count(&app, table, ana).await, 0, "{table}");
    }
    assert_eq!(count(&app, "rwfw_notifications", bia).await, 1);
}

#[rwfw_macros::test(app = boot)]
async fn forget_member_takes_the_rows_of_one_tenant(app: TestApp) {
    let (ana, bia) = (someone(&app).await, someone(&app).await);
    let notify = app.notifications().handle().clone();
    for tenant in ["acme", "globex"] {
        notify
            .send(
                [Recipient::user(ana), Recipient::user(bia)],
                Notify::new(shipped(tenant)).scope(Scope::new().tenant(tenant)),
            )
            .await
            .unwrap();
    }
    assert_eq!(
        notify.forget_member(app.db(), ana, "acme").await.unwrap(),
        1
    );
    let left = app.notifications().stored(ana).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].tenant, "globex");
    assert_eq!(app.notifications().stored(bia).await.len(), 2);
}

#[rwfw_macros::test(app = boot)]
async fn forget_about_takes_the_rows_that_speak_of_someone(app: TestApp) {
    let (ana, bia, caio) = (
        someone(&app).await,
        someone(&app).await,
        someone(&app).await,
    );
    let notify = app.notifications().handle().clone();
    let about = format!("auth.user:{caio}");
    notify
        .send(
            [Recipient::user(ana), Recipient::user(bia)],
            Linked {
                title: "Caio commented".into(),
                url: "/x".into(),
                about: Some(about.clone()),
            },
        )
        .await
        .unwrap();
    rows_for(&app, ana, 1).await;
    assert_eq!(notify.forget_about(app.db(), &about).await.unwrap(), 2);
    assert_eq!(app.notifications().stored(ana).await.len(), 1);
    assert!(app.notifications().stored(bia).await.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn the_rows_past_keep_days_go_and_the_marks_and_preferences_stay(app: TestApp) {
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    rows_for(&app, user, 2).await;
    notify.mark_seen(app.db(), user, None).await.unwrap();
    notify
        .set_preference(app.db(), user, "shop.order_shipped", "mail", false)
        .await
        .unwrap();
    app.travel(chrono::TimeDelta::days(90));
    notify
        .send(Recipient::user(user), shipped("new"))
        .await
        .unwrap();
    app.jobs().maintain().await;
    let left = app.notifications().stored(user).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].title, "Order new shipped");
    assert_eq!(count(&app, "rwfw_notification_marks", user).await, 1);
    assert_eq!(count(&app, "rwfw_notification_prefs", user).await, 1);
}

#[rwfw_macros::test(app = boot)]
async fn health_counts_the_jobs_of_the_notifications_that_wait(app: TestApp) {
    let health = app.get("/health").send().await.assert_ok().json_value();
    assert_eq!(
        health["notifications"],
        serde_json::json!({ "table": true, "waiting": 0, "oldest_secs": 0 })
    );
    let user = someone(&app).await;
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::user(user), shipped("1"))
        .await
        .unwrap();
    app.travel(chrono::TimeDelta::seconds(120));
    let health = app.get("/health").send().await.json_value();
    assert_eq!(health["notifications"]["waiting"], 1);
    let oldest = health["notifications"]["oldest_secs"].as_i64().unwrap();
    assert!((120..130).contains(&oldest), "{oldest}");

    app.jobs().drain().await.assert_all_completed();
    let health = app.get("/health").send().await.json_value();
    assert_eq!(health["notifications"]["waiting"], 0);
    assert_eq!(health["notifications"]["oldest_secs"], 0);
}

#[rwfw_macros::test(app = boot)]
async fn render_goes_through_every_path_of_a_notification(app: TestApp) {
    let ana = UserFactory::new().name("Ana").create(&app).await;
    let rendered = app
        .notifications()
        .render(shipped("1042"), Recipient::user(ana.id))
        .await;
    let row = rendered.database.unwrap();
    assert_eq!(row.title, "Order 1042 shipped");
    assert_eq!(row.url.as_deref(), Some("/shop/orders/7"));
    let mail = rendered.mail.unwrap();
    assert_eq!(mail.subject(), "Order 1042 shipped");
    assert!(mail.text().contains("Hello Ana,"), "{}", mail.text());
    assert!(mail.text().contains("/shop/orders/7"), "{}", mail.text());
    // Nothing was sent.
    app.notifications().assert_nothing_notified().await;

    // The app's own Mailable.
    let rendered = app
        .notifications()
        .render(
            Receipted {
                number: "9".into(),
                how: "own".into(),
            },
            Recipient::user(ana.id),
        )
        .await;
    assert!(rendered.database.is_none());
    let mail = rendered.mail.unwrap();
    assert!(mail.text().contains("Receipt 9"), "{}", mail.text());
}

#[rwfw_macros::test(app = boot)]
#[should_panic(expected = "invalid_url")]
async fn render_fails_on_a_mail_that_would_break(app: TestApp) {
    let user = someone(&app).await;
    app.notifications()
        .render(BadAction, Recipient::user(user))
        .await;
}

#[rwfw_macros::test(app = boot)]
#[should_panic(expected = "has no row in auth_users")]
async fn a_recipient_that_is_not_a_user_fails_the_test(app: TestApp) {
    let notify = app.notifications().handle().clone();
    notify
        .send(Recipient::user(Uuid::new_v4()), shipped("1"))
        .await
        .unwrap();
}
