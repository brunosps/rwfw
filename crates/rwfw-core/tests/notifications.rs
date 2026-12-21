//! R26: notifications on the test's database. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`. The app's clock is frozen at 2026-12-22T10:00:00Z.

use axum::Router;
use chrono::{DateTime, Utc};
use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::jobs::QueueError;
use rwfw_core::mail::Address;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::notifications::{
    Channel, DatabaseMessage, MailMessage, MailOut, MailTo, Notification, NotifyContext,
    NotifyError, NotifyFailure, Recipient, To, Via, notification,
};
use rwfw_core::scope::Scope;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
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

    fn to_mail(&self, _to: &MailTo) -> MailOut {
        MailOut::message(MailMessage::new(format!("Order {} shipped", self.number)))
    }
}

/// The bell alone, with the title and the url given.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Linked {
    title: String,
    url: String,
}

#[notification(name = "shop.linked")]
impl Notification for Linked {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(self.title.clone()).url(self.url.clone())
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
        Via::new().database()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(format!("Order {} dispatched", self.order))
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

// --- the app ------------------------------------------------------------------------------

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = Vec::new();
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
    let user = Uuid::new_v4();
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
    let user = Uuid::new_v4();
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
    let (ana, bia) = (Uuid::new_v4(), Uuid::new_v4());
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
    let user = Uuid::new_v4();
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

#[rwfw_macros::test(app = boot)]
async fn an_empty_via_writes_nothing(app: TestApp) {
    let (ana, bia) = (Uuid::new_v4(), Uuid::new_v4());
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
    let users: Vec<Uuid> = (0..601).map(|_| Uuid::new_v4()).collect();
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
    let user = Uuid::new_v4();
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
    let user = Uuid::new_v4();
    let notify = app.notifications().handle().clone();
    notify
        .send(
            Recipient::user(user),
            Linked {
                title: "é".repeat(250),
                url: "/x".into(),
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
    let user = Uuid::new_v4();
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
    let (ana, bia, caio) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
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
    let user = Uuid::new_v4();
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
    let (ana, bia) = (Uuid::new_v4(), Uuid::new_v4());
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
    let (ana, bia) = (Uuid::new_v4(), Uuid::new_v4());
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
