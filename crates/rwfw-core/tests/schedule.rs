//! R20: the scheduler on the test's database. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`. The real rows and rounds, on the app's clock, through
//! `app.schedule()`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Router;
use chrono::{DateTime, Utc};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::clock::Clock;
use rwfw_core::config::AppConfig;
use rwfw_core::jobs::{Job, JobContext, JobError, JobState, job};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::schedule::{Missed, Overlap, Schedule, Units};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use sea_orm::{ConnectionTrait, QueryResult};
use serde::{Deserialize, Serialize};

// --- the app ----------------------------------------------------------------------------------

/// What an instance of the test app declares.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kit {
    /// `test.hourly` (from the module), `test.skip` (from `RwfwApp::schedule`), `test.all`,
    /// `test.allow` and `test.daily`.
    Base,
    /// `test.hourly` every 30 minutes: another binary's definition.
    HalfHour,
    /// `test.broken`, which always fails, every 10 minutes.
    Retry,
    /// `test.sleepy`, which always snoozes, every 10 minutes.
    Snooze,
    /// `test.halfway`, which records a step and then always fails, every 10 minutes.
    Steps,
    /// `test.keyed`, unique by its key, every hour.
    Keyed,
    /// `test.debounced`, debounced by its key, every 10 minutes.
    Debounced,
    /// `test.monthly` at 03:00 on the 1st, UTC.
    Monthly,
    /// `test.monthly` at 04:00 on the 1st, UTC.
    MonthlyChanged,
    /// `test.extra`, which no other kit declares.
    Extra,
    /// `test.many`, every hour with `Overlap::Allow`.
    Many,
    /// `test.stall`, whose key moves the clock in the middle of the round.
    Stall,
    /// `test.fast`, every second with `Overlap::Allow`.
    Fast,
    /// `test.scoped`, a job that is not `unscoped`.
    Scoped,
}

struct Ops {
    kit: Kit,
}

#[async_trait::async_trait]
impl Module for Ops {
    fn name(&self) -> &str {
        "ops"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612120201",
            "create_tick_log",
            "CREATE TABLE tick_log (id BIGSERIAL PRIMARY KEY, label TEXT NOT NULL, \
             schedule TEXT, scheduled_for TEXT)",
            "CREATE TABLE tick_log (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL, \
             schedule TEXT, scheduled_for TEXT)",
        )]
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn schedule(&self, s: &mut Schedule) {
        match self.kit {
            Kit::Base => {
                s.job(Tick::new("hourly"))
                    .name("test.hourly")
                    .every(1.hours());
                s.job(Tick::new("all"))
                    .name("test.all")
                    .every(1.hours())
                    .missed(Missed::All { max: 3 })
                    .overlap(Overlap::Allow);
                s.job(Tick::new("allow"))
                    .name("test.allow")
                    .every(1.hours())
                    .overlap(Overlap::Allow);
                s.job(Tick::new("daily"))
                    .name("test.daily")
                    .cron("0 3 * * *")
                    .tz("America/Sao_Paulo");
            }
            Kit::HalfHour => {
                s.job(Tick::new("hourly"))
                    .name("test.hourly")
                    .every(30.minutes());
            }
            Kit::Retry => {
                s.job(Broken).every(10.minutes());
            }
            Kit::Snooze => {
                s.job(Sleepy).every(10.minutes());
            }
            Kit::Steps => {
                s.job(Halfway).every(10.minutes());
            }
            Kit::Keyed => {
                s.job(Keyed { key: "k".into() }).every(1.hours());
            }
            Kit::Debounced => {
                s.job(Debounced { key: "d".into() }).every(10.minutes());
            }
            Kit::Monthly => {
                s.job(Tick::new("monthly"))
                    .name("test.monthly")
                    .cron("0 3 1 * *")
                    .tz("UTC");
            }
            Kit::MonthlyChanged => {
                s.job(Tick::new("monthly"))
                    .name("test.monthly")
                    .cron("0 4 1 * *")
                    .tz("UTC");
            }
            Kit::Extra => {
                s.job(Tick::new("extra"))
                    .name("test.extra")
                    .every(1.hours());
            }
            Kit::Many => {
                s.job(Tick::new("many"))
                    .name("test.many")
                    .every(1.hours())
                    .overlap(Overlap::Allow);
            }
            Kit::Stall => {
                s.job(Stall).every(1.hours());
            }
            Kit::Scoped => {
                s.job(Scoped).every(1.hours());
            }
            Kit::Fast => {
                s.job(Tick::new("fast"))
                    .name("test.fast")
                    .every(1.seconds())
                    .overlap(Overlap::Allow);
            }
        }
    }
}

async fn build(config: AppConfig, kit: Kit) -> anyhow::Result<Router> {
    let app = RwfwApp::new(config).module(Box::new(Ops { kit }));
    let app = if kit == Kit::Base {
        app.schedule(|s| {
            s.job(Tick::new("skip"))
                .name("test.skip")
                .every(1.hours())
                .missed(Missed::Skip);
        })
    } else {
        app
    };
    app.build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Ops { kit: Kit::Base })];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

/// The start of every test: Monday 14/12/2026, 10:00 UTC, frozen.
fn start() -> DateTime<Utc> {
    utc("2026-12-14T10:00:00Z")
}

fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

async fn boot(kit: Kit) -> TestApp {
    boot_with(TestApp::builder(), kit).await
}

async fn boot_with(builder: TestAppBuilder, kit: Kit) -> TestApp {
    let app = builder
        .boot(async move |config| build(config, kit).await, run_migrations)
        .await;
    app.freeze();
    app.travel_to(start());
    app
}

async fn instance(app: &TestApp, kit: Kit) -> TestApp {
    app.another_instance(async move |config| build(config, kit).await)
        .await
}

fn hours(n: i64) -> chrono::Duration {
    chrono::Duration::hours(n)
}

fn minutes(n: i64) -> chrono::Duration {
    chrono::Duration::minutes(n)
}

fn on_postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres
}

// --- the jobs ---------------------------------------------------------------------------------

/// Writes its label with its schedule and time.
#[derive(Debug, Serialize, Deserialize)]
struct Tick {
    label: String,
}

impl Tick {
    fn new(label: &str) -> Self {
        Self {
            label: label.to_string(),
        }
    }
}

#[job(name = "test.tick", unscoped = "a test table without tenants")]
impl Job for Tick {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let label = self.label;
        let schedule = ctx.schedule().map(str::to_string);
        let at = ctx.scheduled_for().map(|at| at.to_rfc3339());
        sql!(
            "INSERT INTO tick_log (label, schedule, scheduled_for) VALUES ({label}, {schedule}, {at})"
        )
        .execute(ctx.db())
        .await?;
        Ok(())
    }
}

/// Always fails; its backoff is longer than its schedule's period.
#[derive(Debug, Serialize, Deserialize)]
struct Broken;

#[job(
    name = "test.broken",
    attempts = 3,
    backoff = "1h",
    backoff_max = "1h",
    unscoped = "no tenant data"
)]
impl Job for Broken {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::msg("the provider is down"))
    }
}

/// Always snoozes for an hour.
#[derive(Debug, Serialize, Deserialize)]
struct Sleepy;

#[job(name = "test.sleepy", unscoped = "no tenant data")]
impl Job for Sleepy {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Err(JobError::snooze(Duration::from_secs(3600)))
    }
}

/// Records a step, then always fails.
#[derive(Debug, Serialize, Deserialize)]
struct Halfway;

#[job(
    name = "test.halfway",
    attempts = 3,
    backoff = "1h",
    backoff_max = "1h",
    unscoped = "no tenant data"
)]
impl Job for Halfway {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        ctx.step("sum", async { Ok(41) }).await?;
        Err(JobError::msg("the provider is down"))
    }
}

/// One waiting job per key.
#[derive(Debug, Serialize, Deserialize)]
struct Keyed {
    key: String,
}

#[job(
    name = "test.keyed",
    unique = "pending",
    key = "{key}",
    unscoped = "no tenant data"
)]
impl Job for Keyed {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

/// The last args win, after a quiet hour.
#[derive(Debug, Serialize, Deserialize)]
struct Debounced {
    key: String,
}

#[job(
    name = "test.debounced",
    debounce = "1h",
    key = "{key}",
    unscoped = "no tenant data"
)]
impl Job for Debounced {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

/// The clock its key moves an hour on, once, in the middle of a round.
static STALL: Mutex<Option<Clock>> = Mutex::new(None);

#[derive(Debug, Serialize, Deserialize)]
struct Stall;

#[job(name = "test.stall", unique = "pending", unscoped = "no tenant data")]
impl Job for Stall {
    fn key(&self) -> Option<String> {
        if let Some(clock) = STALL.lock().unwrap().take() {
            clock.travel(hours(1));
        }
        Some("stall".into())
    }

    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

/// Runs in the tenant of whoever enqueued it.
#[derive(Debug, Serialize, Deserialize)]
struct Scoped;

#[job(name = "test.scoped")]
impl Job for Scoped {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

// --- helpers ----------------------------------------------------------------------------------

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

fn time_of(row: &QueryResult, column: &str) -> Option<DateTime<Utc>> {
    if let Ok(value) = row.try_get::<Option<DateTime<Utc>>>("", column) {
        return value;
    }
    let text: Option<String> = row.try_get("", column).unwrap();
    text.map(|text| {
        DateTime::parse_from_rfc3339(&text)
            .unwrap()
            .with_timezone(&Utc)
    })
}

/// A column of a schedule's row, as text, or its time.
struct ScheduleRow(QueryResult);

impl ScheduleRow {
    fn time(&self, column: &str) -> Option<DateTime<Utc>> {
        time_of(&self.0, column)
    }

    fn text(&self, column: &str) -> Option<String> {
        self.0.try_get("", column).unwrap()
    }

    fn int(&self, column: &str) -> Option<i64> {
        if let Ok(value) = self.0.try_get::<Option<i64>>("", column) {
            return value;
        }
        self.0
            .try_get::<Option<i32>>("", column)
            .unwrap()
            .map(i64::from)
    }
}

async fn row(app: &TestApp, name: &str) -> Option<ScheduleRow> {
    sql!("SELECT * FROM rwfw_schedules WHERE name = {name}")
        .optional(app.db())
        .await
        .unwrap()
        .map(ScheduleRow)
}

/// The times of the jobs of `schedule`, oldest first.
async fn job_times(app: &TestApp, schedule: &str) -> Vec<DateTime<Utc>> {
    sql!("SELECT scheduled_for FROM rwfw_jobs WHERE schedule = {schedule} ORDER BY id")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| time_of(row, "scheduled_for").unwrap())
        .collect()
}

async fn set_state(app: &TestApp, id: i64, state: &str) {
    let at = rwfw_core::sql::Sql::time(app.now());
    sql!("UPDATE rwfw_jobs SET state = {state}, finished_at = {at} WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
}

/// The logs of this test's thread, while the guard lives.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Logs {
    fn capture() -> (Logs, tracing::subscriber::DefaultGuard) {
        // `tracing` keeps for each log line of the code whether someone listens. With a single
        // subscriber alive it asks only the thread that gets to the line first, and a test
        // without one answers no for all. A second one that never goes away makes it ask every
        // subscriber.
        static SECOND: OnceLock<tracing::Dispatch> = OnceLock::new();
        SECOND.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new()));
        let logs = Logs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        (logs, guard)
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    /// The line that has `needle`, or a panic with every line.
    #[track_caller]
    fn line(&self, needle: &str) -> String {
        let text = self.text();
        match text.lines().find(|line| line.contains(needle)) {
            Some(line) => line.to_string(),
            None => panic!("no log line has `{needle}`:\n{text}"),
        }
    }

    fn has(&self, needle: &str) -> bool {
        self.text().contains(needle)
    }

    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

// --- registration and rounds ------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_new_row_starts_now_and_its_next_time_fires_once() {
    let app = boot(Kit::Base).await;
    let schedule = app.schedule();
    schedule.run_due().await.assert_nothing_fired();
    let hourly = row(&app, "test.hourly").await.unwrap();
    assert_eq!(hourly.time("through"), Some(start()));
    assert_eq!(hourly.time("next_at"), Some(utc("2026-12-14T11:00:00Z")));
    assert_eq!(hourly.text("definition").as_deref(), Some("every 3600s"));
    assert_eq!(hourly.text("on_missed").as_deref(), Some("once"));
    assert_eq!(hourly.text("on_overlap").as_deref(), Some("skip"));
    assert_eq!(
        row(&app, "test.daily")
            .await
            .unwrap()
            .text("definition")
            .as_deref(),
        Some("cron 0 3 * * * America/Sao_Paulo")
    );
    assert!(row(&app, "test.skip").await.is_some(), "RwfwApp::schedule");

    app.travel(minutes(59));
    schedule.run_due().await.assert_nothing_fired();
    let at = schedule.travel_to_next("test.hourly").await;
    assert_eq!(at, utc("2026-12-14T11:00:00Z"));
    let fired = schedule.run_due().await;
    fired
        .assert_fired("test.hourly")
        .assert_fired("test.skip")
        .assert_fired("test.all")
        .assert_fired("test.allow")
        .assert_not_fired("test.daily");
    assert_eq!(fired.times("test.hourly"), [at]);
    assert_eq!(fired.missed("test.hourly"), 0);
    assert_eq!(fired.outcome("test.hourly"), Some("enqueued"));
    let hourly = row(&app, "test.hourly").await.unwrap();
    assert_eq!(hourly.time("through"), Some(at));
    assert_eq!(hourly.time("last_at"), Some(at));
    assert_eq!(hourly.time("next_at"), Some(utc("2026-12-14T12:00:00Z")));
    assert_eq!(hourly.text("last_outcome").as_deref(), Some("enqueued"));
    assert_eq!(
        hourly.int("last_job_id"),
        Some(fired.jobs("test.hourly")[0].0)
    );

    // The same time again fires nothing.
    schedule.run_due().await.assert_nothing_fired();
    assert_eq!(job_times(&app, "test.hourly").await, [at]);
}

#[rwfw_macros::test]
async fn a_second_registration_keeps_the_mark_and_updates_seen_at() {
    let app = boot(Kit::Base).await;
    let schedule = app.schedule();
    schedule.run_due().await;
    app.travel(minutes(30));
    schedule.run_due().await.assert_nothing_fired();
    let hourly = row(&app, "test.hourly").await.unwrap();
    assert_eq!(hourly.time("through"), Some(start()));
    assert_eq!(hourly.time("defined_at"), Some(start()));
    assert_eq!(hourly.time("seen_at"), Some(start() + minutes(30)));
    assert_eq!(hourly.time("created_at"), Some(start()));
}

#[rwfw_macros::test]
async fn the_job_knows_its_schedule_and_time() {
    let app = boot(Kit::Base).await;
    let schedule = app.schedule();
    schedule.run_due().await;
    let at = schedule.travel_to_next("test.hourly").await;
    schedule.run_due().await.assert_fired("test.hourly");
    let jobs = app.jobs();
    jobs.handle().enqueue(Tick::new("by hand")).await.unwrap();
    let waiting = jobs.waiting::<Tick>().await;
    let hourly = waiting
        .iter()
        .find(|job| job.info.schedule() == Some("test.hourly"))
        .unwrap();
    assert_eq!(hourly.info.scheduled_for(), Some(at));
    let by_hand = waiting
        .iter()
        .find(|job| job.job.label == "by hand")
        .unwrap();
    assert_eq!(by_hand.info.schedule(), None);
    assert_eq!(by_hand.info.scheduled_for(), None);
    jobs.drain().await.assert_all_completed();
    let rows = sql!("SELECT label, schedule, scheduled_for FROM tick_log ORDER BY label")
        .all(app.db())
        .await
        .unwrap();
    let logged: Vec<(String, Option<String>, Option<String>)> = rows
        .iter()
        .map(|row| {
            (
                row.try_get("", "label").unwrap(),
                row.try_get("", "schedule").unwrap(),
                row.try_get("", "scheduled_for").unwrap(),
            )
        })
        .collect();
    assert!(
        logged.contains(&(
            "hourly".into(),
            Some("test.hourly".into()),
            Some(at.to_rfc3339())
        )),
        "{logged:?}"
    );
    assert!(
        logged.contains(&("by hand".into(), None, None)),
        "{logged:?}"
    );
}

#[rwfw_macros::test]
async fn a_slow_round_does_not_lose_the_time_that_falls_due_during_it() {
    let app = boot(Kit::Stall).await;
    let schedule = app.schedule();
    schedule.run_due().await;
    let first = schedule.travel_to_next("test.stall").await;
    *STALL.lock().unwrap() = Some(app.clock());
    // The round locks at 11:00; the enqueue moves the clock to 12:00 before the commit.
    let fired = schedule.run_due().await;
    assert_eq!(fired.times("test.stall"), [first]);
    assert_eq!(app.now(), first + hours(1));
    assert_eq!(
        row(&app, "test.stall").await.unwrap().time("through"),
        Some(first)
    );
    app.jobs().drain().await.assert_all_completed();
    let fired = schedule.run_due().await;
    assert_eq!(fired.times("test.stall"), [first + hours(1)]);
}

// --- missed times -----------------------------------------------------------------------------

#[rwfw_macros::test]
async fn missed_times_follow_each_policy() {
    let app = boot(Kit::Base).await;
    let (logs, _guard) = Logs::capture();
    let schedule = app.schedule();
    schedule.run_due().await;
    // Down from 10:00 to 15:02: 11:00 to 15:00 fell due, the last two minutes ago.
    app.travel(hours(5) + minutes(2));
    let fired = schedule.run_due().await;
    let latest = utc("2026-12-14T15:00:00Z");
    // Once: the latest, and four missed.
    assert_eq!(fired.times("test.hourly"), [latest]);
    assert_eq!(fired.missed("test.hourly"), 4);
    // Skip: the latest is more than 60 s late, so none.
    fired.assert_not_fired("test.skip");
    assert_eq!(fired.missed("test.skip"), 5);
    assert_eq!(fired.outcome("test.skip"), Some("missed"));
    // All { max: 3 }: the last three, in order.
    assert_eq!(
        fired.times("test.all"),
        [latest - hours(2), latest - hours(1), latest]
    );
    assert_eq!(fired.missed("test.all"), 2);
    let line = logs.line("schedule `test.hourly` missed 4 runs");
    assert!(line.contains("INFO"), "{line}");
    assert!(line.contains("running the one for"), "{line}");
    let line = logs.line("schedule `test.skip` missed 5 runs");
    assert!(line.contains("running none (missed Skip)"), "{line}");
    assert_eq!(
        row(&app, "test.hourly").await.unwrap().int("missed"),
        Some(4)
    );
    // Skip fires a time that is on time.
    schedule.travel_to_next("test.skip").await;
    schedule.run_due().await.assert_fired("test.skip");
}

#[rwfw_macros::test]
async fn missed_skip_fires_within_a_minute() {
    let app = boot(Kit::Base).await;
    let schedule = app.schedule();
    schedule.run_due().await;
    app.travel(hours(1) + chrono::Duration::seconds(59));
    let fired = schedule.run_due().await;
    fired.assert_fired("test.skip");
    assert_eq!(fired.missed("test.skip"), 0);
}

#[rwfw_macros::test]
async fn a_round_a_few_seconds_late_logs_at_debug() {
    let app = boot(Kit::Base).await;
    let (logs, _guard) = Logs::capture();
    let schedule = app.schedule();
    schedule.run_due().await;
    app.travel(hours(1) + chrono::Duration::seconds(3));
    schedule.run_due().await.assert_fired("test.hourly");
    let text = logs.text();
    assert!(!text.contains("INFO rwfw::schedule"), "{text}");
    assert!(
        logs.line("schedule fired schedule.name=test.hourly")
            .contains("late_ms=3000")
    );
}

// --- overlap ----------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn overlap_skip_waits_for_the_previous_job_in_every_state() {
    let app = boot(Kit::Base).await;
    let (logs, _guard) = Logs::capture();
    let schedule = app.schedule();
    schedule.run_due().await;
    schedule.travel_to_next("test.hourly").await;
    let fired = schedule.run_due().await;
    let first = fired.jobs("test.hourly")[0].0;

    // Available: skipped; Allow fires.
    app.travel(hours(1));
    let fired = schedule.run_due().await;
    fired
        .assert_skipped("test.hourly")
        .assert_fired("test.allow");
    assert_eq!(fired.outcome("test.hourly"), Some("overlap"));
    assert!(logs.line("schedule `test.hourly` skipped").contains("INFO"));
    logs.clear();

    // Running, and scheduled without a failure: skipped, now at debug.
    for state in ["running", "scheduled"] {
        set_state(&app, first, state).await;
        app.travel(hours(1));
        schedule.run_due().await.assert_skipped("test.hourly");
    }
    let line = logs.line("schedule `test.hourly` skipped again");
    assert!(line.contains("DEBUG"), "{line}");
    let hourly = row(&app, "test.hourly").await.unwrap();
    assert_eq!(hourly.int("skipped"), Some(3));
    assert_eq!(hourly.int("streak"), Some(3));

    // Completed, dead, cancelled or pruned: it fires.
    let mut previous = first;
    for state in ["completed", "dead", "cancelled", "pruned"] {
        if state == "pruned" {
            sql!("DELETE FROM rwfw_jobs WHERE id = {previous}")
                .execute(app.db())
                .await
                .unwrap();
        } else {
            set_state(&app, previous, state).await;
        }
        app.travel(hours(1));
        let fired = schedule.run_due().await;
        fired.assert_fired("test.hourly");
        previous = fired.jobs("test.hourly")[0].0;
    }
    assert!(
        logs.line("schedule `test.hourly` runs again")
            .contains("3 runs were skipped")
    );
    assert_eq!(
        row(&app, "test.hourly").await.unwrap().int("streak"),
        Some(0)
    );
}

#[rwfw_macros::test]
async fn a_retry_waiting_its_backoff_runs_at_the_next_time() {
    let app = boot(Kit::Retry).await;
    let schedule = app.schedule();
    let jobs = app.jobs();
    schedule.run_due().await;
    schedule.travel_to_next("test.broken").await;
    let fired = schedule.run_due().await;
    let id = fired.jobs("test.broken")[0];
    jobs.run_due().await.assert_ran(1);
    let waiting = jobs.waiting::<Broken>().await;
    assert_eq!(waiting[0].info.state(), JobState::Scheduled);

    // Attempt 1 failed and waits an hour: the next time runs it now, without a new job.
    for attempt in 2..=3 {
        let at = schedule.travel_to_next("test.broken").await;
        let fired = schedule.run_due().await;
        fired
            .assert_advanced("test.broken")
            .assert_not_fired("test.broken");
        assert_eq!(fired.outcome("test.broken"), Some("advanced"));
        let waiting = jobs.waiting::<Broken>().await;
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].info.id(), id);
        assert_eq!(waiting[0].info.state(), JobState::Available);
        assert_eq!(waiting[0].info.scheduled_for(), Some(at));
        jobs.run_due().await.assert_ran(1);
        assert_eq!(
            jobs.handle()
                .status_in(app.db(), id)
                .await
                .unwrap()
                .unwrap()
                .attempt(),
            attempt
        );
    }
    // The third attempt was the last: dead. The next time enqueues a new job.
    assert_eq!(
        jobs.handle()
            .status_in(app.db(), id)
            .await
            .unwrap()
            .unwrap()
            .state(),
        JobState::Dead
    );
    schedule.travel_to_next("test.broken").await;
    let fired = schedule.run_due().await;
    fired.assert_fired("test.broken");
    assert_ne!(fired.jobs("test.broken")[0], id);
}

#[rwfw_macros::test]
async fn a_snoozed_job_is_waited_for_and_not_advanced() {
    let app = boot(Kit::Snooze).await;
    let schedule = app.schedule();
    let jobs = app.jobs();
    schedule.run_due().await;
    schedule.travel_to_next("test.sleepy").await;
    schedule.run_due().await.assert_fired("test.sleepy");
    jobs.run_due().await.assert_ran(1);
    assert_eq!(
        jobs.waiting::<Sleepy>().await[0].info.state(),
        JobState::Scheduled
    );
    schedule.travel_to_next("test.sleepy").await;
    let fired = schedule.run_due().await;
    fired.assert_skipped("test.sleepy");
    assert_eq!(fired.outcome("test.sleepy"), Some("overlap"));
}

/// R29: what a step recorded is of its own time, so the next one does not take the job over.
#[rwfw_macros::test]
async fn a_job_with_a_recorded_step_is_waited_for_and_not_advanced() {
    let app = boot(Kit::Steps).await;
    let schedule = app.schedule();
    let jobs = app.jobs();
    schedule.run_due().await;
    let at = schedule.travel_to_next("test.halfway").await;
    let fired = schedule.run_due().await;
    let id = fired.jobs("test.halfway")[0];
    jobs.run_due().await.assert_ran(1);
    schedule.travel_to_next("test.halfway").await;
    let fired = schedule.run_due().await;
    fired.assert_skipped("test.halfway");
    assert_eq!(fired.outcome("test.halfway"), Some("overlap"));
    let waiting = jobs.waiting::<Halfway>().await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].info.id(), id);
    assert_eq!(waiting[0].info.state(), JobState::Scheduled);
    assert_eq!(waiting[0].info.scheduled_for(), Some(at));
}

#[rwfw_macros::test]
async fn a_job_a_handler_enqueued_does_not_hold_the_schedule() {
    let app = boot(Kit::Keyed).await;
    let schedule = app.schedule();
    let jobs = app.jobs();
    schedule.run_due().await;
    let handler = jobs
        .handle()
        .enqueue(Keyed { key: "k".into() })
        .await
        .unwrap()
        .id()
        .unwrap();
    schedule.travel_to_next("test.keyed").await;
    let fired = schedule.run_due().await;
    assert_eq!(fired.outcome("test.keyed"), Some("duplicate"));
    assert_eq!(fired.jobs("test.keyed"), [handler]);
    assert_eq!(
        row(&app, "test.keyed").await.unwrap().int("last_job_id"),
        None
    );
    app.travel(hours(1));
    assert_eq!(
        schedule.run_due().await.outcome("test.keyed"),
        Some("duplicate")
    );
    jobs.drain().await.assert_all_completed();
    app.travel(hours(1));
    let fired = schedule.run_due().await;
    assert_eq!(fired.outcome("test.keyed"), Some("enqueued"));
    let id = fired.jobs("test.keyed")[0];
    assert_eq!(
        row(&app, "test.keyed").await.unwrap().int("last_job_id"),
        Some(id.0)
    );
    // Its own job, now waiting, holds it: a Duplicate of the schedule's job is an overlap.
    app.travel(hours(1));
    schedule.run_due().await.assert_skipped("test.keyed");
}

#[rwfw_macros::test]
async fn a_merged_job_passes_to_the_schedule() {
    let app = boot(Kit::Debounced).await;
    let schedule = app.schedule();
    let jobs = app.jobs();
    schedule.run_due().await;
    let handler = jobs
        .handle()
        .enqueue(Debounced { key: "d".into() })
        .await
        .unwrap()
        .id()
        .unwrap();
    let at = schedule.travel_to_next("test.debounced").await;
    let fired = schedule.run_due().await;
    assert_eq!(fired.outcome("test.debounced"), Some("merged"));
    assert_eq!(fired.jobs("test.debounced"), [handler]);
    let waiting = jobs.waiting::<Debounced>().await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].info.schedule(), Some("test.debounced"));
    assert_eq!(waiting[0].info.scheduled_for(), Some(at));
    assert_eq!(
        row(&app, "test.debounced")
            .await
            .unwrap()
            .int("last_job_id"),
        Some(handler.0)
    );
}

// --- the brake and a failing round ------------------------------------------------------------

#[rwfw_macros::test]
async fn the_brake_lets_overlap_skip_through_and_rolls_back_allow() {
    let app = boot_with(TestApp::builder().config("jobs.max_backlog", 2), Kit::Base).await;
    let schedule = app.schedule();
    let jobs = app.jobs();
    schedule.run_due().await;
    for n in 0..3 {
        jobs.handle()
            .enqueue(Tick::new(&format!("by hand {n}")))
            .await
            .unwrap();
    }
    jobs.watch_once().await;
    schedule.travel_to_next("test.allow").await;
    let fired = schedule.run_due().await;
    fired.assert_fired("test.hourly").assert_fired("test.skip");
    let error = fired.assert_failed("test.allow");
    assert!(error.contains("backlog"), "{error}");
    fired.assert_not_fired("test.allow");
    // The round went back: no job, the mark where it was, and the failure on the row.
    assert!(job_times(&app, "test.allow").await.is_empty());
    let allow = row(&app, "test.allow").await.unwrap();
    assert_eq!(allow.time("through"), Some(start()));
    assert!(allow.time("failed_at").is_some());
    assert!(allow.text("last_error").unwrap().contains("backlog"));
    // The brake lets go: the missed time fires (Once).
    jobs.drain().await;
    jobs.watch_once().await;
    let fired = schedule.run_due().await;
    assert_eq!(fired.times("test.allow"), [utc("2026-12-14T11:00:00Z")]);
}

/// The failure is written on the row the round has just let go of. On Postgres a rollback that
/// nobody waits for still holds it, and the failure was lost now and then.
#[rwfw_macros::test]
async fn every_failed_round_is_on_its_row() {
    let app = boot_with(TestApp::builder().config("jobs.max_backlog", 2), Kit::Base).await;
    let schedule = app.schedule();
    let jobs = app.jobs();
    schedule.run_due().await;
    for n in 0..3 {
        jobs.handle()
            .enqueue(Tick::new(&format!("by hand {n}")))
            .await
            .unwrap();
    }
    jobs.watch_once().await;
    for round in 0..40 {
        sql!("UPDATE rwfw_schedules SET failed_at = NULL, last_error = NULL")
            .execute(app.db())
            .await
            .unwrap();
        schedule.travel_to_next("test.allow").await;
        schedule.run_due().await.assert_failed("test.allow");
        let allow = row(&app, "test.allow").await.unwrap();
        assert!(allow.time("failed_at").is_some(), "round {round}");
    }
}

// --- definitions that change ------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_new_definition_does_not_run_the_past_but_runs_the_last_minute() {
    let app = boot(Kit::Base).await;
    let (logs, _guard) = Logs::capture();
    app.schedule().run_due().await;
    app.travel(hours(2) + chrono::Duration::seconds(30));
    let other = instance(&app, Kit::HalfHour).await;
    let fired = other.schedule().run_due().await;
    // 10:30, 11:00 and 11:30 are before the change; 12:00 is in its last minute.
    assert_eq!(fired.times("test.hourly"), [utc("2026-12-14T12:00:00Z")]);
    assert_eq!(fired.missed("test.hourly"), 0);
    assert!(logs.has("schedule `test.hourly` changed: every 3600s → every 1800s"));
    let hourly = row(&app, "test.hourly").await.unwrap();
    assert_eq!(hourly.text("definition").as_deref(), Some("every 1800s"));
    assert_eq!(
        hourly.time("defined_at"),
        Some(start() + hours(2) + chrono::Duration::seconds(30))
    );
}

#[rwfw_macros::test]
async fn a_monthly_changed_on_the_15th_fires_on_the_1st_after_a_deploy_at_six() {
    let app = boot(Kit::Monthly).await;
    app.schedule().run_due().await;
    app.travel_to(utc("2026-12-15T10:00:00Z"));
    let changed = instance(&app, Kit::MonthlyChanged).await;
    changed.schedule().run_due().await.assert_nothing_fired();
    // Nothing runs the scheduler until a deploy at 06:00 on the 1st.
    app.travel_to(utc("2027-01-01T06:00:00Z"));
    let deployed = instance(&app, Kit::MonthlyChanged).await;
    let fired = deployed.schedule().run_due().await;
    assert_eq!(fired.times("test.monthly"), [utc("2027-01-01T04:00:00Z")]);
}

#[rwfw_macros::test]
async fn two_binaries_taking_turns_fire_each_time_once() {
    let app = boot(Kit::Base).await;
    let other = instance(&app, Kit::HalfHour).await;
    let mine = app.schedule();
    let theirs = other.schedule();
    mine.run_due().await;
    for turn in 1..=6 {
        app.travel(minutes(30));
        if turn % 2 == 1 {
            theirs.run_due().await.assert_fired("test.hourly");
        } else {
            mine.run_due().await.assert_fired("test.hourly");
        }
        app.jobs().drain().await;
    }
    let times = job_times(&app, "test.hourly").await;
    let expected: Vec<DateTime<Utc>> = (1..=6).map(|n| start() + minutes(30 * n)).collect();
    assert_eq!(times, expected);
}

// --- pause, config, forget, orphans and the clock ---------------------------------------------

#[rwfw_macros::test]
async fn a_paused_schedule_resumes_without_running_the_paused_times() {
    let app = boot(Kit::Base).await;
    let schedule = app.schedule();
    schedule.run_due().await;
    let out = command(
        &app,
        &[
            "schedule:pause",
            "test.hourly",
            "--reason",
            "provider migration",
        ],
    )
    .await
    .unwrap();
    assert!(out.contains("Schedule `test.hourly` paused"), "{out}");
    app.travel(hours(3));
    let fired = schedule.run_due().await;
    fired
        .assert_not_fired("test.hourly")
        .assert_fired("test.allow");
    let list = command(&app, &["schedule:list"]).await.unwrap();
    assert!(list.contains("paused 3h ago: provider migration"), "{list}");
    let out = command(&app, &["schedule:resume", "test.hourly"])
        .await
        .unwrap();
    assert!(out.contains("the paused times are not run"), "{out}");
    let hourly = row(&app, "test.hourly").await.unwrap();
    assert_eq!(hourly.time("through"), Some(start() + hours(3)));
    assert_eq!(hourly.time("next_at"), Some(start() + hours(4)));
    schedule.run_due().await.assert_not_fired("test.hourly");
    schedule.travel_to_next("test.hourly").await;
    let fired = schedule.run_due().await;
    assert_eq!(fired.times("test.hourly"), [start() + hours(4)]);
    assert_eq!(fired.missed("test.hourly"), 0);
}

#[rwfw_macros::test]
async fn a_disabled_schedule_never_fires_here() {
    let app = boot_with(
        TestApp::builder().config("schedule.disabled", "test.hourly, test.nothing"),
        Kit::Base,
    )
    .await;
    let schedule = app.schedule();
    schedule.run_due().await;
    app.travel(hours(2));
    schedule
        .run_due()
        .await
        .assert_not_fired("test.hourly")
        .assert_fired("test.allow");
    let list = command(&app, &["schedule:list"]).await.unwrap();
    assert!(
        list.contains("test.hourly  (test.tick)  every 1h\n    disabled by config here"),
        "{list}"
    );
}

#[rwfw_macros::test]
async fn forget_waits_two_hours_after_the_last_worker() {
    let app = boot(Kit::Base).await;
    let schedule = app.schedule();
    schedule.run_due().await;
    let error = command(&app, &["schedule:forget", "test.hourly"])
        .await
        .unwrap_err();
    assert!(error.contains("remove it from the code first"), "{error}");
    app.travel(hours(3));
    let out = command(&app, &["schedule:forget", "test.hourly"])
        .await
        .unwrap();
    assert!(out.contains("forgotten"), "{out}");
    assert!(row(&app, "test.hourly").await.is_none());
    // A worker that declares it registers it again, from now.
    schedule.run_due().await.assert_not_fired("test.hourly");
    assert_eq!(
        row(&app, "test.hourly").await.unwrap().time("through"),
        Some(start() + hours(3))
    );
}

#[rwfw_macros::test]
async fn the_maintenance_deletes_the_rows_nobody_declares_after_seven_days() {
    let app = boot(Kit::Base).await;
    app.schedule().run_due().await;
    let other = instance(&app, Kit::Extra).await;
    other.schedule().run_due().await;
    app.travel(chrono::Duration::days(6));
    app.jobs().maintain().await;
    assert!(row(&app, "test.extra").await.is_some());
    app.travel(chrono::Duration::days(2));
    app.jobs().maintain().await;
    assert!(row(&app, "test.extra").await.is_none());
    // The ones this binary declares stay, though no worker saw them for 8 days.
    assert!(row(&app, "test.hourly").await.is_some());
}

#[rwfw_macros::test]
async fn a_clock_that_went_back_past_a_period_starts_again_from_now() {
    let app = boot(Kit::Base).await;
    let (logs, _guard) = Logs::capture();
    let schedule = app.schedule();
    schedule.run_due().await;
    schedule.travel_to_next("test.hourly").await;
    schedule.run_due().await.assert_fired("test.hourly");
    app.jobs().drain().await;

    // 30 minutes back: less than the period, so the instance waits.
    app.travel(-minutes(30));
    schedule.run_due().await.assert_not_fired("test.hourly");
    assert_eq!(
        row(&app, "test.hourly").await.unwrap().time("through"),
        Some(start() + hours(1))
    );

    // Three hours back: the mark goes back to now.
    app.travel(-hours(2) - minutes(30));
    let now = app.now();
    schedule.run_due().await.assert_not_fired("test.hourly");
    assert!(
        logs.line("schedule `test.hourly`: the clock went back")
            .contains("WARN")
    );
    assert_eq!(
        row(&app, "test.hourly").await.unwrap().time("through"),
        Some(now)
    );
    let at = schedule.travel_to_next("test.hourly").await;
    assert_eq!(at, start() - hours(1));
    schedule.run_due().await.assert_fired("test.hourly");
}

// --- the harness and the commands -------------------------------------------------------------

#[rwfw_macros::test]
async fn upcoming_reads_the_definition_without_the_database() {
    let app = boot(Kit::Base).await;
    let schedule = app.schedule();
    assert_eq!(
        schedule.upcoming("test.daily", 2),
        [utc("2026-12-15T06:00:00Z"), utc("2026-12-16T06:00:00Z")]
    );
    assert_eq!(
        schedule.upcoming("test.hourly", 1),
        [utc("2026-12-14T11:00:00Z")]
    );
}

#[rwfw_macros::test]
async fn fire_enqueues_now_and_holds_the_overlap() {
    let app = boot(Kit::Base).await;
    let schedule = app.schedule();
    let enqueued = schedule.fire("test.hourly").await;
    assert!(enqueued.is_new());
    let hourly = row(&app, "test.hourly").await.unwrap();
    assert_eq!(hourly.int("last_job_id"), Some(enqueued.id().unwrap().0));
    assert_eq!(hourly.time("through"), Some(start()));
    assert_eq!(job_times(&app, "test.hourly").await, [start()]);
    schedule.travel_to_next("test.hourly").await;
    schedule.run_due().await.assert_skipped("test.hourly");
}

#[rwfw_macros::test]
async fn the_commands_read_the_rows() {
    let app = boot(Kit::Base).await;
    let empty = command(&app, &["schedule:list"]).await.unwrap();
    assert!(empty.contains("No schedules"), "{empty}");
    let schedule = app.schedule();
    schedule.run_due().await;
    schedule.travel_to_next("test.hourly").await;
    schedule.run_due().await;
    let list = command(&app, &["schedule:list"]).await.unwrap();
    for name in [
        "test.hourly",
        "test.skip",
        "test.all",
        "test.allow",
        "test.daily",
    ] {
        assert!(list.contains(name), "{list}");
    }
    assert!(
        list.contains("test.daily  (test.tick)  0 3 * * * America/Sao_Paulo (At 03:00)"),
        "{list}"
    );
    assert!(list.contains("seen by a worker just now"), "{list}");
    let show = command(&app, &["schedule:show", "test.daily"])
        .await
        .unwrap();
    assert!(show.contains("Next 10 times:"), "{show}");
    assert!(
        show.contains("2026-12-15 03:00 America/Sao_Paulo (2026-12-15 06:00:00 UTC)"),
        "{show}"
    );
    let show = command(&app, &["schedule:show", "test.hourly"])
        .await
        .unwrap();
    assert!(show.contains("Last jobs:"), "{show}");
    assert!(show.contains("available"), "{show}");
    let run = command(&app, &["schedule:run", "test.daily"])
        .await
        .unwrap();
    assert!(
        run.contains("Schedule `test.daily`: enqueued job #"),
        "{run}"
    );
    let error = command(&app, &["schedule:run", "test.nothing"])
        .await
        .unwrap_err();
    assert!(error.contains("no schedule `test.nothing`"), "{error}");
    let error = command(&app, &["schedule:list", "extra"])
        .await
        .unwrap_err();
    assert!(error.contains("takes no argument"), "{error}");
}

#[rwfw_macros::test]
async fn row_security_refuses_a_scheduled_job_that_is_not_unscoped() {
    // config/test.yaml names a runtime role. The rule reads the config, so it holds on SQLite
    // too: an app that tests on SQLite sees what Postgres would refuse.
    let error = TestApp::builder()
        .try_boot(
            async |config| build(config, Kit::Scoped).await,
            run_migrations,
        )
        .await
        .expect_err("a scoped job was scheduled under row-level security");
    let error = format!("{error:#}");
    assert!(
        error.contains("schedule `test.scoped`: database.runtime_role is set"),
        "{error}"
    );
    assert!(error.contains("#[job(unscoped = \"..\")]"), "{error}");
}

#[rwfw_macros::test]
async fn health_shows_the_scheduler_off_without_a_worker() {
    let app = boot(Kit::Base).await;
    let body: serde_json::Value = app.get("/health").await.assert_ok().json();
    assert_eq!(body["jobs"]["scheduler"], "off");
}

// --- alarms -----------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_schedule_no_process_runs_is_late_after_five_minutes_awake() {
    let app = boot(Kit::Base).await;
    let (logs, _guard) = Logs::capture();
    let jobs = app.jobs();
    // No row: it counts from when the process woke.
    jobs.watch_once().await;
    app.travel(hours(1) + minutes(4));
    jobs.watch_once().await;
    assert!(!logs.has("is late"), "{}", logs.text());
    app.travel(minutes(2));
    jobs.watch_once().await;
    let line = logs.line("schedule `test.hourly` is late");
    assert!(line.contains("ERROR"), "{line}");
    assert!(line.contains("it has no row in rwfw_schedules"), "{line}");
}

#[rwfw_macros::test]
async fn a_row_nobody_handles_is_late() {
    let app = boot(Kit::Base).await;
    let (logs, _guard) = Logs::capture();
    let jobs = app.jobs();
    app.schedule().run_due().await;
    jobs.watch_once().await;
    app.travel(hours(2));
    jobs.watch_once().await;
    let line = logs.line("schedule `test.hourly` is late");
    assert!(line.contains("no process runs the scheduler"), "{line}");
    // A process that wakes now waits 5 minutes before it says so.
    logs.clear();
    app.jobs().watch_once().await;
    assert!(!logs.has("is late"), "{}", logs.text());
}

#[rwfw_macros::test]
async fn no_alarm_for_a_paused_disabled_or_changed_schedule() {
    let app = boot_with(
        TestApp::builder().config("schedule.disabled", "test.skip"),
        Kit::Base,
    )
    .await;
    let (logs, _guard) = Logs::capture();
    let jobs = app.jobs();
    app.schedule().run_due().await;
    command(&app, &["schedule:pause", "test.allow"])
        .await
        .unwrap();
    let other = instance(&app, Kit::HalfHour).await;
    other.schedule().run_due().await;
    jobs.watch_once().await;
    app.travel(hours(2));
    jobs.watch_once().await;
    assert!(logs.has("schedule `test.all` is late"), "{}", logs.text());
    for name in ["test.allow", "test.skip", "test.hourly"] {
        assert!(
            !logs.has(&format!("schedule `{name}` is late")),
            "{name}: {}",
            logs.text()
        );
    }
    // A resume moves the mark: not late.
    command(&app, &["schedule:resume", "test.allow"])
        .await
        .unwrap();
    logs.clear();
    app.travel(minutes(1));
    jobs.watch_once().await;
    assert!(
        !logs.has("schedule `test.allow` is late"),
        "{}",
        logs.text()
    );
}

#[rwfw_macros::test]
async fn a_schedule_held_by_its_job_warns_that_it_stopped() {
    let app = boot(Kit::Base).await;
    let (logs, _guard) = Logs::capture();
    let jobs = app.jobs();
    let schedule = app.schedule();
    schedule.run_due().await;
    jobs.watch_once().await;
    schedule.travel_to_next("test.hourly").await;
    schedule.run_due().await.assert_fired("test.hourly");
    for _ in 0..4 {
        app.travel(hours(1));
        schedule.run_due().await.assert_skipped("test.hourly");
        jobs.watch_once().await;
    }
    let line = logs.line("schedule `test.hourly` has not enqueued a job for");
    assert!(line.contains("WARN"), "{line}");
    assert!(line.contains("gave `overlap`"), "{line}");
    assert!(line.contains("available"), "{line}");
    assert!(!logs.has("schedule `test.allow` has not enqueued"));
}

// --- several instances ------------------------------------------------------------------------

#[rwfw_macros::test]
async fn concurrent_instances_fire_each_time_once() {
    let app = boot(Kit::Many).await;
    let count = if on_postgres(&app) { 8 } else { 4 };
    let mut schedules = vec![app.schedule()];
    let mut others = Vec::new();
    for _ in 1..count {
        let other = instance(&app, Kit::Many).await;
        schedules.push(other.schedule());
        others.push(other);
    }
    schedules[0].run_due().await;
    let schedules: Vec<Arc<rwfw_core::testing::TestSchedule>> =
        schedules.into_iter().map(Arc::new).collect();
    for _ in 0..200 {
        app.travel(hours(1));
        let mut set = tokio::task::JoinSet::new();
        for schedule in &schedules {
            let schedule = schedule.clone();
            set.spawn(async move { schedule.run_due().await.times("test.many").len() });
        }
        let mut fired = 0;
        while let Some(result) = set.join_next().await {
            fired += result.unwrap();
        }
        assert_eq!(fired, 1);
    }
    let times = job_times(&app, "test.many").await;
    assert_eq!(times.len(), 200);
    assert_eq!(times.iter().collect::<BTreeSet<_>>().len(), 200);
}

// --- Postgres only ----------------------------------------------------------------------------

#[rwfw_macros::test]
async fn the_real_loop_fires_each_second_once_across_three_instances() {
    let app = TestApp::builder()
        .boot(
            async |config| build(config, Kit::Fast).await,
            run_migrations,
        )
        .await;
    if !on_postgres(&app) {
        return;
    }
    let second = instance(&app, Kit::Fast).await;
    let third = instance(&app, Kit::Fast).await;
    let workers = [
        app.jobs().start_worker_with_scheduler().await,
        second.jobs().start_worker_with_scheduler().await,
        third.jobs().start_worker_with_scheduler().await,
    ];
    tokio::time::sleep(Duration::from_millis(3500)).await;
    drop(workers);
    let times = job_times(&app, "test.fast").await;
    assert!(times.len() >= 2, "{times:?}");
    let distinct: BTreeSet<_> = times.iter().collect();
    assert_eq!(distinct.len(), times.len(), "{times:?}");
    for pair in times.windows(2) {
        assert_eq!(pair[1] - pair[0], chrono::Duration::seconds(1), "{times:?}");
    }
}

// Reading an array takes the driver of Postgres.
#[cfg(feature = "postgres")]
#[rwfw_macros::test]
async fn the_schedules_table_takes_hot_updates() {
    let app = boot(Kit::Base).await;
    if !on_postgres(&app) {
        return;
    }
    // Only the key is indexed, and it never changes: every update of the mark can be HOT.
    let indexes = sql!("SELECT indexname FROM pg_indexes WHERE tablename = 'rwfw_schedules'")
        .all(app.db())
        .await
        .unwrap();
    assert_eq!(indexes.len(), 1);
    let options: Option<Vec<String>> =
        sql!("SELECT reloptions FROM pg_class WHERE oid = 'public.rwfw_schedules'::regclass")
            .one(app.db())
            .await
            .unwrap()
            .try_get("", "reloptions")
            .unwrap();
    assert_eq!(options, Some(vec!["fillfactor=50".to_string()]));
}

#[rwfw_macros::test]
async fn a_locked_row_is_skipped_by_the_round_and_times_out_the_command() {
    let app = boot(Kit::Base).await;
    if !on_postgres(&app) {
        return;
    }
    let schedule = app.schedule();
    schedule.run_due().await;
    app.travel(hours(1));
    let holder = sea_orm::Database::connect(app.database_url())
        .await
        .unwrap();
    let tx = sea_orm::TransactionTrait::begin(&holder).await.unwrap();
    sql!("SELECT name FROM rwfw_schedules WHERE name = 'test.hourly' FOR UPDATE")
        .execute(&tx)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let fired = schedule.run_due().await;
    fired
        .assert_not_fired("test.hourly")
        .assert_fired("test.allow");
    assert!(started.elapsed() < Duration::from_secs(4));
    let started = std::time::Instant::now();
    let error = command(&app, &["schedule:run", "test.hourly"])
        .await
        .unwrap_err();
    assert!(error.contains("lock timeout"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(8));
    tx.rollback().await.unwrap();
    holder.close().await.unwrap();
    schedule.run_due().await.assert_fired("test.hourly");
}
