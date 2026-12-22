//! R27: the storage on the test's database, stage 1 (`put`, `claim_in`, `delete_in`, the
//! maintenance and `/health`). SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`. Under
//! the harness every disk is `memory`. The app's clock is frozen at 2026-12-22T10:00:00Z.

use std::time::Duration;

use axum::Router;
use chrono::{DateTime, TimeDelta, Utc};
use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::Scope;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::storage::{
    DirectUpload, Pending, Put, Serve, StorageError, TicketRequest, UploadTicket,
};
use rwfw_core::testing::{StorageOp, Swept, TestApp, TestAppBuilder};
use sea_orm::{ConnectionTrait, DatabaseBackend, TransactionTrait};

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

/// A `local` disk (a `memory` one under the harness) and a `memory` one.
fn configured() -> TestAppBuilder {
    TestApp::builder()
        .config("app.url", "https://shop.example.com/")
        .config("storage.default", "files")
        .config("storage.disks.files.driver", "local")
        .config("storage.disks.files.root", "storage/files")
        .config("storage.disks.media.driver", "memory")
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

fn is_sqlite(app: &TestApp) -> bool {
    app.db().get_database_backend() == DatabaseBackend::Sqlite
}

async fn csv(app: &TestApp, body: &'static [u8]) -> Pending {
    app.state()
        .storage
        .put(Put::new("exports", body).content_type("text/csv"))
        .await
        .unwrap()
}

/// What a dropped `Pending` deletes in the background.
async fn eventually_missing(app: &TestApp, key: &str) {
    for _ in 0..200 {
        if app.storage().bytes(key).is_none() && app.storage().pending().await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("`{key}` is still there");
}

// --- off ---------------------------------------------------------------------------------

#[tokio::test]
async fn without_the_section_the_storage_is_off() {
    let app = boot_with(TestApp::builder()).await;
    let storage = &app.state().storage;
    assert!(!storage.is_configured());
    let error = storage
        .put(Put::new("exports", b"x".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::NotConfigured), "{error}");
    let health = app.get("/health").send().await.json_value();
    assert!(health.get("storage").is_none(), "{health}");
}

// --- put and claim -----------------------------------------------------------------------

#[tokio::test]
async fn a_put_claimed_in_a_transaction_is_the_apps() {
    let app = boot().await;
    let pending = csv(&app, b"a,b\n1,2\n").await;
    let key = pending.key().to_string();
    assert!(key.starts_with("exports/"), "{key}");
    assert!(key.ends_with(".csv"), "{key}");
    assert_eq!(key.len(), "exports/".len() + 32 + ".csv".len(), "{key}");
    assert_eq!(pending.disk(), "files");
    assert_eq!(pending.locator(), format!("files:{key}"));
    assert_eq!(pending.size(), 8);
    assert_eq!(pending.content_type(), "text/csv");
    assert_eq!(pending.sha256().map(str::len), Some(64));
    let rows = app.storage().pending().await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].kind, rows[0].key.as_str()), ("put", key.as_str()));

    let tx = app.db().begin().await.unwrap();
    let file = pending.claim_in(&tx).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(file.key(), key);
    assert_eq!(file.size(), 8);
    app.storage().assert_no_pending().await;
    app.storage().assert_stored(&file.locator());
    assert_eq!(
        app.storage().bytes(&key).unwrap().as_ref(),
        b"a,b\n1,2\n".as_slice()
    );
    // Long after, the maintenance leaves it alone.
    app.travel(TimeDelta::days(30));
    assert_eq!(app.storage().sweep().await.deleted, 0);
    app.storage().assert_stored(&key);
}

#[tokio::test]
async fn a_claim_rolled_back_leaves_the_object_to_the_maintenance() {
    let app = boot().await;
    let pending = csv(&app, b"x").await;
    let key = pending.key().to_string();
    let tx = app.db().begin().await.unwrap();
    pending.claim_in(&tx).await.unwrap();
    tx.rollback().await.unwrap();

    assert_eq!(app.storage().pending().await.len(), 1);
    // Before `pending_hours`, nothing goes.
    app.travel(TimeDelta::hours(23));
    assert_eq!(app.storage().sweep().await.deleted, 0);
    app.storage().assert_stored(&key);
    app.travel(TimeDelta::hours(2));
    let swept = app.storage().sweep().await;
    assert_eq!((swept.deleted, swept.failed), (1, 0));
    app.storage().assert_missing(&key);
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn a_pending_dropped_without_a_claim_is_deleted() {
    let app = boot().await;
    let key = csv(&app, b"x").await.key().to_string();
    eventually_missing(&app, &key).await;
}

#[tokio::test]
async fn discard_deletes_the_object_and_its_row_now() {
    let app = boot().await;
    let pending = csv(&app, b"x").await;
    let key = pending.key().to_string();
    pending.discard().await.unwrap();
    app.storage().assert_missing(&key);
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn an_expired_pending_is_not_claimed() {
    let app = boot().await;
    let pending = csv(&app, b"x").await;
    app.travel(TimeDelta::hours(25));
    let error = pending.claim_in(app.db()).await.unwrap_err();
    assert!(matches!(error, StorageError::NotPending), "{error}");
}

#[tokio::test]
async fn a_row_being_swept_is_not_claimed() {
    let app = boot().await;
    let pending = csv(&app, b"x").await;
    let db = app.db();
    let table = match db.get_database_backend() {
        DatabaseBackend::Sqlite => sql!("rwfw_storage_pending"),
        _ => sql!("public.rwfw_storage_pending"),
    };
    let now = Sql::time(app.now());
    sql!("UPDATE {table} SET sweeping_at = {now}")
        .execute(db)
        .await
        .unwrap();
    let error = pending.claim_in(db).await.unwrap_err();
    assert!(matches!(error, StorageError::NotPending), "{error}");
}

#[tokio::test]
async fn a_claim_is_done_once() {
    let app = boot().await;
    let pending = csv(&app, b"x").await;
    let key = pending.key().to_string();
    let file = pending.claim_in(app.db()).await.unwrap();
    assert_eq!(file.key(), key);
    // Through the pool the claim commits at once.
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn the_stored_file_keeps_the_type_the_name_and_the_hash() {
    let app = boot().await;
    let pending = app
        .state()
        .storage
        .put(
            Put::new("docs", b"%PDF-1.7".as_slice())
                .content_type("Application/PDF; charset=binary")
                .filename("../../relatório\u{202E}fdp.exe.pdf"),
        )
        .await
        .unwrap();
    assert!(pending.key().ends_with(".pdf"), "{}", pending.key());
    assert_eq!(pending.content_type(), "application/pdf");
    assert_eq!(pending.filename(), Some("relatóriofdp.exe.pdf"));
    // The SHA-256 of `%PDF-1.7`.
    use sha2::Digest;
    let expected: String = sha2::Sha256::digest(b"%PDF-1.7")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(pending.sha256(), Some(expected.as_str()));
    pending.discard().await.unwrap();
}

#[tokio::test]
async fn a_type_without_an_extension_gives_a_key_without_one() {
    let app = boot().await;
    let pending = app
        .state()
        .storage
        .put(Put::new("blobs", b"x".as_slice()))
        .await
        .unwrap();
    assert_eq!(
        pending.key().len(),
        "blobs/".len() + 32,
        "{}",
        pending.key()
    );
    assert_eq!(pending.content_type(), "application/octet-stream");
    pending.discard().await.unwrap();
}

#[tokio::test]
async fn put_on_another_disk_and_by_locator() {
    let app = boot().await;
    let media = app.state().storage.disk("media").unwrap();
    let pending = media
        .put(Put::new("covers", PNG).content_type("image/png"))
        .await
        .unwrap();
    assert_eq!(pending.disk(), "media");
    let file = pending.claim_in(app.db()).await.unwrap();
    assert!(app.state().storage.exists(&file.locator()).await.unwrap());
    assert!(!app.state().storage.exists(file.key()).await.unwrap());
    let object = app.state().storage.get(&file.locator()).await.unwrap();
    assert_eq!(object.bytes(100).await.unwrap().as_ref(), PNG);
    assert_eq!(app.storage().files("media").len(), 1);
    assert!(app.storage().files("files").is_empty());
    let error = app.state().storage.disk("nope").unwrap_err();
    assert!(matches!(error, StorageError::UnknownDisk(_)), "{error}");
}

// --- Put::at -----------------------------------------------------------------------------

#[tokio::test]
async fn a_key_is_written_once() {
    let app = boot().await;
    let storage = &app.state().storage;
    let first = storage
        .put(Put::at("reports/2026.csv", b"one".as_slice()))
        .await
        .unwrap();
    assert_eq!(first.content_type(), "text/csv");
    // While the first is pending, its row holds the key.
    let error = storage
        .put(Put::at("reports/2026.csv", b"two".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Exists(_)), "{error}");
    first.claim_in(app.db()).await.unwrap();
    // Claimed, the object holds it.
    let error = storage
        .put(Put::at("reports/2026.csv", b"two".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Exists(_)), "{error}");
    assert_eq!(
        app.storage().bytes("reports/2026.csv").unwrap().as_ref(),
        b"one"
    );
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn put_at_checks_the_type_against_the_extension() {
    let app = boot().await;
    let error = app
        .state()
        .storage
        .put(Put::at("a/b.png", b"x".as_slice()).content_type("text/plain"))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::TypeMismatch(_)), "{error}");
    let error = app
        .state()
        .storage
        .put(Put::at("a/../b.png", b"x".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::InvalidKey { .. }), "{error}");
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn a_key_inside_another_conflicts_and_leaves_no_row() {
    let app = boot().await;
    let storage = &app.state().storage;
    storage
        .put(Put::at("a/b", b"x".as_slice()))
        .await
        .unwrap()
        .claim_in(app.db())
        .await
        .unwrap();
    let error = storage
        .put(Put::at("a/b/c.txt", b"y".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::KeyConflict(_)), "{error}");
    app.storage().assert_no_pending().await;
    app.storage().assert_stored("a/b");
}

// --- limits ------------------------------------------------------------------------------

#[tokio::test]
async fn a_body_past_the_limit_writes_nothing() {
    let app = boot().await;
    let storage = &app.state().storage;
    let error = storage
        .put(Put::new("x", b"0123456789".as_slice()).max_bytes(3))
        .await
        .unwrap_err();
    assert!(
        matches!(error, StorageError::TooLarge { max: 3 }),
        "{error}"
    );
    // A stream is counted as it goes.
    let chunks = futures_util::stream::iter(vec![
        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"01")),
        Ok(axum::body::Bytes::from_static(b"23")),
    ]);
    let error = storage
        .put(Put::new("x", rwfw_core::storage::Body::stream(chunks)).max_bytes(3))
        .await
        .unwrap_err();
    assert!(
        matches!(error, StorageError::TooLarge { max: 3 }),
        "{error}"
    );
    assert!(app.storage().files("files").is_empty());
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn the_default_limit_is_max_file_mb() {
    let app = boot_with(configured().config("storage.max_file_mb", 1)).await;
    let big = vec![7u8; 1024 * 1024 + 1];
    let error = app
        .state()
        .storage
        .put(Put::new("x", big))
        .await
        .unwrap_err();
    assert!(
        matches!(error, StorageError::TooLarge { max: 1_048_576 }),
        "{error}"
    );
}

// --- delete ------------------------------------------------------------------------------

#[tokio::test]
async fn delete_in_needs_a_transaction() {
    let app = boot().await;
    let file = csv(&app, b"x").await.claim_in(app.db()).await.unwrap();
    let error = app
        .state()
        .storage
        .delete_in(app.db(), file.key())
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::NeedsTransaction), "{error}");
    app.storage().assert_stored(file.key());
}

#[tokio::test]
async fn delete_in_deletes_after_the_commit() {
    let app = boot().await;
    let file = csv(&app, b"x").await.claim_in(app.db()).await.unwrap();

    // Rolled back: nothing goes.
    let tx = app.db().begin().await.unwrap();
    app.state()
        .storage
        .delete_in(&tx, &file.locator())
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    app.storage().assert_no_pending().await;
    assert_eq!(app.storage().sweep().await.deleted, 0);
    app.storage().assert_stored(file.key());

    // Committed: the next round deletes it, with no wait.
    let tx = app.db().begin().await.unwrap();
    app.state()
        .storage
        .delete_in(&tx, file.key())
        .await
        .unwrap();
    // Twice in the same transaction is once.
    app.state()
        .storage
        .delete_in(&tx, file.key())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let rows = app.storage().pending().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "delete");
    let swept = app.storage().sweep().await;
    assert_eq!((swept.deleted, swept.missing, swept.failed), (1, 0, 0));
    app.storage().assert_missing(file.key());
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn a_delete_of_what_is_not_there_counts_as_done() {
    let app = boot().await;
    let tx = app.db().begin().await.unwrap();
    app.state()
        .storage
        .delete_in(&tx, "gone/a.txt")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let swept = app.storage().sweep().await;
    assert_eq!((swept.deleted, swept.missing, swept.failed), (0, 1, 0));
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn delete_prefix_in_deletes_everything_under_it() {
    let app = boot().await;
    let storage = &app.state().storage;
    for key in [
        "users/7/a.txt",
        "users/7/b/c.txt",
        "users/70/d.txt",
        "users/8/e.txt",
    ] {
        storage
            .put(Put::at(key, b"x".as_slice()))
            .await
            .unwrap()
            .claim_in(app.db())
            .await
            .unwrap();
    }
    let tx = app.db().begin().await.unwrap();
    let error = storage.delete_prefix_in(&tx, "users/7").await.unwrap_err();
    assert!(matches!(error, StorageError::InvalidKey { .. }), "{error}");
    storage.delete_prefix_in(&tx, "users/7/").await.unwrap();
    tx.commit().await.unwrap();
    let swept = app.storage().sweep().await;
    assert_eq!(swept.deleted, 2);
    let keys: Vec<String> = app
        .storage()
        .files("files")
        .into_iter()
        .map(|file| file.key)
        .collect();
    assert_eq!(keys, ["users/70/d.txt", "users/8/e.txt"]);
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn delete_now_is_for_tools() {
    let app = boot().await;
    let file = csv(&app, b"x").await.claim_in(app.db()).await.unwrap();
    app.state().storage.delete(file.key()).await.unwrap();
    app.state().storage.delete(file.key()).await.unwrap();
    app.storage().assert_missing(file.key());
}

#[tokio::test]
async fn a_failure_keeps_the_row_and_comes_back_in_10_minutes() {
    let app = boot().await;
    let file = csv(&app, b"x").await.claim_in(app.db()).await.unwrap();
    let tx = app.db().begin().await.unwrap();
    app.state()
        .storage
        .delete_in(&tx, file.key())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    app.storage().fail_next(StorageOp::Delete);
    let swept = app.storage().sweep().await;
    assert_eq!((swept.deleted, swept.failed), (0, 1));
    let rows = app.storage().pending().await;
    assert_eq!(rows[0].attempts, 1);
    let error = rows[0].last_error.clone().unwrap();
    assert!(error.contains("503"), "{error}");
    let health = app.get("/health").send().await.json_value();
    assert_eq!(health["storage"]["failing"], 1, "{health}");
    let last = health["storage"]["last_errors"]["files"]["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(last.contains("503"), "{health}");

    // The mark holds the row for 10 minutes.
    app.travel(TimeDelta::minutes(9));
    assert_eq!(app.storage().sweep().await, Swept::default());
    app.storage().assert_stored(file.key());
    app.travel(TimeDelta::minutes(2));
    let swept = app.storage().sweep().await;
    assert_eq!((swept.deleted, swept.failed), (1, 0));
    app.storage().assert_missing(file.key());
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn a_key_with_a_delete_waiting_is_taken() {
    let app = boot().await;
    let tx = app.db().begin().await.unwrap();
    app.state()
        .storage
        .delete_in(&tx, "reports/a.csv")
        .await
        .unwrap();
    if !is_sqlite(&app) {
        // Not committed: the put waits for the row's lock 2 s at most.
        let started = std::time::Instant::now();
        let error = app
            .state()
            .storage
            .put(Put::at("reports/a.csv", b"x".as_slice()))
            .await
            .unwrap_err();
        assert!(matches!(error, StorageError::Exists(_)), "{error}");
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(4), "{waited:?}");
    }
    tx.commit().await.unwrap();
    let error = app
        .state()
        .storage
        .put(Put::at("reports/a.csv", b"x".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Exists(_)), "{error}");
    app.storage().sweep().await;
    app.state()
        .storage
        .put(Put::at("reports/a.csv", b"x".as_slice()))
        .await
        .unwrap()
        .claim_in(app.db())
        .await
        .unwrap();
    app.storage().assert_stored("reports/a.csv");
}

#[tokio::test]
async fn a_key_of_512_bytes_goes_all_the_way() {
    let app = boot().await;
    let key = format!("x/{}/{}", "a".repeat(254), "b".repeat(255));
    assert_eq!(key.len(), 512);
    let storage = &app.state().storage;
    storage
        .put(Put::at(&key, b"x".as_slice()))
        .await
        .unwrap()
        .claim_in(app.db())
        .await
        .unwrap();
    let tx = app.db().begin().await.unwrap();
    storage.delete_in(&tx, &key).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(app.storage().sweep().await.deleted, 1);
    app.storage().assert_missing(&key);
    let error = storage
        .put(Put::at(&format!("{key}c"), b"x".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::InvalidKey { .. }), "{error}");
}

#[tokio::test]
async fn delete_prefix_in_goes_in_batches() {
    let app = boot().await;
    let storage = &app.state().storage;
    for n in 0..1001 {
        storage
            .put(Put::at(&format!("many/{n:04}.txt"), b"x".as_slice()))
            .await
            .unwrap()
            .claim_in(app.db())
            .await
            .unwrap();
    }
    let tx = app.db().begin().await.unwrap();
    storage.delete_prefix_in(&tx, "many/").await.unwrap();
    tx.commit().await.unwrap();
    // A batch of 1000, the cursor, then the last one, in the same round.
    let swept = app.storage().sweep().await;
    assert_eq!((swept.deleted, swept.failed), (1001, 0));
    assert!(app.storage().files("files").is_empty());
    app.storage().assert_no_pending().await;
}

#[tokio::test]
async fn a_row_of_a_disk_gone_from_the_config_waits_for_it() {
    let app = boot().await;
    let db = app.db();
    let text = uuid::Uuid::now_v7().to_string();
    let (table, id) = match db.get_database_backend() {
        DatabaseBackend::Sqlite => (sql!("rwfw_storage_pending"), sql!("{text}")),
        _ => (sql!("public.rwfw_storage_pending"), sql!("{text}::uuid")),
    };
    let now = Sql::time(app.now());
    sql!(
        "INSERT INTO {table} (id, disk, key, kind, tenant_id, created_at, expires_at)
         VALUES ({id}, 'old', 'a.txt', 'delete', '', {now}, {now})"
    )
    .execute(db)
    .await
    .unwrap();
    let swept = app.storage().sweep().await;
    assert_eq!((swept.deleted, swept.failed), (0, 1));
    let rows = app.storage().pending().await;
    assert_eq!(
        rows[0].last_error.as_deref(),
        Some("the disk is not in the config")
    );
    let health = app.get("/health").send().await.json_value();
    assert_eq!(health["storage"]["gone_disks"][0], "old", "{health}");
}

// --- tenants -----------------------------------------------------------------------------

#[tokio::test]
async fn a_tenant_writes_under_its_prefix_and_reads_nothing_else() {
    let app = boot().await;
    let acme = app.state().storage.for_tenant(&Scope::new().tenant("acme"));
    let other = app
        .state()
        .storage
        .for_tenant(&Scope::new().tenant("Other Co"));
    let mine = acme
        .put(Put::new("docs", b"a".as_slice()).content_type("text/plain"))
        .await
        .unwrap()
        .claim_in(app.db())
        .await
        .unwrap();
    assert!(
        mine.key().starts_with("tenants/acme/docs/"),
        "{}",
        mine.key()
    );
    let theirs = other
        .put(Put::at("docs/x.txt", b"b".as_slice()))
        .await
        .unwrap()
        .claim_in(app.db())
        .await
        .unwrap();
    assert!(theirs.key().starts_with("tenants/h."), "{}", theirs.key());
    assert!(theirs.key().ends_with("/docs/x.txt"), "{}", theirs.key());

    assert!(acme.exists(mine.key()).await.unwrap());
    let error = acme.get(theirs.key()).await.unwrap_err();
    assert!(matches!(error, StorageError::OtherTenant(_)), "{error}");
    assert_eq!(error.status(), axum::http::StatusCode::NOT_FOUND);
    let listing = acme.list("docs/", None).await.unwrap();
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].key, mine.key());

    // A prefix of the tenant is under its own.
    let tx = app.db().begin().await.unwrap();
    other.delete_prefix_in(&tx, "docs/").await.unwrap();
    tx.commit().await.unwrap();
    let rows = app.storage().pending().await;
    assert!(rows[0].key.starts_with("tenants/h."), "{rows:?}");
    assert!(rows[0].key.ends_with("/docs/"), "{rows:?}");
    app.storage().sweep().await;
    app.storage().assert_missing(theirs.key());
    app.storage().assert_stored(mine.key());

    // A tenant's data goes whole.
    let tx = app.db().begin().await.unwrap();
    acme.delete_all_in(&tx).await.unwrap();
    tx.commit().await.unwrap();
    let rows = app.storage().pending().await;
    assert_eq!(rows[0].kind, "delete_prefix");
    assert_eq!(rows[0].key, "tenants/acme/");
    assert_eq!(rows[0].tenant, "acme");
    app.storage().sweep().await;
    app.storage().assert_missing(mine.key());
    app.storage().assert_no_pending().await;
}

// --- the database ------------------------------------------------------------------------

#[tokio::test]
async fn on_sqlite_a_put_inside_a_transaction_is_busy() {
    let app = boot().await;
    if !is_sqlite(&app) {
        return;
    }
    // The app's own pool, of one connection: a handler's `db.begin()`.
    let tx = app.state().db.begin().await.unwrap();
    let started = std::time::Instant::now();
    let error = app
        .state()
        .storage
        .put(Put::new("x", b"x".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Busy), "{error}");
    assert!(started.elapsed() < Duration::from_secs(3));
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn on_postgres_a_claim_not_committed_is_skipped_by_the_maintenance() {
    let app = boot().await;
    if is_sqlite(&app) {
        return;
    }
    let pending = csv(&app, b"x").await;
    let key = pending.key().to_string();
    let tx = app.db().begin().await.unwrap();
    let file = pending.claim_in(&tx).await.unwrap();
    // The row is past its time, but locked by the claim.
    app.travel(TimeDelta::hours(25));
    assert_eq!(app.storage().sweep().await.deleted, 0);
    tx.commit().await.unwrap();
    app.storage().assert_stored(file.key());
    assert_eq!(app.storage().sweep().await.deleted, 0);
    app.storage().assert_stored(&key);
}

#[tokio::test]
async fn on_postgres_put_does_not_take_a_connection_of_the_app() {
    let app = boot().await;
    if is_sqlite(&app) {
        return;
    }
    // A handler's transaction is open; the put goes through the services' pool.
    let tx = app.db().begin().await.unwrap();
    let pending = csv(&app, b"x").await;
    pending.claim_in(&tx).await.unwrap();
    tx.commit().await.unwrap();
    app.storage().assert_no_pending().await;
}

// --- health ------------------------------------------------------------------------------

#[tokio::test]
async fn health_shows_the_disks_and_the_rows_that_wait() {
    let app = boot().await;
    let pending = csv(&app, b"x").await;
    let key = pending.key().to_string();
    std::mem::forget(pending);
    app.travel(TimeDelta::hours(25));
    let health = app.get("/health").send().await.json_value();
    let storage = &health["storage"];
    assert_eq!(storage["table"], true, "{health}");
    assert_eq!(storage["disks"]["files"]["driver"], "memory");
    assert_eq!(storage["disks"]["media"]["driver"], "memory");
    assert_eq!(storage["expired"], 1, "{health}");
    assert_eq!(storage["oldest_secs"], 3600, "{health}");
    assert_eq!(storage["failing"], 0);
    app.storage().sweep().await;
    app.storage().assert_missing(&key);
    let health = app.get("/health").send().await.json_value();
    assert_eq!(health["storage"]["expired"], 0, "{health}");
}

// --- the worker --------------------------------------------------------------------------

#[tokio::test]
async fn the_worker_starts_for_the_storage_with_no_job() {
    let app = boot().await;
    let handle = rwfw_core::jobs::Worker::start(app.state().clone())
        .await
        .unwrap();
    assert!(!handle.is_off());
    handle.shutdown(Duration::from_secs(1)).await;

    let off = boot_with(TestApp::builder()).await;
    let handle = rwfw_core::jobs::Worker::start(off.state().clone())
        .await
        .unwrap();
    assert!(handle.is_off());
}

// --- serving -----------------------------------------------------------------------------

/// The start of a PNG, and a few bytes.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRpixels";

async fn stored(app: &TestApp, key: &str, body: &'static [u8]) -> String {
    app.state()
        .storage
        .put(Put::at(key, body))
        .await
        .unwrap()
        .claim_in(app.db())
        .await
        .unwrap()
        .locator()
}

#[tokio::test]
async fn a_local_url_serves_the_file_with_its_headers() {
    let app = boot().await;
    let png = stored(&app, "img/a.png", PNG).await;
    let url = app.state().storage.url(&png, Serve::inline()).unwrap();
    assert!(
        url.starts_with("/__rwfw/storage/files/img/a.png?x="),
        "{url}"
    );
    assert!(url.contains("&d=i&s="), "{url}");
    let response = app.get(&url).send().await;
    assert_eq!(response.status(), 200, "{}", response.text());
    assert_eq!(response.bytes().as_ref(), PNG);
    assert_eq!(response.header("content-type"), Some("image/png"));
    assert_eq!(response.header("content-disposition"), Some("inline"));
    assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(
        response.header("content-security-policy"),
        Some("default-src 'none'; sandbox")
    );
    assert_eq!(
        response.header("cache-control"),
        Some("private, max-age=3600")
    );
    assert_eq!(response.header("accept-ranges"), Some("bytes"));
    assert_eq!(
        response.header("content-length"),
        Some(PNG.len().to_string().as_str())
    );
    assert!(
        response
            .header("etag")
            .is_some_and(|etag| etag.starts_with('"'))
    );
    assert!(response.header("last-modified").is_some());
    assert!(response.headers().get("set-cookie").is_none());
}

#[tokio::test]
async fn the_url_is_the_same_for_half_its_time_and_then_expires() {
    let app = boot().await;
    let png = stored(&app, "img/a.png", PNG).await;
    let storage = &app.state().storage;
    let first = storage.url(&png, Serve::inline()).unwrap();
    app.travel(TimeDelta::minutes(29));
    assert_eq!(storage.url(&png, Serve::inline()).unwrap(), first);
    app.travel(TimeDelta::minutes(1));
    let second = storage.url(&png, Serve::inline()).unwrap();
    assert_ne!(second, first);
    // The first is good until its hour.
    let response = app.get(&first).send().await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.header("cache-control"),
        Some("private, max-age=1800")
    );
    app.travel(TimeDelta::minutes(30));
    let response = app.get(&first).send().await;
    assert_eq!(response.status(), 410);
    assert_eq!(response.text(), "the link expired; reload the page");
    assert_eq!(app.get(&second).send().await.status(), 200);
    // `.minutes(W)` in place of `url_minutes`.
    let short = storage.url(&png, Serve::inline().minutes(10)).unwrap();
    app.travel(TimeDelta::minutes(10));
    assert_eq!(app.get(&short).send().await.status(), 410);
}

#[tokio::test]
async fn a_tampered_url_is_not_found() {
    let app = boot().await;
    let png = stored(&app, "img/a.png", PNG).await;
    stored(&app, "img/b.png", PNG).await;
    let url = app.state().storage.url(&png, Serve::default()).unwrap();
    assert_eq!(app.get(&url).send().await.status(), 200);
    let tampered = [
        url.replace("img/a.png", "img/b.png"),
        url.replace("&d=a", "&d=i"),
        url.replace("/files/", "/media/"),
        format!("{url}A"),
        url.split("&s=").next().unwrap().to_string(),
        url.replace("?x=", "?x=9"),
        format!("{url}&n=x.png"),
    ];
    for url in tampered {
        assert_eq!(app.get(&url).send().await.status(), 404, "{url}");
    }
    assert_eq!(
        app.get("/__rwfw/storage/files/img/a.png")
            .send()
            .await
            .status(),
        404
    );
}

#[tokio::test]
async fn head_range_and_not_modified() {
    let app = boot().await;
    let csv_key = stored(&app, "data/a.csv", b"0123456789").await;
    let url = app.state().storage.url(&csv_key, Serve::default()).unwrap();

    let head = app.request(axum::http::Method::HEAD, &url).send().await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.header("content-length"), Some("10"));
    assert!(head.bytes().is_empty());

    let part = app.get(&url).header("range", "bytes=2-5").send().await;
    assert_eq!(part.status(), 206);
    assert_eq!(part.header("content-range"), Some("bytes 2-5/10"));
    assert_eq!(part.header("content-length"), Some("4"));
    assert_eq!(part.bytes().as_ref(), b"2345");
    let tail = app.get(&url).header("range", "bytes=-3").send().await;
    assert_eq!(
        (tail.status().as_u16(), tail.bytes().as_ref()),
        (206, b"789".as_slice())
    );
    let from = app.get(&url).header("range", "bytes=7-").send().await;
    assert_eq!(from.bytes().as_ref(), b"789");
    // Several ranges, or an If-Range, get the whole.
    let several = app.get(&url).header("range", "bytes=0-1,4-5").send().await;
    assert_eq!(
        (several.status().as_u16(), several.bytes().len()),
        (200, 10)
    );
    let if_range = app
        .get(&url)
        .header("range", "bytes=0-1")
        .header("if-range", "\"x\"")
        .send()
        .await;
    assert_eq!(if_range.status(), 200);

    let etag = part.header("etag").unwrap().to_string();
    let cached = app.get(&url).header("if-none-match", &etag).send().await;
    assert_eq!(cached.status(), 304);
    assert!(cached.bytes().is_empty());
    let other = app
        .get(&url)
        .header("if-none-match", "\"other\"")
        .send()
        .await;
    assert_eq!(other.status(), 200);
}

#[tokio::test]
async fn the_headers_follow_the_type() {
    let app = boot().await;
    let storage = &app.state().storage;
    let svg = stored(&app, "x/a.svg", b"<svg onload=alert(1)/>").await;
    let html = stored(&app, "x/a.html", b"<script>alert(1)</script>").await;
    let csv_key = stored(&app, "x/a.csv", b"a,b").await;
    let xpi = stored(&app, "x/a.xpi", b"PK").await;
    let pdf = stored(&app, "x/a.pdf", b"%PDF-1.7").await;

    // The binary types are downloads, whatever the Serve.
    for key in [&svg, &html] {
        for serve in [Serve::inline(), Serve::trusted(), Serve::default()] {
            let url = storage.url(key, serve).unwrap();
            let response = app.get(&url).send().await;
            assert_eq!(
                response.header("content-type"),
                Some("application/octet-stream"),
                "{key}"
            );
            assert_eq!(response.header("content-disposition"), Some("attachment"));
        }
    }
    // The rest is a download with its type, unless trusted.
    let response = app
        .get(&storage.url(&csv_key, Serve::inline()).unwrap())
        .send()
        .await;
    assert_eq!(response.header("content-type"), Some("text/csv"));
    assert_eq!(response.header("content-disposition"), Some("attachment"));
    let response = app
        .get(&storage.url(&xpi, Serve::trusted()).unwrap())
        .send()
        .await;
    assert_eq!(
        response.header("content-type"),
        Some("application/x-xpinstall")
    );
    assert_eq!(response.header("content-disposition"), None);
    let response = app
        .get(&storage.url(&pdf, Serve::trusted()).unwrap())
        .send()
        .await;
    assert_eq!(response.header("content-disposition"), Some("inline"));
    // A name with an accent, quotes and a direction mark.
    let url = storage
        .url(&pdf, Serve::attachment("relatório \"final\"\u{202E}.pdf"))
        .unwrap();
    assert!(url.contains("&n=relat%C3%B3rio%20final.pdf&"), "{url}");
    let response = app.get(&url).send().await;
    assert_eq!(
        response.header("content-disposition"),
        Some(
            "attachment; filename=\"relat_rio final.pdf\"; filename*=UTF-8''relat%C3%B3rio%20final.pdf"
        )
    );
}

#[tokio::test]
async fn respond_serves_through_the_app() {
    let app = boot().await;
    let csv_key = stored(&app, "data/a.csv", b"0123456789").await;
    let storage = &app.state().storage;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("range", "bytes=0-2".parse().unwrap());
    let response = storage
        .respond(&csv_key, Serve::default(), &headers)
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.headers()["cache-control"], "private, no-cache");
    let body = axum::body::to_bytes(response.into_body(), 100)
        .await
        .unwrap();
    assert_eq!(body.as_ref(), b"012");
    let response = storage
        .respond(
            &csv_key,
            Serve::default().cache_public(Duration::from_secs(300)),
            &axum::http::HeaderMap::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "public, max-age=300");
    let error = storage
        .respond(
            "data/nope.csv",
            Serve::default(),
            &axum::http::HeaderMap::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::NotFound(_)), "{error}");
}

#[tokio::test]
async fn absolute_public_and_tenant_urls() {
    let app = boot().await;
    let storage = &app.state().storage;
    let csv_key = stored(&app, "data/a.csv", b"x").await;
    let url = storage.url(&csv_key, Serve::default().absolute()).unwrap();
    assert!(
        url.starts_with("https://shop.example.com/__rwfw/storage/files/data/a.csv?"),
        "{url}"
    );
    let error = storage.public_url(&csv_key).unwrap_err();
    assert!(matches!(error, StorageError::NotPublic(_)), "{error}");
    let acme = storage.for_tenant(&Scope::new().tenant("acme"));
    let error = acme.url(&csv_key, Serve::default()).unwrap_err();
    assert!(matches!(error, StorageError::OtherTenant(_)), "{error}");

    let no_url = boot_with(TestApp::builder().config("storage.disks.files.driver", "memory")).await;
    let key = stored(&no_url, "data/a.csv", b"x").await;
    let error = no_url
        .state()
        .storage
        .url(&key, Serve::default().absolute())
        .unwrap_err();
    assert!(matches!(error, StorageError::NoAppUrl), "{error}");
}

#[tokio::test]
async fn without_the_section_there_is_no_route() {
    let app = boot_with(TestApp::builder()).await;
    let response = app
        .get("/__rwfw/storage/files/a.png?x=1&d=a&s=x")
        .send()
        .await;
    assert_eq!(response.status(), 404);
}

#[tokio::test]
async fn the_bytes_of_an_inline_type_are_checked() {
    let app = boot().await;
    let storage = &app.state().storage;
    let error = storage
        .put(Put::new("img", b"<html><script>".as_slice()).content_type("image/png"))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::TypeMismatch(_)), "{error}");
    let error = storage
        .put(Put::at("img/b.png", b"".as_slice()))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Empty), "{error}");
    assert!(app.storage().files("files").is_empty());
    app.storage().assert_no_pending().await;
    // Another type goes as it came.
    storage
        .put(Put::at("x/a.csv", b"".as_slice()))
        .await
        .unwrap()
        .discard()
        .await
        .unwrap();
}

// --- direct upload -----------------------------------------------------------------------

fn png_request() -> TicketRequest {
    TicketRequest {
        filename: "capa.png".to_string(),
        content_type: "image/png".to_string(),
        byte_size: PNG.len() as u64,
    }
}

async fn ticket(app: &TestApp, scope: &Scope, request: &TicketRequest) -> UploadTicket {
    app.state()
        .storage
        .direct_upload(
            scope,
            DirectUpload::new("covers", request).content_types(["image/*", "text/csv"]),
        )
        .await
        .unwrap()
}

/// The key a local ticket's URL writes.
fn key_of(ticket: &UploadTicket) -> String {
    let path = ticket.url.split('?').next().unwrap();
    path.strip_prefix("/__rwfw/storage/files/")
        .unwrap()
        .to_string()
}

/// A `PUT` to a ticket's URL with `body`, its `Content-Length` and its `Content-Type`.
async fn put_to(app: &TestApp, url: &str, body: &'static [u8], content_type: &str) -> u16 {
    app.put(url)
        .without_csrf()
        .body(body, content_type)
        .header("content-length", &body.len().to_string())
        .send()
        .await
        .status()
        .as_u16()
}

#[tokio::test]
async fn a_ticket_sent_and_confirmed_is_the_apps() {
    let app = boot().await;
    let scope = Scope::new().user("7");
    let ticket = ticket(&app, &scope, &png_request()).await;
    assert_eq!(ticket.method, "PUT");
    assert!(
        ticket.url.starts_with("/__rwfw/storage/files/covers/"),
        "{}",
        ticket.url
    );
    assert_eq!(
        ticket.headers,
        std::collections::BTreeMap::from([("content-type".to_string(), "image/png".to_string())])
    );
    assert_eq!(ticket.expires_at, start() + TimeDelta::minutes(15));
    let key = key_of(&ticket);
    assert!(key.ends_with(".png"), "{key}");
    let rows = app.storage().pending().await;
    assert_eq!(
        (rows[0].kind, rows[0].key.as_str()),
        ("ticket", key.as_str())
    );

    app.storage().upload(&ticket, PNG).await;
    assert_eq!(app.storage().bytes(&key).unwrap().as_ref(), PNG);
    let storage = &app.state().storage;
    let pending = storage.confirm(&scope, &ticket.token).await.unwrap();
    assert_eq!(pending.key(), key);
    assert_eq!(pending.size(), PNG.len() as u64);
    assert_eq!(pending.content_type(), "image/png");
    assert_eq!(pending.filename(), Some("capa.png"));
    assert_eq!(pending.sha256(), None);
    // Dropped without a claim (the form failed): the upload stays, for the form sent again.
    drop(pending);
    tokio::time::sleep(Duration::from_millis(50)).await;
    app.storage().assert_stored(&key);
    let pending = storage.confirm(&scope, &ticket.token).await.unwrap();
    let tx = app.db().begin().await.unwrap();
    let file = pending.claim_in(&tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(file.locator(), format!("files:{key}"));
    app.storage().assert_no_pending().await;
    // Claimed once; the URL writes nothing more.
    assert!(matches!(
        storage.confirm(&scope, &ticket.token).await,
        Err(StorageError::NotPending)
    ));
    assert_eq!(put_to(&app, &ticket.url, PNG, "image/png").await, 410);
}

#[tokio::test]
async fn a_ticket_is_checked_before_it_is_given() {
    let app = boot_with(configured().config("storage.open_tickets_per_user", 2)).await;
    let storage = &app.state().storage;
    let scope = Scope::new().user("7");
    let ask = |filename: &str, content_type: &str, size: u64| TicketRequest {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        byte_size: size,
    };
    let upload = |request: &TicketRequest| {
        DirectUpload::new("covers", request)
            .max_bytes(100)
            .content_types(["image/*", "text/csv"])
    };
    let refused = async |request: TicketRequest| {
        storage
            .direct_upload(&scope, upload(&request))
            .await
            .unwrap_err()
    };
    assert!(matches!(
        refused(ask("a.png", "image/png", 0)).await,
        StorageError::Empty
    ));
    assert!(matches!(
        refused(ask("a.png", "image/png", 101)).await,
        StorageError::TooLarge { max: 100 }
    ));
    assert!(matches!(
        refused(ask("a.gif", "application/pdf", 10)).await,
        StorageError::TypeNotAllowed(mime) if mime == "application/pdf"
    ));
    // `image/*` does not cover SVG.
    assert!(matches!(
        refused(ask("a.svg", "image/svg+xml", 10)).await,
        StorageError::TypeNotAllowed(_)
    ));
    assert!(matches!(
        storage
            .direct_upload(
                &scope,
                DirectUpload::new("../x", &ask("a.png", "image/png", 10))
            )
            .await,
        Err(StorageError::InvalidKey { .. })
    ));
    // No type from the browser: the one of the extension.
    let csv = storage
        .direct_upload(&scope, upload(&ask("dados.CSV", "", 10)))
        .await
        .unwrap();
    assert_eq!(csv.headers["content-type"], "text/csv");
    assert!(key_of(&csv).ends_with(".csv"));
    // Two tickets open is the most for a user; another user, or none, still gets one.
    storage
        .direct_upload(&scope, upload(&ask("b.png", "image/png", 10)))
        .await
        .unwrap();
    assert!(matches!(
        refused(ask("c.png", "image/png", 10)).await,
        StorageError::TooManyTickets
    ));
    storage
        .direct_upload(
            &Scope::new().user("8"),
            upload(&ask("c.png", "image/png", 10)),
        )
        .await
        .unwrap();
    storage
        .direct_upload(&Scope::new(), upload(&ask("c.png", "image/png", 10)))
        .await
        .unwrap();
    // Expired rows do not count.
    app.travel(TimeDelta::hours(25));
    storage
        .direct_upload(&scope, upload(&ask("d.png", "image/png", 10)))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_put_route_checks_the_url_the_headers_and_the_row() {
    let app = boot().await;
    let scope = Scope::new().user("7");
    let ticket = ticket(&app, &scope, &png_request()).await;
    let url = ticket.url.as_str();
    // Another signature, or another size in the URL.
    let forged = format!("{}A", url);
    assert_eq!(put_to(&app, &forged, PNG, "image/png").await, 404);
    let resized = url.replace(&format!("l={}", PNG.len()), "l=5");
    assert_eq!(put_to(&app, &resized, &PNG[..5], "image/png").await, 404);
    // The headers must be the ticket's.
    let response = app
        .put(url)
        .without_csrf()
        .body(PNG, "image/png")
        .send()
        .await;
    assert_eq!(response.status(), 411);
    assert_eq!(put_to(&app, url, PNG, "image/jpeg").await, 400);
    assert_eq!(put_to(&app, url, &PNG[..5], "image/png").await, 400);
    // A body shorter than its Content-Length writes nothing.
    let response = app
        .put(url)
        .without_csrf()
        .body(&PNG[..5], "image/png")
        .header("content-length", &PNG.len().to_string())
        .send()
        .await;
    assert_eq!(response.status(), 400);
    assert_eq!(
        response.json::<serde_json::Value>()["errors"]["file"][0],
        "the file does not match its upload ticket"
    );
    assert!(app.storage().bytes(&key_of(&ticket)).is_none());
    // Once.
    assert_eq!(put_to(&app, url, PNG, "image/png").await, 201);
    assert_eq!(put_to(&app, url, PNG, "image/png").await, 409);
    // Past the URL's time.
    let late = self::ticket(&app, &scope, &png_request()).await;
    app.travel(TimeDelta::minutes(15));
    assert_eq!(put_to(&app, &late.url, PNG, "image/png").await, 410);
    // A row gone (discarded by the maintenance, or claimed) refuses a URL still good.
    let gone = self::ticket(&app, &scope, &png_request()).await;
    let backend = app.db().get_database_backend();
    let table = if backend == DatabaseBackend::Sqlite {
        "rwfw_storage_pending"
    } else {
        "public.rwfw_storage_pending"
    };
    let key = key_of(&gone);
    app.db()
        .execute_unprepared(&format!("DELETE FROM {table} WHERE key = '{key}'"))
        .await
        .unwrap();
    assert_eq!(put_to(&app, &gone.url, PNG, "image/png").await, 410);
}

#[tokio::test]
async fn confirm_checks_the_token_the_user_and_the_bytes() {
    let app = boot().await;
    let storage = &app.state().storage;
    let scope = Scope::new().tenant("acme").user("7");
    let ticket = ticket(&app, &scope, &png_request()).await;
    let invalid =
        |result: Result<Pending, StorageError>| matches!(result, Err(StorageError::InvalidTicket));
    assert!(invalid(storage.confirm(&scope, "garbage").await));
    let (id, _) = ticket.token.split_once('.').unwrap();
    assert!(invalid(
        storage.confirm(&scope, &format!("{id}.AAAA")).await
    ));
    // Not sent yet.
    assert!(matches!(
        storage.confirm(&scope, &ticket.token).await,
        Err(StorageError::UploadMissing)
    ));
    // Another user, or another tenant, of the same token.
    let other = Scope::new().tenant("acme").user("8");
    assert!(invalid(storage.confirm(&other, &ticket.token).await));
    let elsewhere = Scope::new().tenant("other").user("7");
    assert!(invalid(storage.confirm(&elsewhere, &ticket.token).await));
    // Bytes that are not a PNG: deleted, and the row stays for another try.
    let fake: &'static [u8] = b"0123456789012345678901";
    assert_eq!(fake.len(), PNG.len());
    assert_eq!(put_to(&app, &ticket.url, fake, "image/png").await, 201);
    assert!(matches!(
        storage.confirm(&scope, &ticket.token).await,
        Err(StorageError::TypeMismatch(_))
    ));
    let key = key_of(&ticket);
    assert!(app.storage().bytes(&key).is_none());
    app.storage().upload(&ticket, PNG).await;
    let _kept = storage.confirm(&scope, &ticket.token).await.unwrap();
    // Expired: the maintenance's.
    app.travel(TimeDelta::hours(25));
    assert!(matches!(
        storage.confirm(&scope, &ticket.token).await,
        Err(StorageError::NotPending)
    ));
    assert_eq!(app.storage().sweep().await.deleted, 1);
    assert!(app.storage().bytes(&key).is_none());
}

#[tokio::test]
async fn a_tenant_ticket_writes_under_its_prefix() {
    let app = boot().await;
    let scope = Scope::new().tenant("acme").user("7");
    let acme = app.state().storage.for_tenant(&scope);
    let ticket = acme
        .direct_upload(&scope, DirectUpload::new("covers", &png_request()))
        .await
        .unwrap();
    let key = key_of(&ticket);
    assert!(key.starts_with("tenants/acme/covers/"), "{key}");
    app.storage().upload(&ticket, PNG).await;
    // Another tenant's storage does not confirm it, even with the right scope.
    let other = app
        .state()
        .storage
        .for_tenant(&Scope::new().tenant("other"));
    assert!(matches!(
        other.confirm(&scope, &ticket.token).await,
        Err(StorageError::OtherTenant(_))
    ));
    assert_eq!(
        acme.confirm(&scope, &ticket.token).await.unwrap().key(),
        key
    );
}

/// Under the harness the S3 disks are `memory`, but the CSP and the refusal follow the config.
#[cfg(feature = "s3")]
#[tokio::test]
async fn an_s3_disk_with_direct_upload_joins_the_connect_src() {
    let app = boot_with(
        configured()
            .config(
                "security.content_security_policy",
                "default-src 'self'; img-src 'self' data:",
            )
            .config("storage.disks.media.driver", "s3")
            .config("storage.disks.media.bucket", "media")
            .config("storage.disks.media.region", "us-east-1")
            .config("storage.disks.media.direct_upload", true)
            .config("storage.disks.archive.driver", "s3")
            .config("storage.disks.archive.bucket", "archive")
            .config("storage.disks.archive.region", "us-east-1"),
    )
    .await;
    let response = app.get("/nowhere").send().await;
    assert_eq!(
        response.header("content-security-policy"),
        Some(
            "default-src 'self'; img-src 'self' data:; connect-src 'self' \
             https://media.s3.us-east-1.amazonaws.com"
        )
    );
    let scope = Scope::new().user("7");
    let archive = app.state().storage.disk("archive").unwrap();
    assert!(matches!(
        archive
            .direct_upload(&scope, DirectUpload::new("x", &png_request()))
            .await,
        Err(StorageError::DirectUploadOff(disk)) if disk == "archive"
    ));
    // The media disk takes the ticket, through the framework's route in the tests.
    let media = app.state().storage.disk("media").unwrap();
    let ticket = media
        .direct_upload(&scope, DirectUpload::new("x", &png_request()))
        .await
        .unwrap();
    assert!(
        ticket.url.starts_with("/__rwfw/storage/media/x/"),
        "{}",
        ticket.url
    );
    app.storage().upload(&ticket, PNG).await;
    assert_eq!(
        media.confirm(&scope, &ticket.token).await.unwrap().size(),
        PNG.len() as u64
    );
}
