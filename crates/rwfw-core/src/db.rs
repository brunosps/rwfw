use crate::config::AppConfig;
use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseBackend, DatabaseConnection};
use std::path::Path;
use std::time::Duration;

/// Connect using the configured database URL. The driver is chosen by URL
/// scheme: `postgres://`/`postgresql://` -> Postgres, `sqlite:`/a bare path ->
/// SQLite. Each driver is compiled in only with its feature (`postgres`,
/// `sqlite`; both by default); selection happens at runtime.
pub async fn connect(config: &AppConfig) -> anyhow::Result<DatabaseConnection> {
    let database = config.database()?;
    connect_url_with(&database.url, database.max_connections).await
}

/// How long a pool of [`connect_pool`] waits for a free connection.
const ACQUIRE_MS: u64 = 8000;

/// The same in the tests, on Postgres. A machine may stop the whole process for minutes to cool
/// down, and the time of a connection that was opening goes on meanwhile: with the app's wait, the
/// test fails for it. SQLite opens a file, and there the wait is of a test that holds the one
/// connection and asks for another.
#[cfg(feature = "testing")]
const TEST_ACQUIRE_MS: u64 = 300_000;

/// The app's pool, as `database.runtime_role` when the config names one: each connection starts
/// as the role (Postgres's `role` option), so the policies of row-level security apply to it.
/// The migrations and the commands keep [`connect`], the login that owns the tables.
pub async fn connect_runtime(config: &AppConfig) -> anyhow::Result<DatabaseConnection> {
    let database = config.database()?;
    if database.statement_timeout_ms.is_some() && is_sqlite(&normalize_url(&database.url)) {
        tracing::warn!(
            target: "rwfw::db",
            "database.statement_timeout_ms is set, but the database is SQLite: it is ignored"
        );
    }
    if let Some(ms) = database.statement_timeout_ms.filter(|ms| *ms >= ACQUIRE_MS) {
        tracing::warn!(
            target: "rwfw::db",
            "database.statement_timeout_ms is {ms}: at or above the {ACQUIRE_MS} ms a request waits \
             for a connection, so the other requests give up before a slow statement is cut \
             (docs/SQL.md)"
        );
    }
    connect_runtime_with(config, database.max_connections).await
}

/// [`connect_runtime`] with at most `max_connections` in the Postgres pool.
pub(crate) async fn connect_runtime_with(
    config: &AppConfig,
    max_connections: Option<u32>,
) -> anyhow::Result<DatabaseConnection> {
    let database = config.database()?;
    let limit = database.statement_timeout_ms;
    let acquire = runtime_acquire(&database.url);
    let Some(role) = crate::scope::role::runtime_role(config)? else {
        return connect_pool(&database.url, max_connections, limit, acquire).await;
    };
    let url = with_role(&database.url, &role);
    connect_pool(&url, max_connections, limit, acquire)
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "could not connect as database.runtime_role `{role}`: {error}. The app makes \
                 the role and gives it its grants at startup and on `migrate`"
            )
        })
}

/// The connect options of a pool derived from the app's, without the app's `statement_timeout`:
/// they are copied from `state.db`, which has it, and the queue's pools, the bus's connections
/// and the migration lock must not be cut by it. The reset goes last because Postgres takes the
/// last of a repeated startup option. Options that never had the limit come back as they were,
/// so a `statement_timeout` the database or the role sets for itself stays.
#[cfg(feature = "postgres")]
pub(crate) fn without_statement_timeout(
    options: sea_orm::sqlx::postgres::PgConnectOptions,
) -> sea_orm::sqlx::postgres::PgConnectOptions {
    let limited = options
        .get_options()
        .is_some_and(|set| set.contains("statement_timeout"));
    if limited {
        options.options([("statement_timeout", 0)])
    } else {
        options
    }
}

/// The URL with Postgres's `role` option: `options=-c role=<role>`. The role name is checked, so
/// it needs no escaping in the option; the space and the `=` are percent-encoded.
pub(crate) fn with_role(url: &str, role: &str) -> String {
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}options=-c%20role%3D{role}")
}

/// Connect to an explicit URL (used by tests, the CLI, and the Tauri host).
pub async fn connect_url(url: &str) -> anyhow::Result<DatabaseConnection> {
    connect_url_with(url, None).await
}

/// Connect to an explicit URL with at most `max_connections` in a Postgres pool (16 when
/// `None`). A SQLite pool always has one.
pub async fn connect_url_with(
    url: &str,
    max_connections: Option<u32>,
) -> anyhow::Result<DatabaseConnection> {
    connect_pool(url, max_connections, None, ACQUIRE_MS).await
}

/// The pool a test reads and writes with (`TestApp::db`).
#[cfg(feature = "testing")]
pub(crate) async fn connect_test(url: &str) -> anyhow::Result<DatabaseConnection> {
    connect_pool(url, Some(2), None, test_acquire(url)).await
}

#[cfg(feature = "testing")]
fn test_acquire(url: &str) -> u64 {
    if is_sqlite(&normalize_url(url)) {
        ACQUIRE_MS
    } else {
        TEST_ACQUIRE_MS
    }
}

/// The wait of the app's own pools: longer when the test harness builds the app.
fn runtime_acquire(url: &str) -> u64 {
    #[cfg(feature = "testing")]
    if crate::app::under_test() {
        return test_acquire(url);
    }
    let _ = url;
    ACQUIRE_MS
}

/// [`connect_url_with`] with Postgres's `statement_timeout` of `statement_timeout_ms` on every
/// connection of the pool, set as a startup option so it lasts the session. It goes on the
/// connect options after the URL is read, so it adds to the `role` option instead of replacing it.
/// Only the runtime pools ask for it; the migrations and the commands go through [`connect`].
async fn connect_pool(
    url: &str,
    max_connections: Option<u32>,
    statement_timeout_ms: Option<u64>,
    acquire_ms: u64,
) -> anyhow::Result<DatabaseConnection> {
    let url = normalize_url(url);
    ensure_driver_compiled(&url)?;
    let mut opts = ConnectOptions::new(url.clone());
    // A single-writer pool for SQLite avoids SQLITE_BUSY storms and keeps the
    // per-connection PRAGMAs below effective for the only pooled connection.
    let max_connections = if is_sqlite(&url) {
        1
    } else {
        max_connections.unwrap_or(16).max(1)
    };
    opts.max_connections(max_connections)
        .acquire_timeout(Duration::from_millis(acquire_ms))
        .sqlx_logging(false);
    #[cfg(feature = "postgres")]
    if let Some(ms) = statement_timeout_ms.filter(|_| !is_sqlite(&url)) {
        opts.map_sqlx_postgres_opts(move |options| options.options([("statement_timeout", ms)]));
    }
    #[cfg(not(feature = "postgres"))]
    let _ = statement_timeout_ms;

    // Before any clone: each one counts its queries in the request or the job that runs them.
    let db = crate::trace::record::watch(Database::connect(opts).await?);

    if db.get_database_backend() == DatabaseBackend::Sqlite {
        // WAL for concurrent reads; foreign_keys ON so ON DELETE CASCADE is
        // actually enforced (SQLite ignores FK actions unless this is set).
        for pragma in [
            "PRAGMA journal_mode = WAL",
            "PRAGMA foreign_keys = ON",
            "PRAGMA busy_timeout = 5000",
        ] {
            crate::sql!("{pragma:raw}").execute(&db).await?;
        }
    }

    Ok(db)
}

/// Fail with a clear message when the URL needs a driver this build left out,
/// instead of sea-orm's generic "no supporting driver" error.
fn ensure_driver_compiled(url: &str) -> anyhow::Result<()> {
    if is_sqlite(url) && !cfg!(feature = "sqlite") {
        anyhow::bail!(
            "database URL is SQLite, but rwfw-core was built without the `sqlite` feature"
        );
    }
    if (url.starts_with("postgres://") || url.starts_with("postgresql://"))
        && !cfg!(feature = "postgres")
    {
        anyhow::bail!(
            "database URL is Postgres, but rwfw-core was built without the `postgres` feature"
        );
    }
    Ok(())
}

/// True if the (normalized) URL targets the SQLite driver.
pub fn is_sqlite(url: &str) -> bool {
    url.starts_with("sqlite:")
}

/// Accept a bare filesystem path (`./data/app.db`, `/abs/app.db`) as a SQLite
/// URL, and ensure SQLite is always allowed to create the file.
fn normalize_url(url: &str) -> String {
    if url.starts_with("postgres://")
        || url.starts_with("postgresql://")
        || url.starts_with("mysql://")
    {
        return url.to_string();
    }
    if url.starts_with("sqlite::memory:") {
        return url.to_string();
    }
    if url.starts_with("sqlite:") {
        // already a sqlite URL; make sure it can create the file.
        return ensure_sqlite_create(url);
    }
    // bare filesystem path -> sqlite URL
    sqlite_url_from_path(url)
}

/// Build a `sqlite://<path>?mode=rwc` URL from a filesystem path. Public so the
/// CLI/Tauri host can derive a DB URL from an app-data file. Absolute paths
/// yield `sqlite:///abs/...`.
pub fn sqlite_url_from_path(path: impl AsRef<Path>) -> String {
    let display = path.as_ref().to_string_lossy();
    ensure_sqlite_create(&format!("sqlite://{display}"))
}

fn ensure_sqlite_create(url: &str) -> String {
    if url.contains('?') {
        if url.contains("mode=") {
            url.to_string()
        } else {
            format!("{url}&mode=rwc")
        }
    } else {
        format!("{url}?mode=rwc")
    }
}

#[cfg(test)]
mod role_option_tests {
    #[test]
    fn the_role_goes_as_a_connection_option() {
        assert_eq!(
            super::with_role("postgres://u:p@h:5432/db", "app_runtime"),
            "postgres://u:p@h:5432/db?options=-c%20role%3Dapp_runtime"
        );
        assert_eq!(
            super::with_role("postgres://u:p@h/db?sslmode=disable", "r"),
            "postgres://u:p@h/db?sslmode=disable&options=-c%20role%3Dr"
        );
    }
}

/// The limit as a connection option, on Postgres (`RWFW_TEST_DATABASE_URL`): which pools have it
/// and which do not.
#[cfg(all(test, feature = "postgres"))]
mod statement_timeout_tests {
    use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};

    fn url() -> Option<String> {
        std::env::var("RWFW_TEST_DATABASE_URL")
            .ok()
            .filter(|url| !url.is_empty())
    }

    async fn show(db: &DatabaseConnection) -> String {
        db.query_one(Statement::from_string(
            DatabaseBackend::Postgres,
            "SHOW statement_timeout",
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "statement_timeout")
        .unwrap()
    }

    #[tokio::test]
    async fn the_limit_joins_the_role_option_and_the_derived_pools_pick_theirs() {
        let Some(url) = url() else { return };
        // The role is only an option here: `SET ROLE` to `CURRENT_USER`'s own name works.
        let user = {
            let db = super::connect_url_with(&url, Some(1)).await.unwrap();
            let row = db
                .query_one(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "SELECT current_user::text AS name",
                ))
                .await
                .unwrap()
                .unwrap();
            row.try_get::<String>("", "name").unwrap()
        };
        let with_role = super::with_role(&url, &user);
        let app = super::connect_pool(&with_role, Some(1), Some(250), super::ACQUIRE_MS)
            .await
            .unwrap();
        assert_eq!(show(&app).await, "250ms");
        let role = app
            .query_one(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT current_setting('role') AS role",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get::<String>("", "role")
            .unwrap();
        assert_eq!(role, user);

        // The queue's pools copy the options and drop the limit; the services' pool and the
        // job's pool ask for it again.
        use crate::jobs::worker::pools;
        let ms = Some(250);
        let acquire = std::time::Duration::from_secs(5);
        let control = pools::make(&app, "rwfw_jobs", 1, acquire);
        assert_eq!(show(&control).await, "0");
        let heartbeat = pools::options(&app, "rwfw_jobs_heartbeat");
        let heartbeat = sea_orm::SqlxPostgresConnector::from_sqlx_postgres_pool(
            sea_orm::sqlx::postgres::PgPoolOptions::new().connect_lazy_with(heartbeat),
        );
        assert_eq!(show(&heartbeat).await, "0");
        let run = pools::make_limited(&app, "rwfw_jobs_run", 1, acquire, ms);
        assert_eq!(show(&run).await, "250ms");
        assert_eq!(
            show(&crate::services::service_pool(&app, Some(1), ms)).await,
            "250ms"
        );
        assert_eq!(
            show(&crate::services::service_pool(&app, Some(1), None)).await,
            "0"
        );
        // The pool of the bus and of the migration lock.
        let options = super::without_statement_timeout(
            (*app.get_postgres_connection_pool().connect_options()).clone(),
        );
        let bus = sea_orm::SqlxPostgresConnector::from_sqlx_postgres_pool(
            sea_orm::sqlx::postgres::PgPoolOptions::new().connect_lazy_with(options),
        );
        assert_eq!(show(&bus).await, "0");
    }

    #[tokio::test]
    async fn the_plain_connection_has_no_limit() {
        let Some(url) = url() else { return };
        let db = super::connect_url_with(&url, Some(1)).await.unwrap();
        assert_eq!(show(&db).await, "0");
    }
}

#[cfg(test)]
mod driver_feature_tests {
    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    async fn sqlite_url_without_the_sqlite_feature_fails_clearly() {
        let error = super::connect_url("sqlite::memory:").await.unwrap_err();
        assert!(
            error.to_string().contains("without the `sqlite` feature"),
            "{error}"
        );
    }

    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn postgres_url_without_the_postgres_feature_fails_clearly() {
        let error = super::connect_url("postgres://u:p@127.0.0.1:1/db")
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("without the `postgres` feature"),
            "{error}"
        );
    }
}
