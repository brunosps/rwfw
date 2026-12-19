//! R22a: `#[mailable(when = ..)]` and `#[job(when = ..)]`, a type the app's config turns on or
//! off. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use std::time::Duration;

use axum::Router;
use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::jobs::{Job, JobContext, JobError, QueueError, job};
use rwfw_core::mail::{
    Address, Envelope, MailContext, MailError, MailSendError, MailState, Mailable, Value, context,
    mailable,
};
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};

/// `gate.on` in the app's config: the switch of the gated types.
fn gate_on(config: &AppConfig) -> bool {
    config.module_config::<bool>("gate.on").unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Gated {
    to: Address,
}

#[mailable(name = "gate.notice", unscoped = "a test mail", when = gate_on)]
impl Mailable for Gated {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Gated")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! {})
    }

    fn preview() -> Self {
        Gated {
            to: Address::parse("ana@example.com").unwrap(),
        }
    }
}

/// Always on: a mail whose job the tests rename to the gated one.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Open {
    to: Address,
}

#[mailable(name = "gate.open", unscoped = "a test mail")]
impl Mailable for Open {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Open")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! {})
    }

    fn preview() -> Self {
        Open {
            to: Address::parse("ana@example.com").unwrap(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Sweep {
    secret: String,
}

#[job(name = "gate.sweep", sensitive, unscoped = "a test job", when = gate_on)]
impl Job for Sweep {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

/// Always on, and sensitive: the tests rename its rows to `gate.sweep`.
#[derive(Debug, Serialize, Deserialize)]
struct Plain {
    secret: String,
}

#[job(name = "gate.plain", sensitive, unscoped = "a test job")]
impl Job for Plain {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

struct Gate;

#[async_trait::async_trait]
impl Module for Gate {
    fn name(&self) -> &str {
        "gate"
    }

    fn routes(&self) -> Router<rwfw_core::app::AppState> {
        Router::new()
    }

    fn web_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/when"))
    }

    fn schedule(&self, schedule: &mut rwfw_core::schedule::Schedule) {
        schedule
            .job(Sweep { secret: "s".into() })
            .every(Duration::from_secs(600));
    }
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Gate)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Gate)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn configured(on: bool) -> TestAppBuilder {
    TestApp::builder()
        .config("app.url", "https://gate.example.com/")
        .config("mail.from", "Gate <noreply@gate.example.com>")
        .config("gate.on", on)
}

async fn boot_off() -> TestApp {
    configured(false).boot(build, run_migrations).await
}

async fn boot_on() -> TestApp {
    configured(true).boot(build, run_migrations).await
}

fn ana() -> Address {
    Address::parse("ana@example.com").unwrap()
}

#[rwfw_macros::test(app = boot_off)]
async fn an_off_type_is_refused_and_left_out(app: TestApp) {
    let refused = app
        .mail()
        .handle()
        .send(Gated { to: ana() })
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            MailSendError::Off {
                name: "gate.notice"
            }
        ),
        "{refused:?}"
    );
    let refused = app
        .jobs()
        .handle()
        .enqueue(Sweep { secret: "s".into() })
        .await
        .unwrap_err();
    assert!(
        matches!(refused, QueueError::Off { name: "gate.sweep" }),
        "{refused:?}"
    );
    // What the desktop's attach and attach_app look at.
    let config = app.config();
    assert!(!rwfw_core::mail::__registered_mailables(config).contains(&"gate.notice"));
    assert!(rwfw_core::mail::__registered_mailables(config).contains(&"gate.open"));
    assert!(!rwfw_core::jobs::__registered_jobs(config).contains(&"gate.sweep"));
    assert!(!rwfw_core::jobs::__registered_jobs(config).contains(&"mail:gate.notice"));
    // The other mails still go.
    app.mail().handle().send(Open { to: ana() }).await.unwrap();
}

#[rwfw_macros::test(app = boot_on)]
async fn an_on_type_runs(app: TestApp) {
    let mail = app.mail();
    let id = mail.handle().send(Gated { to: ana() }).await.unwrap();
    app.jobs().drain().await;
    assert_eq!(mail.ledger(id).await.state, MailState::Sent);
    app.jobs()
        .handle()
        .enqueue(Sweep { secret: "s".into() })
        .await
        .unwrap();
    app.jobs().drain().await;
    let config = app.config();
    assert!(rwfw_core::mail::__registered_mailables(config).contains(&"gate.notice"));
    assert!(rwfw_core::jobs::__registered_jobs(config).contains(&"gate.sweep"));
}

#[rwfw_macros::test]
async fn two_apps_in_one_process_see_their_own_config() {
    let off = boot_off().await;
    let on = boot_on().await;
    assert!(on.mail().handle().send(Gated { to: ana() }).await.is_ok());
    assert!(matches!(
        off.mail().handle().send(Gated { to: ana() }).await,
        Err(MailSendError::Off { .. })
    ));
}

#[rwfw_macros::test(app = boot_off)]
async fn the_schedule_of_an_off_job_does_not_fire(app: TestApp) {
    let schedule = app.schedule();
    schedule.run_due().await;
    app.travel(chrono::Duration::hours(2));
    schedule.run_due().await.assert_nothing_fired();
}

#[rwfw_macros::test(app = boot_on)]
async fn the_schedule_of_an_on_job_fires(app: TestApp) {
    let schedule = app.schedule();
    schedule.run_due().await;
    app.travel(chrono::Duration::hours(2));
    schedule.run_due().await.assert_fired("gate.sweep");
}

async fn rename(app: &TestApp, from: &str, to: &str) {
    sql!("UPDATE rwfw_jobs SET name = {to} WHERE name = {from}")
        .execute(app.db())
        .await
        .unwrap();
}

#[rwfw_macros::test(app = boot_off)]
async fn a_waiting_job_of_an_off_type_dies_at_the_maintenance(app: TestApp) {
    // A row of the type from before the config turned it off.
    app.jobs()
        .handle()
        .enqueue(Plain {
            secret: "kept out".into(),
        })
        .await
        .unwrap();
    rename(&app, "gate.plain", "gate.sweep").await;
    // A mail of a type now off, with its ledger row.
    let mail = app.mail();
    let id = mail.handle().send(Open { to: ana() }).await.unwrap();
    rename(&app, "mail:gate.open", "mail:gate.notice").await;
    app.jobs().maintain().await;
    app.jobs().maintain().await;
    let row = sql!("SELECT state, dead_reason, args FROM rwfw_jobs WHERE name = 'gate.sweep'")
        .one(app.db())
        .await
        .unwrap();
    assert_eq!(row.try_get::<String>("", "state").unwrap(), "dead");
    assert_eq!(row.try_get::<String>("", "dead_reason").unwrap(), "off");
    let args: Option<String> = match app.db().get_database_backend() {
        sea_orm::DatabaseBackend::Postgres => {
            sql!("SELECT args::text AS args FROM rwfw_jobs WHERE name = 'gate.sweep'")
                .one(app.db())
                .await
                .unwrap()
                .try_get("", "args")
                .unwrap()
        }
        _ => row.try_get("", "args").unwrap(),
    };
    assert_eq!(args, None, "the sensitive args went with the job");
    let hooks = sql!("SELECT COUNT(*) AS n FROM rwfw_jobs WHERE name = 'rwfw.dead_hook'")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(hooks, 0);
    assert_eq!(mail.ledger(id).await.state, MailState::Failed);
}
