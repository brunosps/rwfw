//! Shared integration-test harness: spawns the real RWFW app on an ephemeral
//! port and exposes a cookie-aware `reqwest` client.
//!
//! DB-gated via `RWFW_TEST_DATABASE_URL`; when unset, `TestApp::spawn()` returns
//! `None` and tests should skip — keeping a plain `cargo test` (no DB) green.

#![allow(dead_code)]

use std::sync::Arc;

use rwfw_core::config::AppConfig;
use sea_orm::DatabaseConnection;

pub struct TestApp {
    pub base_url: String,
    pub client: reqwest::Client,
    pub jar: Arc<reqwest::cookie::Jar>,
    pub db: DatabaseConnection,
}

impl TestApp {
    /// Spawn the full application against the test database (running migrations
    /// first). Returns `None` (skip) when `RWFW_TEST_DATABASE_URL` is unset.
    pub async fn spawn() -> Option<TestApp> {
        Self::spawn_with(|config| config).await
    }

    /// Like [`TestApp::spawn`], but lets the test adjust the config first (for
    /// example with `AppConfig::with_override`).
    pub async fn spawn_with(configure: impl FnOnce(AppConfig) -> AppConfig) -> Option<TestApp> {
        let db_url = test_db_url().await;

        // The rate limits count in this app's memory: the database here outlives the run, and
        // the system clock does not move back, so keys in `rwfw_rate_limits` would refuse the
        // next run (the 429 test, the wrong password of a fixed email).
        let config = AppConfig::for_test(&db_url)
            .and_then(|config| config.with_override("limits.driver", "memory"))
            .expect("build test config");
        let config = configure(config);

        // Run migrations exactly once per test process (tests run in parallel;
        // concurrent migrations on a fresh DB would race).
        static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
        MIGRATED
            .get_or_init(|| {
                let config = config.clone();
                async move {
                    rwfw_app::run_migrations(&config)
                        .await
                        .expect("run migrations");
                }
            })
            .await;

        let db = rwfw_core::db::connect(&config).await.expect("connect db");
        let router = rwfw_app::build_router(config).await.expect("build router");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");

        // With the socket's address, as `rwfw serve`: the limits count by it.
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .expect("serve test app");
        });

        // A browser test opens its first page after the slack of "changed since" (2 s), as the
        // live tests of e2e.rs: before it, the page's stream does not know whether it missed
        // something (the bus has just started), refreshes the page, and the refresh takes away a
        // flash or a form's errors in the test's first seconds. The bus starts with the router.
        if std::env::var("RWFW_E2E").ok().as_deref() == Some("1") {
            tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
        }

        let jar = Arc::new(reqwest::cookie::Jar::default());
        let client = reqwest::Client::builder()
            .cookie_provider(jar.clone())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build reqwest client");

        Some(TestApp {
            base_url: format!("http://{addr}"),
            client,
            jar,
            db,
        })
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    pub fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.get(self.url(path))
    }

    pub fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.post(self.url(path))
    }

    pub fn delete(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.delete(self.url(path))
    }

    /// Seed an admin user (role "admin" => all permissions) and inject its
    /// session cookie into the jar. Returns the admin user id.
    pub async fn login_admin(&self) -> uuid::Uuid {
        let (user_id, token) = self.admin_session(None).await;
        let url: reqwest::Url = self.base_url.parse().unwrap();
        self.jar
            .add_cookie_str(&format!("rwfw_session={token}; Path=/"), &url);
        user_id
    }

    /// Seed an admin user and a session for it, without touching the jar (for
    /// a browser test to set the cookie). `oidc` is the provider name and the
    /// id_token of an SSO session. Returns the user id and the session token.
    pub async fn admin_session(&self, oidc: Option<(&str, &str)>) -> (uuid::Uuid, String) {
        use rwfw_core::auth::{EnsureAdminUserInput, create_session, ensure_admin_user};
        use std::sync::atomic::{AtomicU64, Ordering};

        // Unique email per call so parallel tests don't race on the user insert.
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let email = format!("admin-{}@test.local", SEQ.fetch_add(1, Ordering::Relaxed));

        let report = ensure_admin_user(
            &self.db,
            EnsureAdminUserInput {
                name: "Admin",
                email: &email,
                password: "rwfw-admin-123",
                update_password: true,
            },
        )
        .await
        .expect("ensure admin user");

        let token = create_session(
            &self.db,
            report.user_id,
            3600,
            oidc.map(|(provider, _)| provider),
            oidc.map(|(_, id_token)| id_token),
        )
        .await
        .expect("create session");

        (report.user_id, token)
    }

    /// Seed a user with a known password (for exercising the login flow).
    pub async fn seed_user(&self, email: &str, password: &str) {
        use rwfw_core::auth::{EnsureAdminUserInput, ensure_admin_user};
        ensure_admin_user(
            &self.db,
            EnsureAdminUserInput {
                name: "Test User",
                email,
                password,
                update_password: true,
            },
        )
        .await
        .expect("seed user");
    }

    /// Follow a redirect as the browser does after a form post: GET its `Location`
    /// with the cookies the redirect set (the `rwfw_flash` token included).
    pub async fn follow(&self, res: reqwest::Response) -> (String, String) {
        assert_eq!(res.status().as_u16(), 303, "expected a redirect");
        let location = res
            .headers()
            .get("location")
            .expect("location")
            .to_str()
            .unwrap()
            .to_string();
        let page = self.get(&location).send().await.expect("GET the redirect");
        (location, page.text().await.unwrap())
    }

    /// The rows of the `rwfw_flash` table, as stored (for checking what is never kept).
    pub async fn stored_flash(&self) -> Vec<String> {
        use sea_orm::{ConnectionTrait, Statement};
        self.db
            .query_all(Statement::from_string(
                self.db.get_database_backend(),
                "SELECT data FROM rwfw_flash".to_string(),
            ))
            .await
            .expect("read rwfw_flash")
            .into_iter()
            .map(|row| row.try_get::<String>("", "data").unwrap())
            .collect()
    }

    /// GET `path` and extract the CSRF token from its `<meta name="csrf-token">`,
    /// for replaying as the `X-CSRF-Token` header on a subsequent form post
    /// (what Turbo does automatically in the browser).
    pub async fn csrf_token(&self, path: &str) -> String {
        let res = self.get(path).send().await.expect("GET for csrf token");
        let status = res.status();
        let body = res.text().await.unwrap();
        extract_csrf(&body).unwrap_or_else(|| {
            panic!(
                "no csrf-token meta in {path} (status {status}); body starts: {:?}",
                body.chars().take(160).collect::<String>()
            )
        })
    }
}

fn extract_csrf(html: &str) -> Option<String> {
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker)? + marker.len();
    let rest = &html[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// The database URL for the test process: an explicit `RWFW_TEST_DATABASE_URL`
/// (e.g. Postgres in CI) when set, otherwise a process-wide temp SQLite file so
/// the suite runs with no external database. All `TestApp`s in a process share
/// it (migrations run once); unique per-call emails keep parallel tests apart.
async fn test_db_url() -> String {
    static URL: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    URL.get_or_init(|| async {
        if let Ok(url) = std::env::var("RWFW_TEST_DATABASE_URL") {
            return url;
        }
        let path = std::env::temp_dir().join(format!("rwfw_test_{}.db", std::process::id()));
        // Start from a clean DB each run.
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
        rwfw_core::db::sqlite_url_from_path(&path)
    })
    .await
    .clone()
}

/// A minimal OIDC provider on its own local port, so a test has a second site:
/// discovery, an empty JWKS, and `/authorize` and `/logout` pages. It counts
/// discovery fetches and logout visits.
pub struct MockIdp {
    pub base_url: String,
    pub discovery_hits: Arc<std::sync::atomic::AtomicUsize>,
    pub logout_hits: Arc<std::sync::atomic::AtomicUsize>,
    /// The IdP runs while this is held.
    _server: rwfw_core::testing::TestServer,
}

impl MockIdp {
    pub async fn spawn() -> MockIdp {
        use axum::response::Html;
        use axum::routing::get;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let discovery_hits = Arc::new(AtomicUsize::new(0));
        let logout_hits = Arc::new(AtomicUsize::new(0));
        let hits = (discovery_hits.clone(), logout_hits.clone());
        let server = rwfw_core::testing::serve_with(move |base_url| {
            let (discovery_hits, logout_hits) = hits;
            let document = serde_json::json!({
                "issuer": base_url,
                "authorization_endpoint": format!("{base_url}/authorize"),
                "token_endpoint": format!("{base_url}/token"),
                "jwks_uri": format!("{base_url}/jwks"),
                "end_session_endpoint": format!("{base_url}/logout"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
            });
            let discovery = move || {
                let hits = discovery_hits.clone();
                let document = document.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(document)
                }
            };
            let logout = move || {
                let hits = logout_hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Html("<h1 id=\"idp-logout\">Signed out at the IdP</h1>")
                }
            };
            axum::Router::new()
                .route("/.well-known/openid-configuration", get(discovery))
                .route(
                    "/jwks",
                    get(|| async { axum::Json(serde_json::json!({ "keys": [] })) }),
                )
                .route(
                    "/authorize",
                    get(|| async { Html("<h1 id=\"idp-authorize\">Sign in at the IdP</h1>") }),
                )
                .route("/logout", get(logout))
        })
        .await;
        let base_url = server.url().to_string();

        MockIdp {
            base_url,
            discovery_hits,
            logout_hits,
            _server: server,
        }
    }

    /// Add `auth.oidc.providers.<name>` pointing at this IdP. The client id and
    /// secret are read from env vars named in the config; `CARGO_PKG_NAME` is
    /// one cargo sets for every test run.
    pub fn configure(&self, config: AppConfig, name: &str) -> AppConfig {
        let key = format!("auth.oidc.providers.{name}");
        config
            .with_override(&format!("{key}.issuer_url"), self.base_url.as_str())
            .and_then(|c| c.with_override(&format!("{key}.display_name"), "Mock IdP"))
            .and_then(|c| c.with_override(&format!("{key}.client_id_env"), "CARGO_PKG_NAME"))
            .and_then(|c| c.with_override(&format!("{key}.client_secret_env"), "CARGO_PKG_NAME"))
            .expect("configure mock IdP provider")
    }

    pub fn discovery_hits(&self) -> usize {
        self.discovery_hits
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn logout_hits(&self) -> usize {
        self.logout_hits.load(std::sync::atomic::Ordering::SeqCst)
    }
}
