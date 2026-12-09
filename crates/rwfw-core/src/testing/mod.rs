//! Test support, behind the `testing` feature: [`TestApp`] runs the app in memory with a
//! database and a clock of its own, and its requests and responses come with asserts.
//!
//! ```ignore
//! use rwfw_core::testing::TestApp;
//!
//! #[rwfw_macros::test]
//! async fn the_home_page_opens(app: TestApp) {
//!     app.get("/").await.assert_ok().assert_select("h1");
//! }
//! ```
//!
//! The guide is `docs/TESTING.md` (`rwfw docs testing`).

mod database;
mod factory;
mod jar;
mod request;
mod response;
mod user;

use std::future::Future;
use std::panic::Location;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::Method;
use chrono::{DateTime, Duration, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use serde_json::Value;

use crate::clock::Clock;
use crate::config::AppConfig;
use crate::migration::MigrationReport;

pub use database::{KEEP_DATABASE, TEST_DATABASE_URL};
pub use factory::{Factory, FactoryBuilder, Row, TEST_SEED};
pub use request::TestRequest;
pub use response::{Node, TestResponse};
/// `#[derive(Factory)]`: see [`Factory`].
pub use rwfw_macros::Factory;
pub use user::{TestUser, UserFactory, UserFactoryBuilder};

/// The `fake` crate, for the sample data of factories: `fake::faker::name::en::Name()`,
/// `fake::Faker` and the others.
pub use fake;

/// The e-mail of the admin [`TestApp::sign_in_admin`] creates.
pub const ADMIN_EMAIL: &str = "admin@example.com";
/// Its password.
pub const ADMIN_PASSWORD: &str = "admin-password";

/// The app of one test: its router in memory, its own database and clock, and a cookie jar.
/// Clones share all of it. When the last clone goes, the database goes too.
#[derive(Clone)]
pub struct TestApp {
    inner: Arc<Inner>,
}

struct Inner {
    router: Router,
    /// The harness's own pool, for the asserts and for the test to prepare data.
    db: DatabaseConnection,
    config: AppConfig,
    clock: Clock,
    /// The seeded generator and the sequences of the factories.
    factories: factory::State,
    jar: Mutex<jar::CookieJar>,
    servers: Mutex<Vec<tokio::task::AbortHandle>>,
    /// Last field: dropped after the pools above.
    database: database::TestDatabase,
}

impl Drop for Inner {
    fn drop(&mut self) {
        for server in self
            .servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            server.abort();
        }
    }
}

impl std::fmt::Debug for TestApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestApp")
            .field("database", &self.inner.database.url)
            .field("clock", &self.inner.clock)
            .finish_non_exhaustive()
    }
}

/// Builds a [`TestApp`] with config overrides.
#[derive(Default)]
#[must_use]
pub struct TestAppBuilder {
    overrides: Vec<(String, config::Value)>,
    manifest_dir: Option<PathBuf>,
    seed: Option<u64>,
}

impl TestAppBuilder {
    /// Override one config key (a dotted path, such as `security.rate_limit.enabled`) for
    /// this app only. Nothing touches the process's variables.
    pub fn config<V: Into<config::Value>>(mut self, key: &str, value: V) -> Self {
        self.overrides.push((key.to_string(), value.into()));
        self
    }

    /// The package whose `config/` the app reads. The attribute passes the test's
    /// `CARGO_MANIFEST_DIR`; without it, the variable at run time, then the current dir.
    pub fn manifest_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.manifest_dir = Some(dir.into());
        self
    }

    /// The seed of the factories' sample data, over `RWFW_TEST_SEED` and the drawn one: the
    /// same seed, the same values.
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Build the app with `build_router` on a database of its own, migrated by
    /// `run_migrations`: the two fns the `lib.rs` of a generated app exports. Panics when the
    /// app cannot start.
    #[track_caller]
    pub fn boot<B, M>(self, build_router: B, run_migrations: M) -> impl Future<Output = TestApp>
    where
        B: AsyncFnOnce(AppConfig) -> anyhow::Result<Router>,
        M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport>,
    {
        let caller = Location::caller();
        async move {
            match self.try_boot(build_router, run_migrations).await {
                Ok(app) => app,
                Err(error) => panic!("{caller}: the test app did not start: {error:#}"),
            }
        }
    }

    /// [`boot`](Self::boot), returning the error.
    pub async fn try_boot<B, M>(self, build_router: B, run_migrations: M) -> anyhow::Result<TestApp>
    where
        B: AsyncFnOnce(AppConfig) -> anyhow::Result<Router>,
        M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport>,
    {
        let dir = match self.manifest_dir {
            Some(dir) => dir,
            None => package_dir()?,
        };
        let mut config = AppConfig::load_for_test(&dir)?;
        for (key, value) in self.overrides {
            config = config.with_override(&key, value)?;
        }
        let config = config
            .with_override("env", "test")?
            .with_override("database.max_connections", 4)?;

        let server = database::server(&config)?;
        let key = database::template_key(std::any::type_name::<M>(), &dir);
        let migrate = async |url: &str| {
            let config = config.clone().with_override("database.url", url)?;
            run_migrations(&config).await
        };
        let database = database::TestDatabase::create(&server, &key, migrate).await?;
        let config = config.with_override("database.url", database.url.as_str())?;

        let clock = Clock::controlled();
        let router = clock.clone().scope(build_router(config.clone())).await?;
        let db = crate::db::connect_url_with(&database.url, Some(2)).await?;
        let factories = match self.seed {
            Some(seed) => factory::State::with_seed(seed),
            None => factory::State::new()?,
        };

        Ok(TestApp {
            inner: Arc::new(Inner {
                router,
                db,
                config,
                clock,
                factories,
                jar: Mutex::default(),
                servers: Mutex::default(),
                database,
            }),
        })
    }
}

impl TestApp {
    /// A builder, for config overrides.
    pub fn builder() -> TestAppBuilder {
        TestAppBuilder::default()
    }

    /// [`TestAppBuilder::boot`] without overrides.
    #[track_caller]
    pub fn boot<B, M>(build_router: B, run_migrations: M) -> impl Future<Output = TestApp>
    where
        B: AsyncFnOnce(AppConfig) -> anyhow::Result<Router>,
        M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport>,
    {
        Self::builder().boot(build_router, run_migrations)
    }

    pub fn get(&self, path: &str) -> TestRequest {
        self.request(Method::GET, path)
    }

    pub fn post(&self, path: &str) -> TestRequest {
        self.request(Method::POST, path)
    }

    pub fn put(&self, path: &str) -> TestRequest {
        self.request(Method::PUT, path)
    }

    pub fn patch(&self, path: &str) -> TestRequest {
        self.request(Method::PATCH, path)
    }

    pub fn delete(&self, path: &str) -> TestRequest {
        self.request(Method::DELETE, path)
    }

    /// A request with any method.
    pub fn request(&self, method: Method, path: &str) -> TestRequest {
        TestRequest::new(self.clone(), method, path)
    }

    /// A pool on the test's database, for the test to read and write.
    pub fn db(&self) -> &DatabaseConnection {
        &self.inner.db
    }

    /// The app's config, with the test's database URL.
    pub fn config(&self) -> &AppConfig {
        &self.inner.config
    }

    /// The URL of the test's database.
    pub fn database_url(&self) -> &str {
        &self.inner.database.url
    }

    /// The app's clock. `rwfw_core::clock::now()` reads it inside the app's requests, and in
    /// the body of a `#[rwfw_macros::test]`.
    pub fn clock(&self) -> Clock {
        self.inner.clock.clone()
    }

    /// The seed of this app's sample data. `RWFW_TEST_SEED=<seed>` repeats it.
    pub fn seed(&self) -> u64 {
        self.inner.factories.seed()
    }

    /// The time on the app's clock.
    pub fn now(&self) -> DateTime<Utc> {
        self.inner.clock.now()
    }

    /// Move the app's clock by `by`; negative moves it back.
    pub fn travel(&self, by: Duration) {
        self.inner.clock.travel(by);
    }

    /// Move the app's clock to `at`.
    pub fn travel_to(&self, at: DateTime<Utc>) {
        self.inner.clock.travel_to(at);
    }

    /// Stop the app's clock.
    pub fn freeze(&self) {
        self.inner.clock.freeze();
    }

    /// Back to the system time, running.
    pub fn travel_back(&self) {
        self.inner.clock.travel_back();
    }

    /// A cookie in the jar.
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.jar().get(name, self.now()).map(str::to_string)
    }

    /// Put a cookie in the jar.
    pub fn set_cookie(&self, name: &str, value: &str) {
        self.jar().set(name, value);
    }

    /// Take a cookie out of the jar.
    pub fn remove_cookie(&self, name: &str) {
        self.jar().remove(name);
    }

    /// Sign `user_id` in: a session in `auth_sessions` and its cookie in the jar. The session
    /// lasts `auth.session_ttl` seconds, a day when absent.
    #[track_caller]
    pub fn sign_in(&self, user_id: uuid::Uuid) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let ttl = self
                .config()
                .module_config::<i64>("auth.session_ttl")
                .unwrap_or(86_400);
            let token = self
                .inner
                .clock
                .clone()
                .scope(crate::auth::create_session(
                    self.db(),
                    user_id,
                    ttl,
                    None,
                    None,
                ))
                .await
                .unwrap_or_else(|error| panic!("{caller}: sign_in({user_id}): {error:#}"));
            self.set_cookie(crate::auth::SESSION_COOKIE, &token);
        }
    }

    /// Sign in as an admin ([`ADMIN_EMAIL`], with the `admin` role), created on first use.
    /// Returns the admin's id.
    #[track_caller]
    pub fn sign_in_admin(&self) -> impl Future<Output = uuid::Uuid> + '_ {
        let caller = Location::caller();
        async move {
            let report = self
                .inner
                .clock
                .clone()
                .scope(crate::auth::ensure_admin_user(
                    self.db(),
                    crate::auth::EnsureAdminUserInput {
                        name: "Admin",
                        email: ADMIN_EMAIL,
                        password: ADMIN_PASSWORD,
                        update_password: false,
                    },
                ))
                .await
                .unwrap_or_else(|error| panic!("{caller}: sign_in_admin: {error:#}"));
            self.sign_in(report.user_id).await;
            report.user_id
        }
    }

    /// Sign out: delete the session and take its cookie out of the jar.
    pub async fn sign_out(&self) {
        if let Some(token) = self.cookie(crate::auth::SESSION_COOKIE) {
            let _ = crate::auth::delete_session(self.db(), &token).await;
        }
        self.remove_cookie(crate::auth::SESSION_COOKIE);
    }

    /// Serve the app on a free port of 127.0.0.1 and return its URL, for a browser, SSE or
    /// any client that needs TCP. The server stops when the app goes. Requests to it do not
    /// use the jar.
    pub async fn serve(&self) -> String {
        let server = serve(self.inner.router.clone()).await;
        let url = server.url().to_string();
        self.inner
            .servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(server.into_abort_handle());
        url
    }

    /// Fails unless `table` has a row with every column of `values` (a JSON object) equal.
    #[track_caller]
    pub fn assert_database_has<'a>(
        &'a self,
        table: &'a str,
        values: Value,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            let count = self.count(caller, table, &values).await;
            assert!(
                count > 0,
                "{caller}: {table} has no row with {values}{}",
                self.rows_hint(table).await
            );
        }
    }

    /// Fails if `table` has a row with every column of `values` equal.
    #[track_caller]
    pub fn assert_database_missing<'a>(
        &'a self,
        table: &'a str,
        values: Value,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            let count = self.count(caller, table, &values).await;
            assert!(
                count == 0,
                "{caller}: {table} has {count} row(s) with {values}"
            );
        }
    }

    /// Fails unless `table` has `expected` rows.
    #[track_caller]
    pub fn assert_database_count<'a>(
        &'a self,
        table: &'a str,
        expected: u64,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            let count = self
                .count(caller, table, &Value::Object(Default::default()))
                .await;
            assert!(
                count == expected,
                "{caller}: {table} has {count} row(s), expected {expected}"
            );
        }
    }

    async fn count(&self, caller: &Location<'_>, table: &str, values: &Value) -> u64 {
        let Value::Object(columns) = values else {
            panic!("{caller}: the values for {table} must be a JSON object, got {values}");
        };
        let backend = self.db().get_database_backend();
        let (sql, binds) =
            count_sql(backend, table, columns).unwrap_or_else(|error| panic!("{caller}: {error}"));
        let row = self
            .db()
            .query_one(Statement::from_sql_and_values(backend, sql, binds))
            .await
            .unwrap_or_else(|error| panic!("{caller}: counting rows of {table}: {error}"));
        row.and_then(|row| row.try_get::<i64>("", "n").ok())
            .unwrap_or_default()
            .max(0) as u64
    }

    /// A few rows of `table`, for the message of a failed assert.
    async fn rows_hint(&self, table: &str) -> String {
        let backend = self.db().get_database_backend();
        let sql = format!("SELECT * FROM {} LIMIT 5", quote_table(table));
        let Ok(rows) = self
            .db()
            .query_all(Statement::from_string(backend, sql))
            .await
        else {
            return String::new();
        };
        if rows.is_empty() {
            return "; the table is empty".into();
        }
        format!("; it has {} row(s) or more", rows.len())
    }

    fn jar(&self) -> std::sync::MutexGuard<'_, jar::CookieJar> {
        self.inner.jar.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn router(&self) -> Router {
        self.inner.router.clone()
    }
}

/// A router served on a free port of 127.0.0.1, until this value goes.
pub struct TestServer {
    url: String,
    handle: Option<tokio::task::AbortHandle>,
}

impl TestServer {
    /// `http://127.0.0.1:<port>`.
    pub fn url(&self) -> &str {
        &self.url
    }

    fn into_abort_handle(mut self) -> tokio::task::AbortHandle {
        self.handle.take().expect("the server is running")
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Serve any router on a free port: a stub of an outside service (an identity provider, an
/// API) for the app under test to call.
pub async fn serve(router: Router) -> TestServer {
    serve_with(|_| router).await
}

/// [`serve`] for a stub that needs its own URL to build its routes, such as an OIDC discovery
/// document that names its endpoints.
pub async fn serve_with(build: impl FnOnce(&str) -> Router) -> TestServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a free port on 127.0.0.1");
    let address = listener.local_addr().expect("the bound address");
    let url = format!("http://{address}");
    let router = build(&url);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    TestServer {
        url,
        handle: Some(task.abort_handle()),
    }
}

/// `SELECT COUNT(*) AS n FROM table WHERE …` with the values bound.
fn count_sql(
    backend: DatabaseBackend,
    table: &str,
    columns: &serde_json::Map<String, Value>,
) -> Result<(String, Vec<sea_orm::Value>), String> {
    let mut conditions = Vec::new();
    let mut binds: Vec<sea_orm::Value> = Vec::new();
    let next = |value: sea_orm::Value, binds: &mut Vec<sea_orm::Value>| {
        binds.push(value);
        crate::sql::placeholder(backend, binds.len())
    };
    for (column, value) in columns {
        let column = quote_identifier(column);
        let condition = match value {
            Value::Null => format!("{column} IS NULL"),
            Value::Bool(flag) => format!("{column} = {}", next((*flag).into(), &mut binds)),
            Value::Number(number) => {
                let bound: sea_orm::Value = match number.as_i64() {
                    Some(integer) => integer.into(),
                    None => number.as_f64().unwrap_or_default().into(),
                };
                format!("{column} = {}", next(bound, &mut binds))
            }
            Value::String(text) => match (backend, uuid::Uuid::parse_str(text)) {
                // SeaORM keeps a uuid as 16 bytes in SQLite; raw SQL may have kept the text.
                (DatabaseBackend::Sqlite, Ok(id)) => {
                    let bytes = next(id.as_bytes().to_vec().into(), &mut binds);
                    let text = next(id.to_string().into(), &mut binds);
                    format!("({column} = {bytes} OR {column} = {text})")
                }
                (DatabaseBackend::Postgres, Ok(id)) => {
                    format!(
                        "CAST({column} AS TEXT) = {}",
                        next(id.to_string().into(), &mut binds)
                    )
                }
                (DatabaseBackend::Postgres, Err(_)) => {
                    format!(
                        "CAST({column} AS TEXT) = {}",
                        next(text.clone().into(), &mut binds)
                    )
                }
                _ => format!("{column} = {}", next(text.clone().into(), &mut binds)),
            },
            Value::Array(_) | Value::Object(_) => {
                return Err(format!(
                    "{column}: compare strings, numbers, booleans or null, not {value}"
                ));
            }
        };
        conditions.push(condition);
    }
    let mut sql = format!("SELECT COUNT(*) AS n FROM {}", quote_table(table));
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    Ok((sql, binds))
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// `schema.table` quotes each part.
fn quote_table(table: &str) -> String {
    table
        .split('.')
        .map(quote_identifier)
        .collect::<Vec<_>>()
        .join(".")
}

/// Not public API: what `#[rwfw_macros::test]` expands to.
/// The folder of the package under test: Cargo's `CARGO_MANIFEST_DIR`, or the current one.
fn package_dir() -> std::io::Result<PathBuf> {
    match std::env::var_os("CARGO_MANIFEST_DIR") {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => std::env::current_dir(),
    }
}

#[doc(hidden)]
pub mod __private {
    use super::*;

    pub use super::factory::__private as factory;
    pub use tokio;

    /// Run a test that takes the app: build it with `factory`, then run `body` inside its
    /// clock.
    pub fn run<F, B, R>(multi_thread: bool, factory: F, body: B) -> R
    where
        F: AsyncFnOnce() -> TestApp,
        B: AsyncFnOnce(TestApp) -> R,
    {
        runtime(multi_thread).block_on(async move {
            let app = factory().await;
            let clock = app.clock();
            clock.scope(body(app)).await
        })
    }

    /// Forget that this process checked the template of `run_migrations` (for the harness's
    /// own tests).
    pub fn forget_template<M>(_run_migrations: &M)
    where
        M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport>,
    {
        let dir = super::package_dir().expect("the folder of the test package");
        database::forget_template(&database::template_key(std::any::type_name::<M>(), &dir));
    }

    /// Run a test without the app.
    pub fn run_plain<R>(multi_thread: bool, body: impl Future<Output = R>) -> R {
        runtime(multi_thread).block_on(body)
    }

    /// The default factory: the package's `build_router` and `run_migrations`, with its
    /// `config/`.
    pub async fn boot<B, M>(
        manifest_dir: &'static str,
        build_router: B,
        run_migrations: M,
    ) -> TestApp
    where
        B: AsyncFnOnce(AppConfig) -> anyhow::Result<Router>,
        M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport>,
    {
        match TestApp::builder()
            .manifest_dir(manifest_dir)
            .try_boot(build_router, run_migrations)
            .await
        {
            Ok(app) => app,
            Err(error) => panic!("the test app did not start: {error:#}"),
        }
    }

    fn runtime(multi_thread: bool) -> tokio::runtime::Runtime {
        let mut builder = if multi_thread {
            tokio::runtime::Builder::new_multi_thread()
        } else {
            tokio::runtime::Builder::new_current_thread()
        };
        builder
            .enable_all()
            .build()
            .expect("build the test's tokio runtime")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sql(backend: DatabaseBackend, values: Value) -> (String, usize) {
        let Value::Object(columns) = values else {
            unreachable!()
        };
        let (sql, binds) = count_sql(backend, "blog_posts", &columns).unwrap();
        (sql, binds.len())
    }

    #[test]
    fn count_sql_binds_every_value() {
        let (query, binds) = sql(
            DatabaseBackend::Postgres,
            json!({"title": "Hi", "views": 3, "published": true, "deleted_at": null}),
        );
        assert!(
            query.starts_with("SELECT COUNT(*) AS n FROM \"blog_posts\" WHERE "),
            "{query}"
        );
        for condition in [
            "\"deleted_at\" IS NULL",
            "CAST(\"title\" AS TEXT) = $",
            "\"views\" = $",
            "\"published\" = $",
        ] {
            assert!(query.contains(condition), "{condition} in {query}");
        }
        assert_eq!(binds, 3);
    }

    #[test]
    fn a_uuid_matches_bytes_or_text_in_sqlite() {
        let id = uuid::Uuid::new_v4();
        let (query, binds) = sql(DatabaseBackend::Sqlite, json!({"id": id.to_string()}));
        assert_eq!(
            query,
            "SELECT COUNT(*) AS n FROM \"blog_posts\" WHERE (\"id\" = ? OR \"id\" = ?)"
        );
        assert_eq!(binds, 2);
        let (query, _) = sql(DatabaseBackend::Postgres, json!({"id": id.to_string()}));
        assert!(query.ends_with("CAST(\"id\" AS TEXT) = $1"), "{query}");
    }

    #[test]
    fn arrays_are_refused_and_tables_are_quoted() {
        let columns = json!({"tags": ["a"]});
        let Value::Object(columns) = columns else {
            unreachable!()
        };
        assert!(count_sql(DatabaseBackend::Sqlite, "t", &columns).is_err());
        assert_eq!(quote_table("billing.invoices"), "\"billing\".\"invoices\"");
        assert_eq!(quote_identifier("a\"b"), "\"a\"\"b\"");
    }
}
