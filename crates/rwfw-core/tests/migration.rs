//! R15: the down of a migration, `rollback`, `status`, the transaction and the lock, on the
//! database of each test. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use axum::Router;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{
    self, Migration, MigrationReport, MigrationState, Rollback, run_pending_migrations,
};
use rwfw_core::module::Module;
use rwfw_core::testing::TestApp;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};

#[derive(Clone)]
struct Fixed(&'static str, Vec<Migration>);

#[async_trait::async_trait]
impl Module for Fixed {
    fn name(&self) -> &str {
        self.0
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn migrations(&self) -> Vec<Migration> {
        self.1.clone()
    }
}

fn modules(list: &[Fixed]) -> Vec<Box<dyn Module>> {
    list.iter()
        .map(|module| Box::new(module.clone()) as Box<dyn Module>)
        .collect()
}

const A1: Migration =
    Migration::new("1", "create_mg_a1", "CREATE TABLE mg_a1 (id INTEGER)").down("DROP TABLE mg_a1");
const A2: Migration =
    Migration::new("2", "create_mg_a2", "CREATE TABLE mg_a2 (id INTEGER)").down("DROP TABLE mg_a2");
const B1: Migration =
    Migration::new("1", "create_mg_b1", "CREATE TABLE mg_b1 (id INTEGER)").down("DROP TABLE mg_b1");

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).build().await
}

/// The framework's tables only, in batch 1.
async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = run_pending_migrations(&db, &[]).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::boot(build_router, run_migrations).await
}

async fn has_table(db: &DatabaseConnection, table: &str) -> bool {
    db.query_one(Statement::from_string(
        db.get_database_backend(),
        format!("SELECT COUNT(*) AS n FROM {table}"),
    ))
    .await
    .is_ok()
}

fn names(records: Vec<&migration::MigrationRecord>) -> Vec<String> {
    records
        .into_iter()
        .map(|record| record.to_string())
        .collect()
}

/// `a:1` in batch 2, `a:2` and `b:1` in batch 3.
async fn three_batches(db: &DatabaseConnection) {
    run_pending_migrations(db, &modules(&[Fixed("a", vec![A1])]))
        .await
        .unwrap();
    let report = run_pending_migrations(
        db,
        &modules(&[Fixed("a", vec![A1, A2]), Fixed("b", vec![B1])]),
    )
    .await
    .unwrap();
    assert_eq!(report.applied.len(), 2);
}

fn all() -> Vec<Box<dyn Module>> {
    modules(&[Fixed("a", vec![A1, A2]), Fixed("b", vec![B1])])
}

#[rwfw_macros::test(app = app)]
async fn rollback_undoes_the_last_batch_newest_first(app: TestApp) {
    let db = app.db();
    three_batches(db).await;

    let report = migration::rollback(db, &all(), Rollback::LastBatch)
        .await
        .unwrap();
    assert_eq!(
        names(report.rolled_back.iter().collect()),
        ["b:1 create_mg_b1", "a:2 create_mg_a2"]
    );
    assert!(has_table(db, "mg_a1").await);
    assert!(!has_table(db, "mg_a2").await);
    assert!(!has_table(db, "mg_b1").await);

    let statuses = migration::status(db, &all()).await.unwrap();
    let state = |module: &str, version: &str| {
        statuses
            .iter()
            .find(|status| status.module == module && status.version == version)
            .map(|status| (status.state, status.batch))
            .unwrap()
    };
    assert_eq!(
        state("rwfw", "202612080001"),
        (MigrationState::Applied, Some(1))
    );
    assert_eq!(state("a", "1"), (MigrationState::Applied, Some(2)));
    assert_eq!(state("a", "2"), (MigrationState::Pending, None));
    assert_eq!(state("b", "1"), (MigrationState::Pending, None));

    // Migrating again applies them again, in a new batch.
    let report = run_pending_migrations(db, &all()).await.unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(has_table(db, "mg_b1").await);
}

#[rwfw_macros::test(app = app)]
async fn step_counts_migrations_across_batches(app: TestApp) {
    let db = app.db();
    three_batches(db).await;

    let plan = migration::plan_rollback(db, &all(), Rollback::Steps(3))
        .await
        .unwrap();
    assert_eq!(
        names(plan.migrations()),
        ["b:1 create_mg_b1", "a:2 create_mg_a2", "a:1 create_mg_a1"]
    );
    plan.run(db).await.unwrap();
    assert!(!has_table(db, "mg_a1").await);
}

#[rwfw_macros::test(app = app)]
async fn a_migration_without_a_down_stops_the_whole_rollback(app: TestApp) {
    let db = app.db();
    three_batches(db).await;

    // Twenty steps reach the framework's flash table, which has no down, past the steps of the
    // jobs, the features, the trace of the jobs, the API tokens, the grants, the memberships, the columns of the shown
    // flash, the chains and batches, the storage, the notifications, the presence, the mail
    // ledger, the cache and limits, the schedules, the job tables and the functions of the tenant
    // scope, which have one.
    let error = migration::rollback(db, &all(), Rollback::Steps(20))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("rwfw:202612080001 create_flash_table has no down migration"),
        "{error}"
    );
    assert!(error.contains("Nothing was rolled back."), "{error}");
    for table in ["mg_a1", "mg_a2", "mg_b1"] {
        assert!(has_table(db, table).await, "{table}");
    }
}

#[rwfw_macros::test(app = app)]
async fn a_migration_the_code_no_longer_has_stops_the_rollback(app: TestApp) {
    let db = app.db();
    three_batches(db).await;

    let without_b = modules(&[Fixed("a", vec![A1, A2])]);
    let error = migration::rollback(db, &without_b, Rollback::LastBatch)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("b:1 is in rwfw_migrations but not in the code of module b"),
        "{error}"
    );
    assert!(has_table(db, "mg_a2").await);

    let statuses = migration::status(db, &without_b).await.unwrap();
    let b = statuses.iter().find(|status| status.module == "b").unwrap();
    assert_eq!(b.state, MigrationState::Missing);
    assert!(!b.has_down);
}

#[rwfw_macros::test(app = app)]
async fn a_migration_whose_up_changed_rolls_back_with_the_down_of_the_code(app: TestApp) {
    let db = app.db();
    run_pending_migrations(db, &modules(&[Fixed("a", vec![A1])]))
        .await
        .unwrap();

    let edited = Migration::new(
        "1",
        "create_mg_a1",
        "CREATE TABLE mg_a1 (id INTEGER, title TEXT)",
    )
    .down("DROP TABLE mg_a1");
    let code = modules(&[Fixed("a", vec![edited])]);

    let statuses = migration::status(db, &code).await.unwrap();
    assert_eq!(statuses.last().unwrap().state, MigrationState::Changed);
    let error = run_pending_migrations(db, &code).await.unwrap_err();
    assert!(error.to_string().contains("checksum mismatch"), "{error}");

    let plan = migration::plan_rollback(db, &code, Rollback::LastBatch)
        .await
        .unwrap();
    assert_eq!(names(plan.changed()), ["a:1 create_mg_a1"]);
    plan.run(db).await.unwrap();

    // The loop of the developer: roll back, fix, migrate.
    run_pending_migrations(db, &code).await.unwrap();
    let statuses = migration::status(db, &code).await.unwrap();
    assert_eq!(statuses.last().unwrap().state, MigrationState::Applied);
}

#[rwfw_macros::test(app = app)]
async fn nothing_to_roll_back_is_an_empty_plan(app: TestApp) {
    let db = app.db();
    let plan = migration::plan_rollback(db, &all(), Rollback::Steps(0))
        .await
        .unwrap();
    assert!(plan.is_empty());
}

#[rwfw_macros::test(app = app)]
async fn a_failing_migration_leaves_nothing_behind(app: TestApp) {
    let db = app.db();
    let broken = Migration::new(
        "1",
        "half",
        "CREATE TABLE mg_half (id INTEGER); INSERT INTO mg_nowhere VALUES (1);",
    );
    let error = run_pending_migrations(db, &modules(&[Fixed("a", vec![broken.clone()])]))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Migration a:1 (half) failed and was rolled back"),
        "{error}"
    );
    assert!(!has_table(db, "mg_half").await);
    let statuses = migration::status(db, &modules(&[Fixed("a", vec![broken])]))
        .await
        .unwrap();
    assert_eq!(statuses.last().unwrap().state, MigrationState::Pending);
}

#[rwfw_macros::test(app = app)]
async fn outside_a_transaction_what_ran_stays(app: TestApp) {
    let db = app.db();
    let broken = Migration::new(
        "1",
        "half",
        "CREATE TABLE mg_half (id INTEGER); INSERT INTO mg_nowhere VALUES (1);",
    )
    .without_transaction();
    let error = run_pending_migrations(db, &modules(&[Fixed("a", vec![broken])]))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("failed outside a transaction, so part of it may have run"),
        "{error}"
    );
    // SQLite commits each statement on its own. Postgres runs a body of several statements in
    // an implicit transaction, even outside an explicit one.
    let sqlite = db.get_database_backend() == DatabaseBackend::Sqlite;
    assert_eq!(has_table(db, "mg_half").await, sqlite);

    // And one that works outside a transaction is recorded and rolls back.
    let fine = Migration::new("2", "fine", "CREATE TABLE mg_fine (id INTEGER)")
        .down("DROP TABLE mg_fine")
        .without_transaction();
    run_pending_migrations(db, &modules(&[Fixed("b", vec![fine.clone()])]))
        .await
        .unwrap();
    migration::rollback(db, &modules(&[Fixed("b", vec![fine])]), Rollback::LastBatch)
        .await
        .unwrap();
    assert!(!has_table(db, "mg_fine").await);
}

#[rwfw_macros::test(app = app)]
async fn an_old_ledger_gets_the_new_columns(app: TestApp) {
    let db = app.db();
    let backend = db.get_database_backend();
    let flash = migration::core_migrations().remove(0);
    // The ledger as RWFW wrote it before R15, with the framework's migration in it.
    // The job tables came after R15: an app of then had none, and its flash table had only
    // the columns of R15.
    for sql in [
        "DROP TABLE rwfw_migrations".to_string(),
        "DROP TABLE rwfw_flash".to_string(),
        "CREATE TABLE rwfw_flash (id TEXT PRIMARY KEY NOT NULL, data TEXT NOT NULL, \
         expires_at TEXT NOT NULL)"
            .to_string(),
        "DROP TABLE rwfw_features".to_string(),
        "DROP TABLE rwfw_api_tokens".to_string(),
        "DROP TABLE rwfw_guest_sessions".to_string(),
        "DROP TABLE rwfw_grant_links".to_string(),
        "DROP TABLE rwfw_grants".to_string(),
        "DROP TABLE rwfw_memberships".to_string(),
        "DROP TABLE rwfw_job_batches".to_string(),
        "DROP TABLE rwfw_storage_disks".to_string(),
        "DROP TABLE rwfw_storage_pending".to_string(),
        "DROP TABLE rwfw_notification_prefs".to_string(),
        "DROP TABLE rwfw_notification_marks".to_string(),
        "DROP TABLE rwfw_notifications".to_string(),
        "DROP TABLE rwfw_presence".to_string(),
        "DROP TABLE rwfw_mails".to_string(),
        "DROP TABLE rwfw_cache".to_string(),
        "DROP TABLE rwfw_rate_limits".to_string(),
        "DROP TABLE rwfw_budgets".to_string(),
        "DROP TABLE rwfw_budget_slots".to_string(),
        "DROP TABLE rwfw_budget_spend".to_string(),
        "DROP TABLE rwfw_budget_reservations".to_string(),
        "DROP TABLE rwfw_schedules".to_string(),
        "DROP TABLE rwfw_job_throttles".to_string(),
        "DROP TABLE rwfw_job_queues".to_string(),
        "DROP TABLE rwfw_jobs".to_string(),
        "CREATE TABLE rwfw_migrations (module_name TEXT NOT NULL, version TEXT NOT NULL, \
         name TEXT NOT NULL, checksum TEXT NOT NULL, applied_at TEXT NOT NULL, \
         PRIMARY KEY (module_name, version))"
            .to_string(),
        format!(
            "INSERT INTO rwfw_migrations (module_name, version, name, checksum, applied_at) \
             VALUES ('rwfw', '{}', '{}', '{}', '2026-12-01T00:00:00.000+00:00')",
            flash.version,
            flash.name,
            flash.checksum()
        ),
    ] {
        db.execute_unprepared(&sql).await.unwrap();
    }

    let report = run_pending_migrations(db, &modules(&[Fixed("a", vec![A1])]))
        .await
        .unwrap();
    // The newer framework's own migration goes in the same batch.
    assert_eq!(
        names(report.applied.iter().collect()),
        [
            "rwfw:202612100001 create_rwfw_scope",
            "rwfw:202612110001 create_rwfw_jobs",
            "rwfw:202612120001 create_rwfw_schedules",
            "rwfw:202612140001 create_rwfw_cache_and_limits",
            "rwfw:202612140002 create_rwfw_mails",
            "rwfw:202612210001 create_rwfw_presence",
            "rwfw:202612220001 create_rwfw_notifications",
            "rwfw:202612220002 create_rwfw_storage",
            "rwfw:202612230001 add_job_chains_and_batches",
            "rwfw:202612230002 add_shown_to_rwfw_flash",
            "rwfw:202612240001 create_rwfw_memberships",
            "rwfw:202612250001 create_rwfw_grants",
            "rwfw:202612260001 create_rwfw_api_tokens",
            "rwfw:202612280001 add_trace_to_rwfw_jobs",
            "rwfw:202612280002 create_rwfw_features",
            "rwfw:202612310001 add_steps_to_rwfw_jobs",
            "a:1 create_mg_a1"
        ]
    );

    // An older RWFW keeps writing rows without the new columns.
    db.execute_unprepared(
        "INSERT INTO rwfw_migrations (module_name, version, name, checksum, applied_at) \
         VALUES ('old', '1', 'from_an_old_image', 'x', '2026-12-02T00:00:00.000+00:00')",
    )
    .await
    .unwrap();

    let statuses = migration::status(db, &modules(&[Fixed("a", vec![A1])]))
        .await
        .unwrap();
    let batches: Vec<_> = statuses
        .iter()
        .map(|status| (status.module.as_str(), status.batch))
        .collect();
    // Rows without a batch count as batch 1, the oldest.
    assert_eq!(
        batches,
        [
            ("rwfw", Some(1)),
            ("old", Some(1)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("rwfw", Some(2)),
            ("a", Some(2))
        ],
        "{backend:?}"
    );

    // The default rollback reaches only the newest batch.
    let plan = migration::plan_rollback(db, &modules(&[Fixed("a", vec![A1])]), Rollback::LastBatch)
        .await
        .unwrap();
    assert_eq!(
        names(plan.migrations()),
        [
            "a:1 create_mg_a1",
            "rwfw:202612310001 add_steps_to_rwfw_jobs",
            "rwfw:202612280002 create_rwfw_features",
            "rwfw:202612280001 add_trace_to_rwfw_jobs",
            "rwfw:202612260001 create_rwfw_api_tokens",
            "rwfw:202612250001 create_rwfw_grants",
            "rwfw:202612240001 create_rwfw_memberships",
            "rwfw:202612230002 add_shown_to_rwfw_flash",
            "rwfw:202612230001 add_job_chains_and_batches",
            "rwfw:202612220002 create_rwfw_storage",
            "rwfw:202612220001 create_rwfw_notifications",
            "rwfw:202612210001 create_rwfw_presence",
            "rwfw:202612140002 create_rwfw_mails",
            "rwfw:202612140001 create_rwfw_cache_and_limits",
            "rwfw:202612120001 create_rwfw_schedules",
            "rwfw:202612110001 create_rwfw_jobs",
            "rwfw:202612100001 create_rwfw_scope"
        ]
    );
}

#[rwfw_macros::test(app = app)]
async fn status_only_reads(app: TestApp) {
    let db = app.db();
    db.execute_unprepared("DROP TABLE rwfw_migrations")
        .await
        .unwrap();

    let statuses = migration::status(db, &all()).await.unwrap();
    assert!(
        statuses
            .iter()
            .all(|status| status.state == MigrationState::Pending)
    );
    assert_eq!(statuses.len(), 20);
    assert!(
        statuses
            .iter()
            .find(|status| status.module == "a")
            .unwrap()
            .has_down
    );
    assert!(
        !has_table(db, "rwfw_migrations").await,
        "status created the ledger"
    );
}

#[rwfw_macros::test(app = app)]
async fn two_processes_apply_a_migration_once(app: TestApp) {
    if app.db().get_database_backend() != DatabaseBackend::Postgres {
        return;
    }
    // Not idempotent, and slow enough for the two to overlap.
    let slow = Migration::new(
        "1",
        "slow",
        "CREATE TABLE mg_slow (id INTEGER); SELECT pg_sleep(0.3);",
    );
    let first = rwfw_core::db::connect(app.config()).await.unwrap();
    let second = rwfw_core::db::connect(app.config()).await.unwrap();
    let list = modules(&[Fixed("a", vec![slow])]);
    let (one, two) = tokio::join!(
        run_pending_migrations(&first, &list),
        run_pending_migrations(&second, &list)
    );
    let applied = one.unwrap().applied.len() + two.unwrap().applied.len();
    assert_eq!(applied, 1);
}

#[rwfw_macros::test(app = app)]
async fn in_production_the_command_only_lists_without_force(app: TestApp) {
    let db = app.db();
    run_pending_migrations(db, &modules(&[Fixed("a", vec![A1])]))
        .await
        .unwrap();
    let production = app
        .config()
        .clone()
        .with_override("env", "production")
        .unwrap();
    let nothing = async |_: &AppConfig| anyhow::Ok(MigrationReport::default());
    let code = || modules(&[Fixed("a", vec![A1])]);
    let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();

    let mut out = Vec::new();
    let error = rwfw_core::command::run_with(
        &args(&["migrate:rollback"]),
        &production,
        nothing,
        code,
        &mut out,
    )
    .await
    .unwrap_err();
    let printed = String::from_utf8(out).unwrap();
    assert!(
        printed.contains("env is production. This would roll back:\n  a:1 create_mg_a1"),
        "{printed}"
    );
    assert!(error.to_string().contains("--force"), "{error}");
    assert!(has_table(db, "mg_a1").await);

    let mut out = Vec::new();
    rwfw_core::command::run_with(
        &args(&["migrate:rollback", "--force"]),
        &production,
        nothing,
        code,
        &mut out,
    )
    .await
    .unwrap();
    let printed = String::from_utf8(out).unwrap();
    assert!(
        printed.contains("Rolled back a:1 create_mg_a1\nRolled back 1 migration(s)."),
        "{printed}"
    );
    assert!(!has_table(db, "mg_a1").await);

    let mut out = Vec::new();
    rwfw_core::command::run_with(
        &args(&["migrate:status"]),
        &production,
        nothing,
        code,
        &mut out,
    )
    .await
    .unwrap();
    let printed = String::from_utf8(out).unwrap();
    assert!(printed.starts_with("Module  Version"), "{printed}");

    let error = rwfw_core::command::run_with(
        &args(&["migrate:fresh"]),
        &production,
        nothing,
        code,
        &mut Vec::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "Unknown RWFW app command: migrate:fresh");
}

#[rwfw_macros::test(app = app)]
async fn the_status_command_fails_on_a_changed_migration(app: TestApp) {
    let db = app.db();
    run_pending_migrations(db, &modules(&[Fixed("a", vec![A1])]))
        .await
        .unwrap();
    let edited = Migration::new("1", "create_mg_a1", "CREATE TABLE mg_a1 (id BIGINT)");
    let mut out = Vec::new();
    let error = rwfw_core::command::run_with(
        &["migrate:status".to_string()],
        app.config(),
        async |_: &AppConfig| anyhow::Ok(MigrationReport::default()),
        || modules(&[Fixed("a", vec![edited.clone()])]),
        &mut out,
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("1 migration(s) changed"),
        "{error}"
    );
    assert!(String::from_utf8(out).unwrap().contains("changed"));
}

#[rwfw_macros::test(app = app)]
async fn a_migration_of_comments_only_runs_and_rolls_back(app: TestApp) {
    // What `rwfw generate migration` writes before the developer fills it in.
    let empty = Migration::with_sqlite(
        "1",
        "add_due_date",
        "-- add_due_date: the change.\n",
        "-- the same.\n",
    )
    .down("-- what undoes it.\n");
    let list = modules(&[Fixed("a", vec![empty])]);
    let report = run_pending_migrations(app.db(), &list).await.unwrap();
    assert_eq!(report.applied.len(), 1);
    migration::rollback(app.db(), &list, Rollback::LastBatch)
        .await
        .unwrap();
}

#[rwfw_macros::test(app = app)]
async fn the_core_migrations_a_database_lacks_are_listed(app: TestApp) {
    let db = app.db();
    assert!(migration::pending_core(db).await.unwrap().is_empty());
    db.execute_unprepared(
        "DELETE FROM rwfw_migrations WHERE module_name = 'rwfw' AND version = '202612140001'",
    )
    .await
    .unwrap();
    assert_eq!(
        migration::pending_core(db).await.unwrap(),
        ["202612140001_create_rwfw_cache_and_limits"]
    );
}
