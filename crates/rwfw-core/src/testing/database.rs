//! One database per test.
//!
//! - **Postgres:** a template database, migrated once per process, is cloned for each test
//!   with `CREATE DATABASE … TEMPLATE`, and the clone is dropped when the test app goes.
//! - **SQLite:** a template file, migrated once per process in the temp dir, is copied for
//!   each test, and the copy is deleted when the test app goes.
//!
//! The database the URL names is never written: the harness only creates and drops
//! `<db>_tpl_…` and `<db>_t_…`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;

use crate::config::AppConfig;
use crate::migration::MigrationReport;
use crate::sql::sql;

/// Variable naming the server tests use, over the config files.
pub const TEST_DATABASE_URL: &str = "RWFW_TEST_DATABASE_URL";
/// Set to `1` to keep each test's database and print its name.
pub const KEEP_DATABASE: &str = "RWFW_TEST_KEEP_DB";

/// Clones and copies older than this, left by a test that was killed, are swept.
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// A template no test process used for this long is dropped.
const TEMPLATE_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The start of the note on a Postgres template; the Unix time of its last use follows.
const USED_NOTE: &str = "rwfw test template, used at ";

/// Templates this process has migrated, by name.
static TEMPLATES: LazyLock<Mutex<HashMap<String, Arc<OnceCell<()>>>>> =
    LazyLock::new(Mutex::default);
/// Leftovers are swept once per process and server.
static SWEPT: LazyLock<Mutex<std::collections::HashSet<String>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Where the test databases live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Server {
    /// A Postgres server; the URL is the one configured.
    Postgres(String),
    Sqlite,
}

/// The server, in order: `RWFW_TEST_DATABASE_URL`, then the `database.url` of
/// `config/default` and `config/test`, then SQLite.
pub(crate) fn server(config: &AppConfig) -> anyhow::Result<Server> {
    let from_env = std::env::var(TEST_DATABASE_URL).ok();
    let from_config = config.database().ok().map(|database| database.url);
    server_from(from_env, from_config)
}

/// `RWFW_TEST_DATABASE_URL`, then the configuration's `database.url`, then SQLite. A blank
/// value counts as absent.
fn server_from(from_env: Option<String>, from_config: Option<String>) -> anyhow::Result<Server> {
    let present = |url: Option<String>| url.filter(|url| !url.trim().is_empty());
    let Some(url) = present(from_env).or_else(|| present(from_config)) else {
        return sqlite_server();
    };
    let url = url.trim().to_string();
    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        if !cfg!(feature = "postgres") {
            anyhow::bail!(
                "the test database is Postgres ({}), but rwfw-core was built without the \
                 `postgres` feature",
                redact(&url)
            );
        }
        return Ok(Server::Postgres(url));
    }
    if url.starts_with("mysql://") {
        anyhow::bail!("the test harness supports Postgres and SQLite, not MySQL");
    }
    sqlite_server()
}

fn sqlite_server() -> anyhow::Result<Server> {
    if !cfg!(feature = "sqlite") {
        anyhow::bail!(
            "no Postgres URL for tests (set RWFW_TEST_DATABASE_URL or database.url in \
             config/test.yaml), and rwfw-core was built without the `sqlite` feature"
        );
    }
    Ok(Server::Sqlite)
}

/// A test's own database. Dropping it drops the database, unless `RWFW_TEST_KEEP_DB` is set.
pub(crate) struct TestDatabase {
    /// The URL the app connects to.
    pub url: String,
    kind: Kind,
}

enum Kind {
    Postgres { admin: Admin, name: String },
    Sqlite { path: PathBuf },
}

impl TestDatabase {
    /// A fresh database for one test, migrated by `migrate`. `key` names the migrations (the
    /// type of the fn), so two sets of migrations get two templates.
    pub async fn create<M>(server: &Server, key: &str, migrate: M) -> anyhow::Result<Self>
    where
        M: AsyncFn(&str) -> anyhow::Result<MigrationReport>,
    {
        match server {
            Server::Postgres(url) => postgres::create(url, key, migrate).await,
            Server::Sqlite => sqlite::create(key, migrate).await,
        }
    }

    /// What `RWFW_TEST_KEEP_DB` prints.
    fn describe(&self) -> String {
        match &self.kind {
            Kind::Postgres { name, .. } => format!("Postgres database {name}"),
            Kind::Sqlite { path } => format!("SQLite file {}", path.display()),
        }
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        if keep_databases() {
            if let Kind::Sqlite { path } = &self.kind {
                sqlite::mark_kept(path);
            }
            eprintln!("rwfw test: kept the {}", self.describe());
            return;
        }
        match &self.kind {
            Kind::Sqlite { path } => sqlite::remove(path),
            Kind::Postgres { admin, name } => {
                // Drop runs inside the test's runtime, maybe while it unwinds a panic: the
                // statement runs on a thread of its own, with a runtime of its own.
                let admin = admin.clone();
                let database = name.clone();
                let done = std::thread::spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    runtime.block_on(postgres::drop_database(&admin, &database))
                })
                .join();
                match done {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        eprintln!("rwfw test: could not drop the database {name}: {error:#}")
                    }
                    Err(_) => eprintln!("rwfw test: dropping the database {name} panicked"),
                }
            }
        }
    }
}

fn keep_databases() -> bool {
    std::env::var(KEEP_DATABASE)
        .map(|value| {
            let value = value.trim();
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        })
        .unwrap_or(false)
}

/// Forget that this process checked the template of the migrations `key`, as a new process
/// would: the next test that uses them checks it again.
/// The key of a template: the app's migrations, named by the type of its `run_migrations`, and
/// the folder of the package under test. Two checkouts of one app (git worktrees) may hold
/// different migrations and test on one server at once, so each gets a template of its own.
pub(crate) fn template_key(migrations: &str, dir: &Path) -> String {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    format!("{migrations}\n{}", dir.display())
}

pub(crate) fn forget_template(key: &str) {
    let hash = short_hash(key);
    TEMPLATES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|name, _| {
            !name.ends_with(&format!("_tpl_{hash}")) && !name.ends_with(&format!("tpl_{hash}.db"))
        });
}

/// The template this process migrated for `name`, or the cell to migrate it in.
fn template_cell(name: &str) -> Arc<OnceCell<()>> {
    TEMPLATES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(name.to_string())
        .or_default()
        .clone()
}

/// First time this process sees `server`: true once.
fn first_sweep(server: &str) -> bool {
    SWEPT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(server.to_string())
}

/// Eight hex digits of the SHA-256 of `value`.
fn short_hash(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// The URL without its password, for messages.
fn redact(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let Some((credentials, host)) = rest.split_once('@') else {
        return url.to_string();
    };
    match credentials.split_once(':') {
        Some((user, _)) => format!("{scheme}://{user}:***@{host}"),
        None => url.to_string(),
    }
}

/// The ledger rows a report has, to tell a template that has migrations the code no longer has.
fn report_keys(report: &MigrationReport) -> std::collections::HashSet<(String, String)> {
    report
        .applied
        .iter()
        .chain(&report.skipped)
        .map(|record| (record.module.clone(), record.version.clone()))
        .collect()
}

/// The migrations in the ledger of a Postgres template.
async fn ledger_keys(
    db: &DatabaseConnection,
) -> anyhow::Result<std::collections::HashSet<(String, String)>> {
    let ledger: &'static str = crate::migration::MIGRATION_LEDGER_TABLE;
    // A `migrate` that runs no migration leaves no ledger: nothing in it to compare.
    let present = sql!("SELECT to_regclass({ledger}) IS NOT NULL AS present")
        .optional(db)
        .await?
        .map(|row| row.try_get::<bool>("", "present"))
        .transpose()?
        .unwrap_or(false);
    if !present {
        return Ok(Default::default());
    }
    let rows = sql!("SELECT module_name, version FROM {ledger:raw}")
        .all(db)
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok((
                row.try_get::<String>("", "module_name")?,
                row.try_get::<String>("", "version")?,
            ))
        })
        .collect()
}

/// A pool of one connection, for the harness's own statements.
///
/// It gives up after 10 s, which is soon enough to say that the server is down. An error that comes
/// long after that is of a machine that stopped the process to cool down while it connected: the
/// server may be there, so it tries again.
async fn connect_one(url: &str) -> Result<DatabaseConnection, sea_orm::DbErr> {
    const WAIT: Duration = Duration::from_secs(10);
    let mut options = ConnectOptions::new(url.to_string());
    options
        .max_connections(1)
        .min_connections(0)
        .acquire_timeout(WAIT)
        .sqlx_logging(false);
    let mut tries = 0;
    loop {
        let started = Instant::now();
        let connected = Database::connect(options.clone()).await;
        tries += 1;
        let stopped = started.elapsed() > WAIT + Duration::from_secs(2);
        if connected.is_ok() || !stopped || tries == 3 {
            return connected;
        }
    }
}

mod postgres {
    use super::*;

    /// How the harness reaches the server to create and drop databases.
    #[derive(Clone)]
    pub(super) struct Admin {
        /// The configured URL; its database may not exist yet.
        url: String,
    }

    impl Admin {
        /// A connection to the configured database, or to `postgres` when that one does not
        /// exist.
        async fn connect(&self) -> anyhow::Result<DatabaseConnection> {
            match connect_one(&self.url).await {
                Ok(db) => Ok(db),
                Err(error) if crate::jobs::driver::is_database_gone(&error) => {
                    let fallback = with_database(&self.url, "postgres");
                    connect_one(&fallback).await.map_err(|fallback_error| {
                        anyhow::anyhow!(
                            "could not reach the test Postgres at {}: {error}; nor its \
                             `postgres` database: {fallback_error}",
                            redact(&self.url)
                        )
                    })
                }
                Err(error) => Err(anyhow::anyhow!(
                    "could not reach the test Postgres at {}: {error}. Start it (for example \
                     `docker compose -f compose.dev.yaml up -d db`) or point \
                     RWFW_TEST_DATABASE_URL elsewhere",
                    redact(&self.url)
                )),
            }
        }
    }

    pub(super) async fn create<M>(url: &str, key: &str, migrate: M) -> anyhow::Result<TestDatabase>
    where
        M: AsyncFn(&str) -> anyhow::Result<MigrationReport>,
    {
        let admin = Admin {
            url: url.to_string(),
        };
        let base = base_name(url);
        let template = format!("{base}_tpl_{}", short_hash(key));
        let lock = lock_key(&template);

        if first_sweep(url) {
            let db = admin.connect().await?;
            if let Err(error) = sweep(&db, &base).await {
                eprintln!("rwfw test: could not sweep old test databases: {error:#}");
            }
            let _ = db.close().await;
        }

        template_cell(&template)
            .get_or_try_init(|| async {
                let db = admin.connect().await?;
                let migrated = with_lock(&db, lock, async {
                    prepare_template(&db, url, &template, &migrate).await?;
                    // Not fatal: a template this user does not own keeps no note.
                    let _ = mark_used(&db, &template).await;
                    Ok(())
                })
                .await;
                let _ = db.close().await;
                migrated
            })
            .await?;

        let name = format!(
            "{base}_t_{}_{}_{}",
            unix_seconds(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let db = admin.connect().await?;
        let created = with_lock(&db, lock, async {
            // rwfw: raw sql: DDL, which takes no parameter; the names are generated and quoted.
            db.execute_unprepared(&format!(
                "CREATE DATABASE {} TEMPLATE {}",
                quote(&name),
                quote(&template)
            ))
            .await
            .map_err(|error| {
                anyhow::anyhow!("could not create the test database {name}: {error}")
            })?;
            Ok(())
        })
        .await;
        let _ = db.close().await;
        created?;

        Ok(TestDatabase {
            url: with_database(url, &name),
            kind: Kind::Postgres { admin, name },
        })
    }

    /// Make the template current: create it when missing, run the migrations, and start over
    /// when they fail or the template has a migration the code no longer has.
    async fn prepare_template<M>(
        db: &DatabaseConnection,
        url: &str,
        template: &str,
        migrate: &M,
    ) -> anyhow::Result<()>
    where
        M: AsyncFn(&str) -> anyhow::Result<MigrationReport>,
    {
        let template_url = with_database(url, template);
        let exists = database_exists(db, template).await?;
        if !exists {
            create_empty(db, template).await?;
        }

        let current = match migrate(&template_url).await {
            Ok(report) => {
                let ledger = connect_one(&template_url).await?;
                let keys = ledger_keys(&ledger).await;
                let _ = ledger.close().await;
                keys?.is_subset(&report_keys(&report))
            }
            Err(error) if exists => {
                eprintln!(
                    "rwfw test: rebuilding the template {template}, its migrations failed: \
                     {error:#}"
                );
                false
            }
            Err(error) => return Err(error.context("migrating the test template")),
        };

        if !current {
            terminate(db, template).await?;
            drop_database_on(db, template).await?;
            create_empty(db, template).await?;
            migrate(&template_url)
                .await
                .map_err(|error| error.context("migrating the rebuilt test template"))?;
        }
        // The migrations' pool may still hold connections; `CREATE DATABASE … TEMPLATE`
        // refuses a template in use.
        terminate(db, template).await
    }

    async fn database_exists(db: &DatabaseConnection, name: &str) -> anyhow::Result<bool> {
        let row = sql!("SELECT 1 AS one FROM pg_database WHERE datname = {name}")
            .optional(db)
            .await?;
        Ok(row.is_some())
    }

    async fn create_empty(db: &DatabaseConnection, name: &str) -> anyhow::Result<()> {
        // rwfw: raw sql: DDL, which takes no parameter; the name is generated and quoted.
        db.execute_unprepared(&format!("CREATE DATABASE {}", quote(name)))
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "could not create the test database {name}: {error}. The test user needs \
                     CREATEDB"
                )
            })?;
        Ok(())
    }

    async fn terminate(db: &DatabaseConnection, name: &str) -> anyhow::Result<()> {
        sql!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = {name} AND pid <> pg_backend_pid()"
        )
        .execute(db)
        .await?;
        Ok(())
    }

    async fn drop_database_on(db: &DatabaseConnection, name: &str) -> anyhow::Result<()> {
        // rwfw: raw sql: DDL, which takes no parameter; the name is generated and quoted.
        db.execute_unprepared(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            quote(name)
        ))
        .await?;
        Ok(())
    }

    pub(super) async fn drop_database(admin: &Admin, name: &str) -> anyhow::Result<()> {
        let db = admin.connect().await?;
        let dropped = drop_database_on(&db, name).await;
        let _ = db.close().await;
        dropped
    }

    /// Drop the clones a killed test left, older than a day by the time in their name.
    async fn sweep(db: &DatabaseConnection, base: &str) -> anyhow::Result<()> {
        let prefix = format!("{base}_t_");
        let rows = sql!("SELECT datname FROM pg_database WHERE starts_with(datname, {prefix})")
            .all(db)
            .await?;
        let oldest = unix_seconds().saturating_sub(LEFTOVER_AGE.as_secs());
        for row in rows {
            let name: String = row.try_get("", "datname")?;
            let created = name[prefix.len()..]
                .split('_')
                .next()
                .and_then(|seconds| seconds.parse::<u64>().ok());
            if created.is_some_and(|created| created < oldest) {
                drop_database_on(db, &name).await?;
            }
        }
        sweep_templates(db, base).await
    }

    /// Drops the templates of `base` that no test process used for [`TEMPLATE_AGE`]: their
    /// checkout is gone, or their migrations changed. A template without the note, made by an
    /// older harness, gets one and starts its count.
    pub(super) async fn sweep_templates(db: &DatabaseConnection, base: &str) -> anyhow::Result<()> {
        let oldest = unix_seconds().saturating_sub(TEMPLATE_AGE.as_secs());
        for (name, note) in templates(db, base).await? {
            match used_at(note.as_deref()) {
                Some(used) if used < oldest => {
                    with_lock(db, lock_key(&name), async {
                        // A process may have used it since the list was read.
                        let now = templates(db, base).await?;
                        let note = now.iter().find(|(other, _)| *other == name);
                        if let Some((_, note)) = note
                            && used_at(note.as_deref()).is_some_and(|used| used < oldest)
                        {
                            drop_database_on(db, &name).await?;
                        }
                        Ok(())
                    })
                    .await?;
                }
                Some(_) => {}
                None => {
                    let _ = mark_used(db, &name).await;
                }
            }
        }
        Ok(())
    }

    /// The templates of `base`, with the note on each.
    async fn templates(
        db: &DatabaseConnection,
        base: &str,
    ) -> anyhow::Result<Vec<(String, Option<String>)>> {
        let prefix = format!("{base}_tpl_");
        let rows = sql!(
            "SELECT datname, shobj_description(oid, 'pg_database') AS note \
             FROM pg_database WHERE starts_with(datname, {prefix})"
        )
        .all(db)
        .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("", "datname")?, row.try_get("", "note")?)))
            .collect()
    }

    /// Notes on the template when a test process last prepared it.
    pub(super) async fn mark_used(db: &DatabaseConnection, template: &str) -> anyhow::Result<()> {
        // rwfw: raw sql: DDL, which takes no parameter; the name is generated and quoted, the
        // note is a constant and a number.
        db.execute_unprepared(&format!(
            "COMMENT ON DATABASE {} IS '{USED_NOTE}{}'",
            quote(template),
            unix_seconds()
        ))
        .await?;
        Ok(())
    }

    pub(super) fn used_at(note: Option<&str>) -> Option<u64> {
        note?.strip_prefix(USED_NOTE)?.trim().parse().ok()
    }

    /// Run `work` holding the advisory lock `key`, which serializes template work and clones
    /// across test threads and processes.
    async fn with_lock<T>(
        db: &DatabaseConnection,
        key: i64,
        work: impl std::future::Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        sql!("SELECT pg_advisory_lock({key})").execute(db).await?;
        let result = work.await;
        let unlocked = sql!("SELECT pg_advisory_unlock({key})").execute(db).await;
        let value = result?;
        unlocked?;
        Ok(value)
    }

    fn lock_key(template: &str) -> i64 {
        let digest = Sha256::digest(format!("rwfw-test:{template}").as_bytes());
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&digest[..8]);
        i64::from_be_bytes(bytes)
    }

    /// The configured database's name, kept to letters, digits and `_`, at most 20 bytes, so
    /// the clone names fit Postgres's 63.
    pub(super) fn base_name(url: &str) -> String {
        let name = database_name(url).unwrap_or_else(|| "rwfw".into());
        let mut base: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .take(20)
            .collect();
        if base.is_empty() {
            base = "rwfw".into();
        }
        base
    }

    /// The database in a Postgres URL: the path after the host, before `?`.
    pub(super) fn database_name(url: &str) -> Option<String> {
        let (_, rest) = url.split_once("://")?;
        let rest = rest.split(['?', '#']).next().unwrap_or(rest);
        let (_, path) = rest.split_once('/')?;
        let name = path.trim_matches('/');
        (!name.is_empty()).then(|| name.to_string())
    }

    /// `url` naming the database `name`, with the same query.
    pub(super) fn with_database(url: &str, name: &str) -> String {
        let (scheme, rest) = url.split_once("://").unwrap_or(("postgres", url));
        let (location, query) = match rest.find('?') {
            Some(at) => (&rest[..at], &rest[at..]),
            None => (rest, ""),
        };
        let authority = location.split('/').next().unwrap_or(location);
        format!("{scheme}://{authority}/{name}{query}")
    }

    fn quote(identifier: &str) -> String {
        format!("\"{}\"", identifier.replace('"', "\"\""))
    }
}

mod sqlite {
    use super::*;

    pub(super) async fn create<M>(key: &str, migrate: M) -> anyhow::Result<TestDatabase>
    where
        M: AsyncFn(&str) -> anyhow::Result<MigrationReport>,
    {
        let dir = process_dir()?;
        if first_sweep("sqlite") {
            sweep(&dir);
        }
        let template = dir.join(format!("tpl_{}.db", short_hash(key)));

        template_cell(&template.to_string_lossy())
            .get_or_try_init(|| async {
                let build = dir.join(format!("tpl_{}.build.db", short_hash(key)));
                remove(&build);
                migrate(&crate::db::sqlite_url_from_path(&build))
                    .await
                    .map_err(|error| error.context("migrating the test template"))?;
                // A standalone copy, without the WAL the migrations' pool may still hold,
                // renamed into place so a test copying the template never reads half of it.
                let fresh = dir.join(format!("tpl_{}.fresh.db", short_hash(key)));
                remove(&fresh);
                let db = connect_one(&crate::db::sqlite_url_from_path(&build)).await?;
                let path = fresh.to_string_lossy().into_owned();
                let vacuumed = sql!("VACUUM INTO {path}").execute(&db).await;
                let _ = db.close().await;
                remove(&build);
                vacuumed?;
                std::fs::rename(&fresh, &template)?;
                anyhow::Ok(())
            })
            .await?;

        let path = dir.join(format!("t_{}.db", NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::copy(&template, &path).map_err(|error| {
            anyhow::anyhow!(
                "could not copy the test template to {}: {error}",
                path.display()
            )
        })?;
        Ok(TestDatabase {
            url: crate::db::sqlite_url_from_path(&path),
            kind: Kind::Sqlite { path },
        })
    }

    /// `rwfw-test-<pid>` in the temp dir.
    fn process_dir() -> anyhow::Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("rwfw-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|error| {
            anyhow::anyhow!("could not create the test dir {}: {error}", dir.display())
        })?;
        Ok(dir)
    }

    /// Remove the dirs of test processes that are gone (Linux), or older than a day.
    fn sweep(own: &Path) {
        let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == own {
                continue;
            }
            let name = entry.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|name| name.strip_prefix("rwfw-test-"))
                .and_then(|pid| pid.parse::<u32>().ok())
            else {
                continue;
            };
            let old = || {
                entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > LEFTOVER_AGE)
            };
            let gone = if path.join(KEPT_MARKER).exists() {
                old()
            } else if Path::new("/proc/self").exists() {
                !Path::new(&format!("/proc/{pid}")).exists()
            } else {
                old()
            };
            if gone {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }

    /// A folder with this file holds a file kept by `RWFW_TEST_KEEP_DB`: the sweep leaves it
    /// for a day, as it leaves a Postgres clone, even after its process ended.
    const KEPT_MARKER: &str = "KEPT";

    pub(super) fn mark_kept(path: &Path) {
        if let Some(folder) = path.parent() {
            let _ = std::fs::write(folder.join(KEPT_MARKER), b"");
        }
    }

    /// Delete a database file with its WAL and shared-memory files.
    pub(super) fn remove(path: &Path) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(file));
        }
    }
}

use postgres::Admin;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_comes_from_the_url() {
        let url = |value: &str| Some(value.to_string());
        assert_eq!(server_from(None, None).unwrap(), Server::Sqlite);
        assert_eq!(
            server_from(None, url("sqlite://data/app.db")).unwrap(),
            Server::Sqlite
        );
        assert_eq!(
            server_from(None, url(" postgres://u:p@h:5432/app ")).unwrap(),
            Server::Postgres("postgres://u:p@h:5432/app".into())
        );
        assert!(server_from(None, url("mysql://h/app")).is_err());
    }

    #[test]
    fn each_checkout_has_its_own_template() {
        let a = template_key("app::run_migrations", Path::new("/work/a/crates/app"));
        let b = template_key("app::run_migrations", Path::new("/work/b/crates/app"));
        let other = template_key("other::run_migrations", Path::new("/work/a/crates/app"));
        assert_ne!(short_hash(&a), short_hash(&b));
        assert_ne!(short_hash(&a), short_hash(&other));
        assert_eq!(
            a,
            template_key("app::run_migrations", Path::new("/work/a/crates/app"))
        );
    }

    #[test]
    fn the_note_holds_the_last_use() {
        assert_eq!(
            postgres::used_at(Some("rwfw test template, used at 1765000000")),
            Some(1_765_000_000)
        );
        assert_eq!(postgres::used_at(Some("something else")), None);
        assert_eq!(postgres::used_at(None), None);
    }

    /// Runs on the Postgres of `RWFW_TEST_DATABASE_URL`, and passes without it.
    #[tokio::test]
    async fn templates_unused_for_a_week_are_dropped() {
        let Ok(url) = std::env::var(TEST_DATABASE_URL) else {
            return;
        };
        if !url.starts_with("postgres") {
            return;
        }
        let db = connect_one(&postgres::with_database(&url, "postgres"))
            .await
            .unwrap();
        let base = format!("rwfw_sweep_{}", std::process::id());
        let (old, recent, unnoted) = (
            format!("{base}_tpl_old"),
            format!("{base}_tpl_recent"),
            format!("{base}_tpl_unnoted"),
        );
        for name in [&old, &recent, &unnoted] {
            // rwfw: raw sql: DDL, which takes no parameter; the names are the test's own.
            db.execute_unprepared(&format!("CREATE DATABASE \"{name}\""))
                .await
                .unwrap();
        }
        // rwfw: raw sql: DDL, which takes no parameter; the name is the test's own.
        db.execute_unprepared(&format!(
            "COMMENT ON DATABASE \"{old}\" IS '{USED_NOTE}1000'"
        ))
        .await
        .unwrap();
        postgres::mark_used(&db, &recent).await.unwrap();

        postgres::sweep_templates(&db, &base).await.unwrap();

        let prefix = format!("{base}_tpl_");
        let left = sql!(
            "SELECT datname, shobj_description(oid, 'pg_database') AS note \
             FROM pg_database WHERE starts_with(datname, {prefix}) ORDER BY datname"
        )
        .all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            let name: String = row.try_get("", "datname").unwrap();
            let note: Option<String> = row.try_get("", "note").unwrap();
            (name, postgres::used_at(note.as_deref()).is_some())
        })
        .collect::<Vec<_>>();
        for name in [&old, &recent, &unnoted] {
            // rwfw: raw sql: DDL, which takes no parameter; the names are the test's own.
            db.execute_unprepared(&format!("DROP DATABASE IF EXISTS \"{name}\""))
                .await
                .unwrap();
        }
        assert_eq!(left, vec![(recent, true), (unnoted, true)]);
    }

    #[test]
    fn the_variable_wins_over_the_configuration() {
        let url = |value: &str| Some(value.to_string());
        assert_eq!(
            server_from(url("postgres://h/env"), url("postgres://h/config")).unwrap(),
            Server::Postgres("postgres://h/env".into())
        );
        assert_eq!(
            server_from(url("sqlite://env.db"), url("postgres://h/config")).unwrap(),
            Server::Sqlite
        );
        assert_eq!(
            server_from(url("  "), url("postgres://h/config")).unwrap(),
            Server::Postgres("postgres://h/config".into())
        );
        assert_eq!(server_from(url(""), None).unwrap(), Server::Sqlite);
    }

    #[test]
    fn postgres_names() {
        let url = "postgres://rwfw:secret@localhost:54329/My-App_dev?sslmode=disable";
        assert_eq!(postgres::database_name(url).as_deref(), Some("My-App_dev"));
        assert_eq!(postgres::base_name(url), "my_app_dev");
        assert_eq!(
            postgres::with_database(url, "x_t_1"),
            "postgres://rwfw:secret@localhost:54329/x_t_1?sslmode=disable"
        );
        assert_eq!(
            postgres::with_database("postgres://h", "db"),
            "postgres://h/db"
        );
        assert_eq!(postgres::database_name("postgres://h"), None);
        assert_eq!(postgres::base_name("postgres://h"), "rwfw");
        assert_eq!(
            postgres::base_name("postgres://h/a_very_long_database_name_indeed").len(),
            20
        );
    }

    #[test]
    fn the_password_stays_out_of_messages() {
        assert_eq!(
            redact("postgres://rwfw:secret@localhost/db"),
            "postgres://rwfw:***@localhost/db"
        );
        assert_eq!(redact("postgres://localhost/db"), "postgres://localhost/db");
    }

    #[test]
    fn short_hash_is_stable() {
        assert_eq!(short_hash("rwfw_app::run_migrations").len(), 8);
        assert_eq!(
            short_hash("rwfw_app::run_migrations"),
            short_hash("rwfw_app::run_migrations")
        );
        assert_ne!(short_hash("a"), short_hash("b"));
    }
}
