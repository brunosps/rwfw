//! `RwfwApp::host`: another host served from the same process with a router of its own, with
//! the app's state and `ClientIp` and none of the app's layers.

use axum::Router;
use axum::extract::State;
use axum::routing::{get, post};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::authz::VerifyAuthorized;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::testing::{TestApp, TestAppBuilder};

/// A service the host router reads from the state.
struct Greeting(&'static str);

fn content() -> Router<AppState> {
    Router::new()
        .route("/pages", get(|| async { "content" }))
        .route("/upload", post(|| async { "uploaded" }))
        .route(
            "/ip",
            get(|ip: ClientIp| async move { ip.addr().to_string() }),
        )
        .route(
            "/now",
            get(|| async { rwfw_core::clock::now().timestamp().to_string() }),
        )
        .route(
            "/language",
            get(|| async {
                let locale = rwfw_core::i18n::current().expect("a locale");
                locale.t("rwfw.locale.name")
            }),
        )
        .route(
            "/state",
            get(|State(state): State<AppState>| async move {
                let greeting = state.get::<Greeting>().expect("provided");
                format!("{}|{}", greeting.0, state.config.env())
            }),
        )
}

fn files() -> Router<AppState> {
    Router::new().route("/pages", get(|| async { "files" }))
}

fn app_routes() -> Router<AppState> {
    Router::new().route("/", get(|| async { "app" }))
}

struct Pages;

impl rwfw_core::module::Module for Pages {
    fn name(&self) -> &str {
        "pages"
    }

    fn routes(&self) -> Router<AppState> {
        app_routes()
    }
}

async fn migrate(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = run_pending_migrations(&db, &[]).await;
    let _ = db.close().await;
    report
}

fn builder() -> TestAppBuilder {
    TestApp::builder().provide(Greeting("hello"))
}

fn base(config: AppConfig) -> RwfwApp {
    RwfwApp::new(config)
        .provide(Greeting("hello"))
        .module(Box::new(Pages))
}

async fn boot() -> TestApp {
    builder()
        .boot(
            async |config| {
                base(config)
                    .host("*.cliausercontent.com", content())
                    .host("files.example.com", files())
                    .build()
                    .await
            },
            migrate,
        )
        .await
}

async fn rejected(patterns: &[&str]) -> String {
    let list: Vec<String> = patterns.iter().map(|p| p.to_string()).collect();
    let result = builder()
        .try_boot(
            async move |config| {
                let mut app = base(config);
                for pattern in &list {
                    app = app.host(pattern, files());
                }
                app.build().await
            },
            migrate,
        )
        .await;
    match result {
        Ok(_) => panic!("{patterns:?}: the app started"),
        Err(error) => format!("{error:#}"),
    }
}

#[tokio::test]
async fn the_other_host_has_none_of_the_apps_layers() {
    let app = boot().await;
    // The app itself sets the cookies and the headers this host must not get.
    let own = app.get("/pages").send().await.assert_ok();
    assert!(own.header("content-security-policy").is_some());

    let response = app
        .get("/pages")
        .header("host", "x.cliausercontent.com")
        .send()
        .await
        .assert_ok();
    assert_eq!(response.text(), "content");
    assert!(
        response
            .headers()
            .get_all("set-cookie")
            .iter()
            .next()
            .is_none()
    );
    assert!(response.header("content-security-policy").is_none());
    assert!(response.header("x-frame-options").is_none());
    assert!(response.header("x-content-type-options").is_none());

    // No CSRF token, and it passes.
    let posted = app
        .post("/upload")
        .header("host", "x.cliausercontent.com")
        .without_csrf()
        .send()
        .await
        .assert_ok();
    assert_eq!(posted.text(), "uploaded");

    // Nor the app's `/health` or its routes.
    app.get("/health")
        .header("host", "x.cliausercontent.com")
        .send()
        .await
        .assert_not_found();
}

#[tokio::test]
async fn verify_authorized_holds_on_the_other_host() {
    let app = builder()
        .boot(
            async |config| {
                let router = Router::new()
                    .route("/forgets", get(|| async { "content" }))
                    .verify_authorized();
                base(config).host("api.example.com", router).build().await
            },
            migrate,
        )
        .await;
    app.get("/forgets")
        .header("host", "api.example.com")
        .send()
        .await
        .assert_status(500);
}

#[tokio::test]
async fn the_other_host_speaks_the_apps_locale() {
    let app = builder()
        .config("app.locale", "pt-BR")
        .boot(
            async |config| {
                base(config)
                    .host("*.cliausercontent.com", content())
                    .build()
                    .await
            },
            migrate,
        )
        .await;
    let response = app
        .get("/language")
        .header("host", "x.cliausercontent.com")
        .send()
        .await
        .assert_ok();
    assert_eq!(response.text(), "Português (Brasil)");
}

#[tokio::test]
async fn the_apps_host_is_unchanged() {
    let app = boot().await;
    for host in [
        Some("studio.example.com"),
        Some("elsewhere.test"),
        Some("localhost"),
        None,
    ] {
        let mut request = app.get("/pages");
        request = match host {
            Some(host) => request.header("host", host),
            None => request.without_host(),
        };
        let response = request.send().await.assert_ok();
        assert_eq!(response.text(), "app", "{host:?}");
        assert!(
            response.header("content-security-policy").is_some(),
            "{host:?}: the app's CSP"
        );
    }
    app.get("/health")
        .header("host", "studio.example.com")
        .send()
        .await
        .assert_ok();
}

#[tokio::test]
async fn patterns_match_by_host() {
    let app = boot().await;
    let body = async |host: &str| app.get("/pages").header("host", host).send().await.text();
    assert_eq!(body("a.cliausercontent.com").await, "content");
    assert_eq!(body("a.b.cliausercontent.com").await, "content");
    assert_eq!(body("X.CliaUserContent.com:8443").await, "content");
    assert_eq!(body("cliausercontent.com").await, "app");
    assert_eq!(body("evilcliausercontent.com").await, "app");
    assert_eq!(body("cliausercontent.com.evil.test").await, "app");
    assert_eq!(body("files.example.com").await, "files");
    assert_eq!(body("FILES.example.com:443").await, "files");
    assert_eq!(body("a.files.example.com").await, "app");
    assert_eq!(body("example.com").await, "app");
}

#[tokio::test]
async fn x_forwarded_host_is_not_read() {
    let app = boot().await;
    let body = app
        .get("/pages")
        .header("x-forwarded-host", "x.cliausercontent.com")
        .send()
        .await
        .text();
    assert_eq!(body, "app");
}

#[tokio::test]
async fn the_first_pattern_wins() {
    let app = builder()
        .boot(
            async |config| {
                base(config)
                    .host("*.example.com", content())
                    .host("files.example.com", files())
                    .build()
                    .await
            },
            migrate,
        )
        .await;
    let body = app
        .get("/pages")
        .header("host", "files.example.com")
        .send()
        .await
        .text();
    assert_eq!(body, "content");
}

#[tokio::test]
async fn client_ip_works_in_a_host_handler() {
    let app = boot().await;
    let ip = app
        .get("/ip")
        .header("host", "x.cliausercontent.com")
        .send()
        .await
        .assert_ok()
        .text();
    assert_eq!(ip, "192.0.2.10");
    let forwarded = app
        .get("/ip")
        .header("host", "x.cliausercontent.com")
        .header("x-forwarded-for", "203.0.113.9")
        .from_ip("192.0.2.77")
        .send()
        .await
        .text();
    // The peer is not a trusted proxy, so the header is ignored.
    assert_eq!(forwarded, "192.0.2.77");
}

#[tokio::test]
async fn the_host_router_has_the_same_state() {
    let app = boot().await;
    let text = app
        .get("/state")
        .header("host", "x.cliausercontent.com")
        .send()
        .await
        .assert_ok()
        .text();
    assert_eq!(text, "hello|test");
}

#[tokio::test]
async fn bad_patterns_fail_the_build() {
    for pattern in [
        "http://x.com",
        "x.com:80",
        "*x.com",
        "X.COM",
        "",
        "*.",
        "a..com",
        "x.com/",
    ] {
        let error = rejected(&[pattern]).await;
        assert!(
            error.contains(&format!("host pattern `{pattern}` is not a host name")),
            "{pattern:?}: {error}"
        );
    }
    let error = rejected(&["a.example.com", "a.example.com"]).await;
    assert!(error.contains("given twice"), "{error}");
}

#[tokio::test]
async fn the_host_router_runs_in_the_apps_clock() {
    let app = boot().await;
    let at = chrono::DateTime::parse_from_rfc3339("2031-05-06T07:08:09Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    app.travel_to(at);
    app.freeze();
    let seen = app
        .get("/now")
        .header("host", "x.cliausercontent.com")
        .send()
        .await
        .assert_ok()
        .text();
    assert_eq!(seen, at.timestamp().to_string());
    app.travel(chrono::Duration::hours(1));
    let later = app
        .get("/now")
        .header("host", "x.cliausercontent.com")
        .send()
        .await
        .text();
    assert_eq!(later, (at.timestamp() + 3600).to_string());
}

/// The app's hosts declared: `studio.example.com` and `*.studio.test`, next to the content host.
async fn boot_with_app_hosts() -> TestApp {
    builder()
        .boot(
            async |config| {
                base(config)
                    .app_host("studio.example.com")
                    .app_host("*.studio.test")
                    .host("*.cliausercontent.com", content())
                    .build()
                    .await
            },
            migrate,
        )
        .await
}

#[tokio::test]
async fn a_host_that_is_not_in_the_lists_gets_421() {
    let app = boot_with_app_hosts().await;
    for host in [
        "cliausercontent.com",
        "evil.test",
        "studio.test",
        "studio.example.com.evil.test",
    ] {
        let response = app.get("/pages").header("host", host).send().await;
        assert_eq!(response.status().as_u16(), 421, "{host}");
        assert!(
            response.text().contains("421 Misdirected Request"),
            "{host}"
        );
        // None of the app's layers: no cookie, no header.
        assert!(
            response.header("content-security-policy").is_none(),
            "{host}"
        );
        assert!(
            response
                .headers()
                .get_all("set-cookie")
                .iter()
                .next()
                .is_none()
        );
    }
}

#[tokio::test]
async fn the_apps_hosts_the_ips_localhost_and_no_host_go_to_the_app() {
    let app = boot_with_app_hosts().await;
    for host in [
        Some("studio.example.com"),
        Some("STUDIO.example.com:8443"),
        Some("a.studio.test"),
        Some("10.1.2.3"),
        Some("10.1.2.3:8080"),
        Some("[::1]:8080"),
        Some("[2001:db8::7]"),
        Some("localhost"),
        Some("localhost:3000"),
        None,
    ] {
        let mut request = app.get("/pages");
        request = match host {
            Some(host) => request.header("host", host),
            None => request.without_host(),
        };
        let response = request.send().await.assert_ok();
        assert_eq!(response.text(), "app", "{host:?}");
        assert!(
            response.header("content-security-policy").is_some(),
            "{host:?}"
        );
    }
    // The other host still answers.
    let body = app
        .get("/pages")
        .header("host", "x.cliausercontent.com")
        .send()
        .await
        .text();
    assert_eq!(body, "content");
}

#[tokio::test]
async fn a_pattern_repeated_between_app_host_and_host_fails_the_build() {
    let result = builder()
        .try_boot(
            async |config| {
                base(config)
                    .app_host("a.example.com")
                    .host("a.example.com", files())
                    .build()
                    .await
            },
            migrate,
        )
        .await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("given twice"), "{error}");
    let result = builder()
        .try_boot(
            async |config| base(config).app_host("X.com").build().await,
            migrate,
        )
        .await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("is not a host name"), "{error}");
}

/// What `map_router` adds, a route or a layer, stays on the app's hosts: the other hosts and the
/// 421 are in front of it.
#[tokio::test]
async fn map_router_changes_only_the_apps_hosts() {
    let app = builder()
        .boot(
            async |config| {
                base(config)
                    .app_host("studio.example.com")
                    .host("*.cliausercontent.com", content())
                    .build_app()
                    .await?
                    .map_router(|router| {
                        router.route("/pages", get(|| async { "mapped" })).layer(
                            axum::middleware::map_response(
                                |mut response: axum::response::Response| async move {
                                    response
                                        .headers_mut()
                                        .insert("x-mapped", "1".parse().unwrap());
                                    response
                                },
                            ),
                        )
                    })
                    .into_router()
            },
            migrate,
        )
        .await;

    let response = app
        .get("/pages")
        .header("host", "a.cliausercontent.com")
        .send()
        .await;
    assert_eq!(response.text(), "content");
    assert!(response.header("x-mapped").is_none());

    let response = app.get("/pages").header("host", "evil.test").send().await;
    assert_eq!(response.status().as_u16(), 421);
    assert!(response.header("x-mapped").is_none());

    let response = app
        .get("/pages")
        .header("host", "studio.example.com")
        .send()
        .await;
    assert_eq!(response.text(), "mapped");
    assert_eq!(response.header("x-mapped"), Some("1"));
}

/// A test that asks for an absolute URL reaches the router of that URL's host, as a browser's
/// request does; an absolute-form target wins over a `Host` that says otherwise (RFC 9112).
#[tokio::test]
async fn an_absolute_url_names_the_host() {
    let app = boot().await;
    let response = app.get("http://a.cliausercontent.com/pages").send().await;
    assert_eq!(response.text(), "content");
    let response = app.get("http://files.example.com:8080/pages").send().await;
    assert_eq!(response.text(), "files");
    let response = app
        .get("http://a.cliausercontent.com/pages")
        .header("host", "files.example.com")
        .send()
        .await;
    assert_eq!(response.text(), "content");
    // A path alone is still `localhost`, the app.
    let response = app.get("/pages").send().await;
    assert_eq!(response.text(), "app");
}
