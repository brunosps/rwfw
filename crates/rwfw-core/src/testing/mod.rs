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

mod budgets;
mod bus;
mod cache;
mod database;
mod events;
mod factory;
mod jar;
mod jobs;
mod mail;
mod notifications;
mod presence;
mod request;
mod response;
mod schedule;
mod second_factor;
mod socket;
mod sql_guard;
mod storage;
mod stream;
mod tenant_guard;
mod token;
mod user;

use std::future::Future;
use std::panic::Location;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::Method;
use chrono::{DateTime, Duration, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection};
use serde_json::Value;

use crate::clock::Clock;
use crate::config::AppConfig;
use crate::migration::MigrationReport;
use crate::sql::{Sql, sql};

pub use budgets::TestBudgets;
pub use bus::TestBus;
pub use cache::{TestCache, TestLimits};
pub use database::{KEEP_DATABASE, TEST_DATABASE_URL};
pub use events::TestEvents;
pub use factory::{Factory, FactoryBuilder, Row, TEST_SEED};
pub use jobs::{BatchInfo, Perform, Performed, Queued, Ran, TestJobs, WorkerGuard};
pub use mail::{TestMail, TestTransport};
pub use notifications::{NotificationRun, RenderedNotification, RenderedRow, TestNotifications};
pub use presence::TestStreams;
pub use request::{Multipart, TestRequest};
pub use response::{Node, TestResponse};
/// `#[derive(Factory)]`: see [`Factory`].
pub use rwfw_macros::Factory;
pub use schedule::{Fired, TestSchedule};
pub use second_factor::TestAuthenticator;
pub use socket::{CallError, Closed, Refused, SocketRequest, TestSocket};
pub use sql_guard::assert_sql_is_bound;
pub use storage::{PendingFile, StorageOp, Swept, TestFile, TestStorage};
pub use stream::{StreamEvent, StreamRequest, TestStream};
pub use tenant_guard::assert_tenant_tables_protected;
pub use token::TestToken;
pub use user::{TestUser, UserFactory, UserFactoryBuilder};

/// The `fake` crate, for the sample data of factories: `fake::faker::name::en::Name()`,
/// `fake::Faker` and the others.
pub use fake;

/// The e-mail of the admin [`TestApp::sign_in_admin`] creates.
pub const ADMIN_EMAIL: &str = "admin@example.com";
/// Its password.
pub const ADMIN_PASSWORD: &str = "admin-password";

/// The app of one test: its router in memory, its own database and clock, and a cookie jar.
/// Clones share all of it. When the last clone goes, the database goes too, unless
/// [`another_instance`](TestApp::another_instance) still uses it.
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
    /// The seeded generator and the sequences of the factories, shared with the other
    /// instances.
    factories: Arc<factory::State>,
    jar: Mutex<jar::CookieJar>,
    servers: Mutex<Vec<tokio::task::AbortHandle>>,
    /// The URL of the one server `stream()` opens its streams on.
    served: tokio::sync::OnceCell<String>,
    /// The state `RwfwApp::build` made, when the router came from it: the app's bus, jobs
    /// and services.
    state: Option<crate::app::AppState>,
    /// The fakes the builder gave, for `another_instance`.
    fakes: Vec<crate::app::Fake>,
    /// The worker `start_worker` started; it stops with the last clone.
    worker: Mutex<Option<crate::jobs::WorkerHandle>>,
    /// Last field: dropped after the pools above, by the last instance.
    database: Arc<database::TestDatabase>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The worker and the listener end before their database goes.
        if let Some(worker) = self
            .worker
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            drop(worker);
        }
        if let Some(state) = &self.state {
            state.bus.close();
        }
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
    fakes: Vec<crate::app::Fake>,
}

impl TestAppBuilder {
    /// Override one config key (a dotted path, such as `security.hsts`) for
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

    /// Put `value` in place of the service of type `T` the app provides
    /// (`RwfwApp::provide`): a fake mailer, a gateway that records. `T` is the exact type the
    /// app provides and gets, such as `Arc<dyn MailBackend>`. The build fails when the app
    /// never provides `T`.
    pub fn provide<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.fakes.push(crate::app::Fake {
            type_id: std::any::TypeId::of::<T>(),
            type_name: std::any::type_name::<T>(),
            value: Arc::new(value),
        });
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
        // A small pool, and a refresh of the bus and of a live page with no wait by default;
        // the builder's overrides win, and the env stays `test`.
        let mut config = AppConfig::load_for_test(&dir)?
            .with_override("database.max_connections", 4)?
            .with_override("bus.refresh_jitter_ms", 0)?
            .with_override("streams.refresh_min_ms", 0)?;
        for (key, value) in self.overrides {
            config = config.with_override(&key, value)?;
        }
        let config = config.with_override("env", "test")?;

        let server = database::server(&config)?;
        let key = database::template_key(std::any::type_name::<M>(), &dir);
        let migrate = async |url: &str| {
            let config = config.clone().with_override("database.url", url)?;
            run_migrations(&config).await
        };
        let database = database::TestDatabase::create(&server, &key, migrate).await?;
        let config = config.with_override("database.url", database.url.as_str())?;

        let clock = Clock::controlled();
        let (router, state) = crate::app::build_with_slot(
            self.fakes.clone(),
            clock.clone().scope(build_router(config.clone())),
        )
        .await;
        let router = router?;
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
                factories: Arc::new(factories),
                jar: Mutex::default(),
                servers: Mutex::default(),
                served: tokio::sync::OnceCell::new(),
                state,
                fakes: self.fakes,
                worker: Mutex::default(),
                database: Arc::new(database),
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

    /// The app's bus, recording from now on what it delivers. On Postgres it opens the
    /// listener; fails the test unless the bus listens within 5 s. See [`TestBus`].
    #[track_caller]
    pub fn bus(&self) -> impl Future<Output = TestBus> + '_ {
        let caller = Location::caller();
        async move {
            let Some(bus) = self.inner.state.as_ref().map(|state| state.bus.clone()) else {
                panic!("{caller}: the app has no bus: its router did not come from RwfwApp::build");
            };
            TestBus::new(bus)
                .await
                .unwrap_or_else(|error| panic!("{caller}: app.bus(): {error}"))
        }
    }

    /// Another instance of the same app on the same database, built with `build_router`: for
    /// what two instances do together. It shares the clock and the factories' sequences with
    /// this one, and has its own bus, cookies and pools. The database goes when the last
    /// instance does. On SQLite each instance has a memory bus of its own, so a message does
    /// not cross from one to the other: those tests run on Postgres.
    #[track_caller]
    pub fn another_instance<'a, B>(&'a self, build_router: B) -> impl Future<Output = TestApp> + 'a
    where
        B: AsyncFnOnce(AppConfig) -> anyhow::Result<Router> + 'a,
    {
        let caller = Location::caller();
        async move {
            let config = self.inner.config.clone();
            let (router, state) = crate::app::build_with_slot(
                self.inner.fakes.clone(),
                self.inner.clock.clone().scope(build_router(config.clone())),
            )
            .await;
            let router = router.unwrap_or_else(|error| {
                panic!("{caller}: the other instance did not start: {error:#}")
            });
            let db = crate::db::connect_url_with(&self.inner.database.url, Some(2))
                .await
                .unwrap_or_else(|error| panic!("{caller}: the other instance's pool: {error:#}"));
            TestApp {
                inner: Arc::new(Inner {
                    router,
                    db,
                    config,
                    clock: self.inner.clock.clone(),
                    factories: self.inner.factories.clone(),
                    jar: Mutex::default(),
                    servers: Mutex::default(),
                    served: tokio::sync::OnceCell::new(),
                    state,
                    fakes: self.inner.fakes.clone(),
                    worker: Mutex::default(),
                    database: self.inner.database.clone(),
                }),
            }
        }
    }

    /// The app's state, for a function of the app or of a module that takes it
    /// (`mod_auth::links::send_invite(app.state(), ..)`). Fails the test when the router did not
    /// come from `RwfwApp::build`.
    #[track_caller]
    pub fn state(&self) -> &crate::app::AppState {
        match self.inner.state.as_ref() {
            Some(state) => state,
            None => panic!(
                "{}: the app has no state: its router did not come from RwfwApp::build",
                Location::caller()
            ),
        }
    }

    /// Give `user` the role `role` on `resource`, in the framework's table
    /// ([`Memberships::framework`](crate::authz::Memberships::framework)), with the resource's
    /// tenant, as [`Authz::grant`](crate::authz::Authz::grant) does. Fails the test for a type
    /// that keeps its memberships elsewhere: for the app's own table, the test inserts the row
    /// and, with a page already open, calls `authz.changed(..)`.
    ///
    /// ```ignore
    /// app.grant(ana.id, &vault, VaultRole::Admin).await;
    /// ```
    #[track_caller]
    pub fn grant<'a, P: crate::authz::Policy>(
        &'a self,
        user: uuid::Uuid,
        resource: &'a P,
        role: P::Role,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            // Who grants is nobody in particular: the write does not check who asks.
            let authz =
                crate::authz::Authz::new(self.state(), crate::authz::Principal::Anonymous, None);
            self.clock()
                .scope(authz.grant(self.db(), user, resource, role))
                .await
                .unwrap_or_else(|error| panic!("{caller}: grant({user}): {error:?}"));
        }
    }

    /// Make the jar a guest's (R34): a grant of `role` on `resource` to `guest@example.com`, and its
    /// access in the cookie, as if they had opened the link of the mail. A second call adds to the
    /// same cookie. The page is one with `.guests()`; signed in too, the account answers first.
    ///
    /// ```ignore
    /// app.guest(&quote, QuoteRole::Filler).await;
    /// app.get("/quotes/1/form").await.assert_ok();
    /// ```
    #[track_caller]
    pub fn guest<'a, P: crate::authz::Policy>(
        &'a self,
        resource: &'a P,
        role: P::Role,
    ) -> impl Future<Output = crate::authz::Grant> + 'a {
        self.guest_as("guest@example.com", resource, role)
    }

    /// [`guest`](Self::guest) with another email. A cookie is of one email: the grants of the one
    /// before leave it.
    #[track_caller]
    pub fn guest_as<'a, P: crate::authz::Policy>(
        &'a self,
        email: &'a str,
        resource: &'a P,
        role: P::Role,
    ) -> impl Future<Output = crate::authz::Grant> + 'a {
        use crate::authz::guests::{cookie_name, store};
        let caller = Location::caller();
        async move {
            assert!(
                self.config().guests().unwrap_or(false),
                "{caller}: guest({email}): turn the guests on: .config(\"auth.guests\", true)"
            );
            let target = store::Target::of(resource);
            if let Err(error) = target.check(self.state()) {
                panic!("{caller}: guest({email}): {error}");
            }
            let name = cookie_name(self.config());
            let token = crate::auth::random_token();
            let given = async {
                let now = crate::clock::now();
                let mut terms = store::Terms::new(role, email, now + chrono::Duration::days(30));
                terms.title = target.kind.to_string();
                let key = crate::auth::email_key(email);
                let grant = match store::lock_one(self.db(), &target, &key).await? {
                    Some(grant) => store::renew(self.db(), grant, &terms).await?,
                    None => store::insert(self.db(), &target, &terms).await?,
                };
                let old = self.cookie(name).map(|old| crate::auth::token_hash(&old));
                let new = crate::auth::token_hash(&token);
                let until = now + chrono::Duration::days(7);
                store::open(self.db(), &grant, until, &new, old.as_deref()).await?;
                Ok::<_, sea_orm::DbErr>(grant)
            };
            let grant = self
                .clock()
                .scope(given)
                .await
                .unwrap_or_else(|error| panic!("{caller}: guest({email}): {error}"));
            self.set_cookie(name, &token);
            grant
        }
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

    /// Turn a feature on or off for this app (`docs/FEATURES.md`): the next request sees it.
    pub async fn set_feature(&self, feature: crate::features::Feature, enabled: bool) {
        self.clock()
            .scope(self.state().features.set(feature, enabled, None))
            .await
            .unwrap_or_else(|error| panic!("set_feature({}): {error:#}", feature.name()));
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
    /// lasts `auth.session_ttl` seconds, a day when absent. It passed the second factor, when the
    /// person has or needs one, and was confirmed now (`rwfw_core::auth::Confirmed`):
    /// `app.travel(16.minutes())` ends the confirmation.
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
                .scope(async {
                    let mut new = crate::auth::NewSession::by("other");
                    new.confirmed = true;
                    let token =
                        crate::auth::create_session_with(self.db(), user_id, ttl, new).await?;
                    let passed = crate::auth::renew_session(self.db(), &token, true).await?;
                    passed.ok_or_else(|| anyhow::anyhow!("the session went away"))
                })
                .await
                .unwrap_or_else(|error| panic!("{caller}: sign_in({user_id}): {error:#}"));
            self.set_cookie(crate::auth::SESSION_COOKIE, &token);
        }
    }

    /// Sign in by the link mod-auth mails to `email`: ask for it, run the due jobs and post its
    /// page. It needs `auth.login_link` and an account that the link alone lets in. The limits of
    /// the request count: a second call for the same email within a minute sends no new link.
    #[track_caller]
    pub fn sign_in_by_link<'a>(&'a self, email: &'a str) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            let asked = self.post("/auth/link").form(&[("email", email)]).await;
            let status = asked.status();
            if !status.is_redirection() {
                panic!("{caller}: sign_in_by_link({email}): the request answered {status}");
            }
            self.jobs().drain().await;
            let link = self
                .mail()
                .sent()
                .iter()
                .rev()
                .find(|mail| mail.is_to(email))
                .and_then(|mail| mail.link_containing("/auth/link/"));
            let Some(link) = link else {
                panic!(
                    "{caller}: sign_in_by_link({email}): no sign-in link in the last mail to it"
                );
            };
            let path = &link[link.find("/auth/link/").unwrap_or_default()..];
            let entered = self.post(path).form(&[("_back", path)]).await;
            let status = entered.status();
            let session = format!("{}=", crate::auth::SESSION_COOKIE);
            let has_session = entered
                .headers()
                .get_all(axum::http::header::SET_COOKIE)
                .iter()
                .any(|cookie| cookie.as_bytes().starts_with(session.as_bytes()));
            if !status.is_redirection() || !has_session {
                panic!("{caller}: sign_in_by_link({email}): the link did not sign in ({status})");
            }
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

    /// Sign out as the logout does: delete the session, publish `auth.signed_out` (the live
    /// pages of the session stop) and take its cookie out of the jar.
    pub async fn sign_out(&self) {
        if let Some(token) = self.cookie(crate::auth::SESSION_COOKIE)
            && let Ok(Some(user_id)) = crate::auth::delete_session(self.db(), &token).await
            && let Some(state) = &self.inner.state
        {
            let message = crate::bus::Message::new(crate::streams::SIGNED_OUT, user_id);
            let _ = state.bus.publish(message).await;
        }
        self.remove_cookie(crate::auth::SESSION_COOKIE);
    }

    /// Serve the app on a free port of 127.0.0.1 and return its URL, for a browser, SSE or
    /// any client that needs TCP. The server stops when the app goes. Requests to it do not
    /// use the jar.
    pub async fn serve(&self) -> String {
        let server = serve(crate::client_ip::direct(self.inner.router.clone())).await;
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
        let query =
            count_sql(backend, table, columns).unwrap_or_else(|error| panic!("{caller}: {error}"));
        let row = query
            .optional(self.db())
            .await
            .unwrap_or_else(|error| panic!("{caller}: counting rows of {table}: {error}"));
        row.and_then(|row| row.try_get::<i64>("", "n").ok())
            .unwrap_or_default()
            .max(0) as u64
    }

    /// A few rows of `table`, for the message of a failed assert.
    async fn rows_hint(&self, table: &str) -> String {
        let table = Sql::identifier(table);
        let Ok(rows) = sql!("SELECT * FROM {table} LIMIT 5").all(self.db()).await else {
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
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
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
) -> Result<Sql, String> {
    let mut conditions = Vec::new();
    for (name, value) in columns {
        let column = Sql::identifier(name);
        let condition = match value {
            Value::Null => sql!("{column} IS NULL"),
            Value::Bool(flag) => sql!("{column} = {flag}"),
            Value::Number(number) => {
                let bound: sea_orm::Value = match number.as_i64() {
                    Some(integer) => integer.into(),
                    None => number.as_f64().unwrap_or_default().into(),
                };
                sql!("{column} = {bound}")
            }
            Value::String(text) => match (backend, uuid::Uuid::parse_str(text)) {
                // SeaORM keeps a uuid as 16 bytes in SQLite; raw SQL may have kept the text.
                (DatabaseBackend::Sqlite, Ok(id)) => {
                    let bytes = id.as_bytes().to_vec();
                    let text = id.to_string();
                    sql!("({column} = {bytes} OR {column} = {text})")
                }
                (DatabaseBackend::Postgres, Ok(id)) => {
                    let text = id.to_string();
                    sql!("CAST({column} AS TEXT) = {text}")
                }
                (DatabaseBackend::Postgres, Err(_)) => sql!("CAST({column} AS TEXT) = {text}"),
                _ => sql!("{column} = {text}"),
            },
            Value::Array(_) | Value::Object(_) => {
                return Err(format!(
                    "\"{name}\": compare strings, numbers, booleans or null, not {value}"
                ));
            }
        };
        conditions.push(condition);
    }
    let table = Sql::identifier(table);
    let mut query = sql!("SELECT COUNT(*) AS n FROM {table}");
    if !conditions.is_empty() {
        let conditions = Sql::join(conditions, " AND ");
        query.push(sql!(" WHERE {conditions}"));
    }
    Ok(query)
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

    fn counted(backend: DatabaseBackend, values: Value) -> (String, usize) {
        let Value::Object(columns) = values else {
            unreachable!()
        };
        let statement = count_sql(backend, "blog_posts", &columns)
            .unwrap()
            .statement(backend)
            .unwrap();
        (
            statement.sql,
            statement.values.map_or(0, |values| values.0.len()),
        )
    }

    #[test]
    fn count_sql_binds_every_value() {
        let (query, binds) = counted(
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
        let (query, binds) = counted(DatabaseBackend::Sqlite, json!({"id": id.to_string()}));
        assert_eq!(
            query,
            "SELECT COUNT(*) AS n FROM \"blog_posts\" WHERE (\"id\" = ? OR \"id\" = ?)"
        );
        assert_eq!(binds, 2);
        let (query, _) = counted(DatabaseBackend::Postgres, json!({"id": id.to_string()}));
        assert!(query.ends_with("CAST(\"id\" AS TEXT) = $1"), "{query}");
    }

    #[test]
    fn arrays_are_refused_and_tables_are_quoted() {
        let columns = json!({"tags": ["a"]});
        let Value::Object(columns) = columns else {
            unreachable!()
        };
        assert!(count_sql(DatabaseBackend::Sqlite, "t", &columns).is_err());
        let rendered = |name| {
            Sql::identifier(name)
                .statement(DatabaseBackend::Sqlite)
                .unwrap()
                .sql
        };
        assert_eq!(rendered("billing.invoices"), "\"billing\".\"invoices\"");
        assert_eq!(rendered("a\"b"), "\"a\"\"b\"");
    }
}
