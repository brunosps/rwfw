//! The error pages (R38, stage B): an error answer for a browser is an HTML page with a stable
//! code, and JSON, text and fragments stay as they were. The app runs in the test harness, with
//! a module of its own whose routes fail in each way.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::{CurrentUser, require_permission};
use rwfw_core::config::{AppConfig, STRICT_CONTENT_SECURITY_POLICY};
use rwfw_core::error::AppError;
use rwfw_core::i18n::LocaleResolver;
use rwfw_core::migration::MigrationReport;
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse};
use rwfw_core::view::View;
use rwfw_macros::input;
use serde_json::json;
use sha2::{Digest, Sha256};
use validator::Validate;

#[input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
struct Big {
    #[allow(dead_code)]
    text: String,
}

struct Ep;

type Fail = Result<&'static str, AppError>;

#[async_trait::async_trait]
impl Module for Ep {
    fn name(&self) -> &str {
        "ep"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route(
                declare("/not_found"),
                get(|| async { Fail::Err(AppError::NotFound("gone".into())) }),
            )
            .route(
                declare("/unauthorized"),
                get(|| async { Fail::Err(AppError::Unauthorized("invalid_password".into())) }),
            )
            .route(
                declare("/forbidden"),
                get(|| async { Fail::Err(AppError::Forbidden("Missing permission: x".into())) }),
            )
            .route(
                declare("/bad_request"),
                get(|| async { Fail::Err(AppError::BadRequest("bad".into())) }),
            )
            .route(
                declare("/conflict"),
                get(|| async { Fail::Err(AppError::Conflict("busy".into())) }),
            )
            .route(
                declare("/conflict_post"),
                post(|| async { Fail::Err(AppError::Conflict("busy".into())) }),
            )
            .route(
                declare("/validation"),
                get(|| async {
                    Fail::Err(AppError::Validation(
                        [("name".to_string(), vec!["required".to_string()])].into(),
                    ))
                }),
            )
            .route(
                declare("/too_large"),
                get(|| async { Fail::Err(AppError::PayloadTooLarge("big".into())) }),
            )
            .route(
                declare("/rate"),
                get(|| async {
                    Fail::Err(AppError::too_many_requests(Some(Duration::from_secs(30))))
                }),
            )
            .route(
                declare("/unavailable"),
                get(|| async {
                    Fail::Err(AppError::Unavailable {
                        retry_after: Some(Duration::from_secs(5)),
                    })
                }),
            )
            .route(
                declare("/bad_gateway"),
                get(|| async { Fail::Err(AppError::BadGateway("upstream".into())) }),
            )
            .route(
                declare("/internal"),
                get(|| async { Fail::Err(AppError::Internal(anyhow::anyhow!("secret detail"))) }),
            )
            .route(
                declare("/public"),
                get(|| async {
                    Fail::Err(
                        AppError::public(StatusCode::CONFLICT, "project_archived")
                            .message("The project is archived.")
                            .details(json!({ "managers": ["Ana", "Bruno"] })),
                    )
                }),
            )
            .route(
                declare("/html403"),
                get(|| async { (StatusCode::FORBIDDEN, Html("<p>mine</p>")) }),
            )
            .route(declare("/bare404"), get(|| async { StatusCode::NOT_FOUND }))
            .route(
                declare("/cached404"),
                get(|| async { (StatusCode::NOT_FOUND, [("cache-control", "max-age=60")]) }),
            )
            .route(
                declare("/stored404"),
                get(|| async {
                    (
                        [("cache-control", "public, max-age=60")],
                        AppError::NotFound("gone".into()),
                    )
                }),
            )
            .route(declare("/get_only"), get(|| async { "ok" }))
            .route(declare("/post_only"), post(|| async { "ok" }))
            .route(declare("/page"), get(page))
            .route(declare("/input"), post(|_: Big| async { "ok" }))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[("page.html.j2", "<p>{{ \"zzz\" | duration_ms }}</p>")]
    }
}

async fn page(v: View) -> Response {
    v.render("ep/page", json!({}))
}

async fn migrate(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Ep)];
    let report = rwfw_core::migration::run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn app_builder(config: AppConfig, web: Option<PathBuf>) -> RwfwApp {
    let app = RwfwApp::new(config).module(Box::new(Ep));
    match web {
        Some(web) => app.web_root(web),
        None => app,
    }
}

async fn boot_with(builder: TestAppBuilder, web: Option<PathBuf>) -> TestApp {
    builder
        .boot(
            async move |config| app_builder(config, web).build().await,
            migrate,
        )
        .await
}

async fn boot() -> TestApp {
    boot_with(TestApp::builder(), None).await
}

/// A `web/` folder with these templates (`name`, source), one per call.
fn web(files: &[(&str, &str)]) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rwfw_error_pages_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    for (name, source) in files {
        let path = dir.join("templates").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    dir
}

async fn html(app: &TestApp, path: &str) -> TestResponse {
    app.get(path).header("accept", "text/html").send().await
}

fn is_html(response: &TestResponse) -> bool {
    response
        .header("content-type")
        .is_some_and(|value| value.starts_with("text/html"))
}

const STATUSES: [(&str, u16, &str, &str); 11] = [
    ("/ep/not_found", 404, "not_found", "Page not found"),
    ("/ep/unauthorized", 401, "unauthorized", "Sign in"),
    ("/ep/forbidden", 403, "forbidden", "Access denied"),
    (
        "/ep/bad_request",
        400,
        "bad_request",
        "Something is not right",
    ),
    ("/ep/conflict", 409, "conflict", "This changed"),
    (
        "/ep/validation",
        422,
        "validation",
        "Something is not right",
    ),
    ("/ep/too_large", 413, "too_large", "Too large"),
    ("/ep/rate", 429, "rate_limited", "Too many attempts"),
    (
        "/ep/unavailable",
        503,
        "unavailable",
        "Temporarily unavailable",
    ),
    (
        "/ep/bad_gateway",
        502,
        "bad_gateway",
        "Temporarily unavailable",
    ),
    ("/ep/internal", 500, "internal", "Something went wrong"),
];

#[tokio::test]
async fn every_status_is_a_page_for_a_browser_and_json_with_its_code_for_the_rest() {
    let app = boot().await;
    for (path, status, code, title) in STATUSES {
        let page = html(&app, path).await;
        assert_eq!(page.status().as_u16(), status, "{path}");
        assert!(is_html(&page), "{path}: {:?}", page.header("content-type"));
        let text = page.text();
        assert!(text.contains(title), "{path}: {text}");
        assert!(text.contains("<html lang=\"en\">"), "{path}: {text}");
        assert!(text.contains(&format!(">{status}<")), "{path}: {text}");
        assert!(!text.contains("secret detail"), "{path}: {text}");

        for json in [
            app.get(path).accept_json().send().await,
            app.get(path).send().await,
        ] {
            assert_eq!(json.status().as_u16(), status, "{path}");
            assert!(
                json.header("content-type")
                    .is_some_and(|value| value.starts_with("application/json")),
                "{path}"
            );
            assert_eq!(json.json_value()["code"], code, "{path}");
        }
    }
}

/// The page may show who is signed in, and a shared cache keeps a 404 when nothing says not to.
#[tokio::test]
async fn the_page_is_not_cached_unless_the_app_says_so() {
    let app = boot().await;
    for path in ["/ep/not_found", "/ep/bare404", "/ep/internal"] {
        let page = html(&app, path).await;
        assert_eq!(page.header("cache-control"), Some("no-store"), "{path}");
    }
    let page = html(&app, "/ep/cached404").await;
    assert!(is_html(&page));
    assert_eq!(page.header("cache-control"), Some("max-age=60"));
}

#[tokio::test]
async fn an_error_a_cache_may_keep_says_what_it_varies_by() {
    let app = boot().await;
    let varies = |response: &TestResponse| {
        response
            .headers()
            .get_all("vary")
            .iter()
            .any(|value| value == "Accept, Turbo-Frame, X-Rwfw-Refresh, X-Rwfw-Block")
    };
    let page = html(&app, "/ep/stored404").await;
    assert!(is_html(&page) && varies(&page), "{:?}", page.headers());
    let json = app.get("/ep/stored404").accept_json().send().await;
    assert_eq!(json.json_value()["code"], "not_found");
    assert!(varies(&json), "{:?}", json.headers());
    // Without a `Cache-Control`, a cache may keep a 404; and the empty 404 is a page for others.
    for path in ["/ep/not_found", "/ep/cached404", "/nowhere"] {
        let other = app.get(path).accept_json().send().await;
        assert!(varies(&other), "{path}: {:?}", other.headers());
    }
    // A page that is never stored, and a path no request gets a page for.
    assert!(!varies(&html(&app, "/ep/not_found").await));
    let asset = app.get("/assets/none.js").accept_json().send().await;
    assert!(!varies(&asset), "{:?}", asset.headers());
}

#[tokio::test]
async fn the_page_keeps_the_wait_of_a_429_and_a_503() {
    let app = boot().await;
    let limited = html(&app, "/ep/rate").await;
    assert_eq!(limited.header("retry-after"), Some("30"));
    let busy = html(&app, "/ep/unavailable").await;
    assert_eq!(busy.header("retry-after"), Some("5"));
}

#[tokio::test]
async fn what_is_not_the_apps_own_to_say_stays_off_the_page() {
    let app = boot().await;
    let unauthorized = html(&app, "/ep/unauthorized").await.text();
    assert!(!unauthorized.contains("invalid_password"), "{unauthorized}");
    let forbidden = html(&app, "/ep/forbidden").await.text();
    assert!(!forbidden.contains("Missing permission"), "{forbidden}");
    // The JSON keeps both: it is what a client reads.
    let json = app.get("/ep/unauthorized").accept_json().send().await;
    assert_eq!(json.json_value()["error"], "invalid_password");
    let json = app.get("/ep/forbidden").accept_json().send().await;
    assert_eq!(json.json_value()["error"], "Missing permission: x");
}

#[tokio::test]
async fn the_apps_own_error_brings_its_sentence_and_its_details() {
    let app = boot().await;
    let page = html(&app, "/ep/public").await;
    assert_eq!(page.status(), StatusCode::CONFLICT);
    assert!(
        page.text().contains("The project is archived."),
        "{}",
        page.text()
    );

    let json = app
        .get("/ep/public")
        .accept_json()
        .send()
        .await
        .json_value();
    assert_eq!(json["code"], "project_archived");
    assert_eq!(json["error"], "The project is archived.");
    assert_eq!(json["details"]["managers"][1], "Bruno");

    // The details are in the context, for the app's template.
    let web = web(&[(
        "errors/default.html.j2",
        "{{ status }}|{{ code }}|{{ message }}|{% if details %}{{ details.managers | join(',') }}{% endif %}",
    )]);
    let app = boot_with(TestApp::builder(), Some(web)).await;
    let page = html(&app, "/ep/public").await;
    assert_eq!(
        page.text(),
        "409|project_archived|The project is archived.|Ana,Bruno"
    );
    // Another error has neither.
    let page = html(&app, "/ep/unauthorized").await;
    assert_eq!(page.text(), "401|unauthorized||");
}

#[tokio::test]
async fn a_turbo_form_gets_the_page_and_a_frame_keeps_the_answer_of_before() {
    let app = boot().await;
    let form = app
        .post("/ep/conflict_post")
        .accept_turbo_stream()
        .body("a=1", "application/x-www-form-urlencoded")
        .send()
        .await;
    assert_eq!(form.status(), StatusCode::CONFLICT);
    assert!(is_html(&form), "{:?}", form.header("content-type"));
    assert!(form.text().contains("This changed"), "{}", form.text());

    let frame = app
        .get("/ep/not_found")
        .header("accept", "text/html")
        .turbo_frame("results")
        .send()
        .await;
    assert_eq!(frame.status(), StatusCode::NOT_FOUND);
    assert_eq!(frame.json_value()["code"], "not_found");
    let refresh = app
        .get("/ep/not_found")
        .header("accept", "text/html")
        .blocks(&["a"])
        .send()
        .await;
    assert_eq!(refresh.json_value()["code"], "not_found");
}

#[tokio::test]
async fn a_precognitive_request_and_a_json_body_keep_the_json() {
    let app = boot().await;
    let precognitive = app
        .get("/ep/not_found")
        .header("accept", "text/html")
        .header("precognition", "true")
        .send()
        .await;
    assert_eq!(precognitive.json_value()["code"], "not_found");
    let api = app
        .get("/api/nothing")
        .header("accept", "text/html")
        .send()
        .await;
    assert_eq!(api.status(), StatusCode::NOT_FOUND);
    assert!(!is_html(&api));
}

#[tokio::test]
async fn head_gets_the_status_and_the_headers_without_a_body_and_a_405_keeps_allow() {
    let app = boot().await;
    let head = app
        .request(Method::HEAD, "/ep/rate")
        .header("accept", "text/html")
        .send()
        .await;
    assert_eq!(head.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(is_html(&head));
    assert_eq!(head.header("retry-after"), Some("30"));
    assert!(head.bytes().is_empty());
    // The length is the page's, which a GET gets.
    let length = html(&app, "/ep/rate").await.bytes().len().to_string();
    assert_eq!(head.header("content-length"), Some(length.as_str()));

    let wrong = app
        .post("/ep/get_only")
        .accept_turbo_stream()
        .body("a=1", "application/x-www-form-urlencoded")
        .send()
        .await;
    assert_eq!(wrong.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(is_html(&wrong));
    assert!(
        wrong
            .header("allow")
            .is_some_and(|allow| allow.contains("GET"))
    );
    assert!(wrong.text().contains("Not allowed"), "{}", wrong.text());

    let wrong = html(&app, "/ep/post_only").await;
    assert_eq!(wrong.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(
        wrong
            .header("allow")
            .is_some_and(|allow| allow.contains("POST"))
    );
}

#[tokio::test]
async fn a_router_404_with_no_body_is_a_page_and_an_asset_stays_empty() {
    let app = boot().await;
    let missing = html(&app, "/nowhere").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(is_html(&missing));
    assert!(
        missing.text().contains("Page not found"),
        "{}",
        missing.text()
    );
    // A handler's bare status is the same.
    let bare = html(&app, "/ep/bare404").await;
    assert!(is_html(&bare), "{:?}", bare.header("content-type"));

    for path in ["/assets/x.css", "/vendor/x.js"] {
        let asset = html(&app, path).await;
        assert_eq!(asset.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(asset.bytes().is_empty(), "{path}");
        assert!(!is_html(&asset), "{path}");
    }
}

#[tokio::test]
async fn an_answer_that_is_html_already_is_not_changed() {
    let app = boot().await;
    let own = html(&app, "/ep/html403").await;
    assert_eq!(own.status(), StatusCode::FORBIDDEN);
    assert_eq!(own.text(), "<p>mine</p>");
}

#[tokio::test]
async fn the_apps_template_for_the_status_wins_and_its_default_serves_the_rest() {
    let web = web(&[
        (
            "errors/404.html.j2",
            "custom404 {{ status }} {{ code }} {{ title }}",
        ),
        (
            "errors/default.html.j2",
            "default {{ status }} {{ locale }} {{ app_title }} [{{ csrf_token }}] [{% if auth %}user{% endif %}]",
        ),
    ]);
    let app = boot_with(TestApp::builder(), Some(web)).await;
    assert_eq!(
        html(&app, "/ep/not_found").await.text(),
        "custom404 404 not_found Page not found"
    );
    assert_eq!(
        html(&app, "/nowhere").await.text(),
        "custom404 404 not_found Page not found"
    );
    let other = html(&app, "/ep/conflict").await;
    assert_eq!(other.status(), StatusCode::CONFLICT);
    // `csrf_token` never reaches the page; the props gave `auth`, empty for nobody.
    assert_eq!(
        other.text(),
        format!("default 409 en {} [] []", app.config().app_title())
    );
}

#[tokio::test]
async fn the_back_link_is_the_page_before_when_it_is_of_this_site() {
    let app = boot().await;
    // The template escapes the slashes of an attribute.
    let has = |page: &TestResponse, link: &str| page.text().replace("&#x2f;", "/").contains(link);

    // The same site.
    let same = app
        .get("/ep/not_found")
        .header("accept", "text/html")
        .from("/ep/other")
        .send()
        .await;
    assert!(has(&same, r#"href="/ep/other""#), "{}", same.text());
    assert!(same.text().contains("Go back"));

    // Another site.
    let other = app
        .get("/ep/not_found")
        .header("accept", "text/html")
        .header("referer", "https://evil.example/ep/other")
        .send()
        .await;
    assert!(!other.text().contains("Go back"), "{}", other.text());
    assert!(other.text().contains(r#"href="/""#));

    // A GET to the URL that failed.
    let itself = app
        .get("/ep/not_found")
        .header("accept", "text/html")
        .from("/ep/not_found")
        .send()
        .await;
    assert!(!itself.text().contains("Go back"), "{}", itself.text());

    // A POST to it: the form's page is where to go back to.
    let post = app
        .post("/ep/conflict_post")
        .accept_turbo_stream()
        .from("/ep/conflict_post")
        .body("a=1", "application/x-www-form-urlencoded")
        .send()
        .await;
    assert!(has(&post, r#"href="/ep/conflict_post""#), "{}", post.text());
}

#[tokio::test]
async fn the_csrf_refusal_is_text_for_the_browser_a_page_for_a_page_and_json_for_json() {
    let app = boot().await;
    let plain = app
        .post("/ep/conflict_post")
        .without_csrf()
        .body("a=1", "application/x-www-form-urlencoded")
        .send()
        .await;
    assert_eq!(plain.status(), StatusCode::FORBIDDEN);
    assert!(
        plain
            .header("content-type")
            .is_some_and(|value| value.starts_with("text/plain"))
    );
    assert!(plain.text().starts_with("CSRF"), "{}", plain.text());

    let page = app
        .post("/ep/conflict_post")
        .without_csrf()
        .header("accept", "text/html")
        .body("a=1", "application/x-www-form-urlencoded")
        .send()
        .await;
    assert_eq!(page.status(), StatusCode::FORBIDDEN);
    assert!(is_html(&page));
    assert!(page.text().contains("Page expired"), "{}", page.text());
    assert!(!page.text().contains("<form"), "{}", page.text());

    let json = app
        .post("/ep/conflict_post")
        .without_csrf()
        .accept_json()
        .body("a=1", "application/x-www-form-urlencoded")
        .send()
        .await;
    assert_eq!(json.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        json.json_value(),
        json!({ "error": "CSRF token missing or invalid", "code": "csrf" })
    );
}

#[tokio::test]
async fn a_body_over_the_limit_is_a_413_in_the_method_override_and_in_input() {
    let app = boot().await;
    let big = "a".repeat(3 * 1024 * 1024);

    // The form: `method_override` reads it first.
    let form = app
        .post("/ep/conflict_post")
        .accept_turbo_stream()
        .body(format!("a={big}"), "application/x-www-form-urlencoded")
        .send()
        .await;
    assert_eq!(form.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(is_html(&form));
    assert!(form.text().contains("Too large"), "{}", form.text());

    // The JSON of an `#[input]`: the rejection of the body is an `AppError::PayloadTooLarge`.
    let input = app
        .post("/ep/input")
        .body(json!({ "text": big }).to_string(), "application/json")
        .send()
        .await;
    assert_eq!(input.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(input.json_value()["code"], "too_large");
    assert!(input.json_value()["error"].is_string());
}

#[tokio::test]
async fn the_413_of_a_form_speaks_the_locale_of_the_request() {
    let app = TestApp::builder()
        .boot(
            async |config| {
                let resolver = LocaleResolver::new().from_request(|parts| {
                    let tag = parts.headers.get("x-lang")?;
                    tag.to_str().ok().map(str::to_string)
                });
                app_builder(config, None).locale(resolver).build().await
            },
            migrate,
        )
        .await;
    let big = format!("a={}", "a".repeat(3 * 1024 * 1024));
    let page = app
        .post("/ep/conflict_post")
        .header("accept", "text/html")
        .header("x-lang", "pt-BR")
        .body(big, "application/x-www-form-urlencoded")
        .send()
        .await;
    assert_eq!(page.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(page.header("content-language"), Some("pt-BR"));
    assert!(page.text().contains("Grande demais"), "{}", page.text());
}

#[tokio::test]
async fn a_template_error_in_development_keeps_its_diagnosis() {
    // The harness sets the env to `test` after the builder's overrides, so the app sets it.
    let app = TestApp::builder()
        .boot(
            async |config| {
                let config = config.with_override("env", "development")?;
                app_builder(config, None).build().await
            },
            migrate,
        )
        .await;
    let page = html(&app, "/ep/page").await;
    assert_eq!(page.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let text = page.text();
    assert!(text.contains("Template error"), "{text}");
    assert!(text.contains("duration"), "{text}");
}

#[tokio::test]
async fn a_page_that_does_not_render_falls_to_the_fixed_one_and_logs() {
    let web = web(&[("errors/default.html.j2", "{{ \"zzz\" | duration_ms }}")]);
    let (logs, _guard) = Logs::capture();
    let app = boot_with(TestApp::builder(), Some(web)).await;
    let page = html(&app, "/ep/conflict").await;
    assert_eq!(page.status(), StatusCode::CONFLICT);
    assert!(is_html(&page));
    let text = page.text();
    assert!(
        text.contains("<h1>409</h1>") && text.contains("Conflict"),
        "{text}"
    );
    assert!(!text.contains("zzz"), "{text}");
    let line = logs.line("the error page did not render");
    assert!(
        line.contains("ERROR") && line.contains("rwfw::view"),
        "{line}"
    );
}

#[tokio::test]
async fn without_error_pages_everything_is_as_before() {
    let app = TestApp::builder().config("app.error_pages", false);
    let app = boot_with(app, None).await;
    let json = html(&app, "/ep/not_found").await;
    assert!(!is_html(&json));
    assert_eq!(json.json_value()["code"], "not_found");
    let missing = html(&app, "/nowhere").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(missing.bytes().is_empty());
}

/// What `map_router` does with the answer, inside the layer.
async fn rebuild(request: Request, next: Next) -> Response {
    let wants_html_body = request.headers().contains_key("x-own-html");
    let response = next.run(request).await;
    if response.status() != StatusCode::NOT_FOUND {
        return response;
    }
    let (mut parts, _body) = response.into_parts();
    parts.headers.remove("content-length");
    if wants_html_body {
        parts
            .headers
            .insert("content-type", "text/html".parse().unwrap());
        Response::from_parts(parts, axum::body::Body::from("<p>the app's own 404</p>"))
    } else {
        parts
            .headers
            .insert("content-type", "application/json".parse().unwrap());
        Response::from_parts(parts, axum::body::Body::from(r#"{"own":true}"#))
    }
}

#[tokio::test]
async fn an_app_layer_inside_the_page_layer_keeps_its_html_and_its_json_gets_the_page() {
    let app = TestApp::builder()
        .boot(
            async |config| {
                app_builder(config, None)
                    .build_app()
                    .await?
                    .map_router(|router| router.layer(axum::middleware::from_fn(rebuild)))
                    .into_router()
            },
            migrate,
        )
        .await;
    let own = app
        .get("/ep/not_found")
        .header("accept", "text/html")
        .header("x-own-html", "1")
        .send()
        .await;
    assert_eq!(own.text(), "<p>the app's own 404</p>");

    // JSON built on the answer's parts still has its mark: the framework's page replaces it.
    let json = html(&app, "/ep/not_found").await;
    assert!(is_html(&json));
    assert!(json.text().contains("Page not found"), "{}", json.text());
    // And without HTML in the `Accept`, the layer's JSON is what a client gets.
    let api = app.get("/ep/not_found").accept_json().send().await;
    assert_eq!(api.json_value(), json!({ "own": true }));
}

#[tokio::test]
async fn the_page_gets_the_csp_with_the_hash_of_its_import_map() {
    let web = web(&[
        (
            "layouts/base.html.j2",
            "<html><head>{{ importmap() }}</head><body>{% block body %}{% endblock %}</body></html>",
        ),
        (
            "errors/default.html.j2",
            "{% extends \"layouts/base.html.j2\" %}{% block body %}{{ title }}{% endblock %}",
        ),
    ]);
    let app = boot_with(
        TestApp::builder().config(
            "security.content_security_policy",
            STRICT_CONTENT_SECURITY_POLICY,
        ),
        Some(web),
    )
    .await;
    for path in ["/ep/not_found", "/nowhere"] {
        let page = html(&app, path).await;
        assert_eq!(page.status(), StatusCode::NOT_FOUND, "{path}");
        let text = page.text();
        let open = "<script type=\"importmap\" data-turbo-track=\"reload\">";
        let start = text
            .find(open)
            .unwrap_or_else(|| panic!("{path}: no import map: {text}"))
            + open.len();
        let end = start + text[start..].find("</script>").expect("the script closes");
        let hash = base64::engine::general_purpose::STANDARD
            .encode(Sha256::digest(text[start..end].as_bytes()));
        let csp = page
            .header("content-security-policy")
            .unwrap_or_else(|| panic!("{path}: no CSP"));
        assert!(csp.contains(&format!("'sha256-{hash}'")), "{path}: {csp}");
        // The headers of the answer before are still there.
        assert!(page.header("x-content-type-options").is_some(), "{path}");
    }
}

#[tokio::test]
async fn the_page_gets_the_configured_csp_when_it_has_no_import_map() {
    let app = TestApp::builder().config(
        "security.content_security_policy",
        STRICT_CONTENT_SECURITY_POLICY,
    );
    let app = boot_with(app, None).await;
    let page = html(&app, "/ep/not_found").await;
    assert_eq!(
        page.header("content-security-policy"),
        Some(STRICT_CONTENT_SECURITY_POLICY)
    );
}

#[derive(Clone, Default)]
struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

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

    #[track_caller]
    fn line(&self, needle: &str) -> String {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        match text.lines().find(|line| line.contains(needle)) {
            Some(line) => line.to_string(),
            None => panic!("no log line has `{needle}`:\n{text}"),
        }
    }
}

#[tokio::test]
async fn the_page_says_its_language() {
    // The locale of the page is the response's `Locale` extension (the locale layer's) or, without
    // it, `app.locale`: here the second, so the test does not wait for the layer.
    let app = TestApp::builder().config("app.locale", "pt-BR");
    let app = boot_with(app, None).await;
    for path in ["/ep/not_found", "/nowhere"] {
        let page = html(&app, path).await;
        assert_eq!(page.header("content-language"), Some("pt-BR"), "{path}");
        assert!(page.text().contains("<html lang=\"pt-BR\">"), "{path}");
    }
    let english = boot().await;
    let page = html(&english, "/ep/not_found").await;
    assert_eq!(page.header("content-language"), Some("en"));
}

/// `x-test-user: perm1,perm2` signs a user in for the request.
async fn test_user(mut request: Request, next: Next) -> Response {
    if let Some(permissions) = request
        .headers()
        .get("x-test-user")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(',').map(str::to_string).collect::<Vec<_>>())
    {
        request.extensions_mut().insert(
            CurrentUser::new(uuid::Uuid::nil(), "Ana", "ana@example.test").permissions(permissions),
        );
    }
    next.run(request).await
}

#[tokio::test]
async fn require_permission_refuses_with_a_page_or_with_json_and_its_code() {
    let app = TestApp::builder()
        .boot(
            async |config| {
                let app = app_builder(config, None).build_app().await?;
                let state = app.state().clone();
                app.map_router(|router| {
                    router.route(
                        "/guarded",
                        get(|| async { "in" })
                            .layer(axum::middleware::from_fn_with_state(
                                state,
                                |state: State<AppState>, request: Request, next: Next| {
                                    require_permission(state, request, next, "ep.see")
                                },
                            ))
                            .layer(axum::middleware::from_fn(test_user)),
                    )
                })
                .into_router()
            },
            migrate,
        )
        .await;

    let page = app
        .get("/guarded")
        .header("accept", "text/html")
        .header("x-test-user", "ep.other")
        .send()
        .await;
    assert_eq!(page.status(), StatusCode::FORBIDDEN);
    assert!(is_html(&page), "{:?}", page.header("content-type"));
    assert!(page.text().contains("Access denied"), "{}", page.text());

    let json = app
        .get("/guarded")
        .accept_json()
        .header("x-test-user", "ep.other")
        .send()
        .await;
    assert_eq!(json.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        json.json_value(),
        json!({ "error": "Forbidden", "code": "forbidden" })
    );

    let allowed = app
        .get("/guarded")
        .header("x-test-user", "ep.see")
        .send()
        .await;
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(allowed.text(), "in");
}

#[tokio::test]
async fn a_body_the_input_cannot_read_is_a_page_or_json_with_its_code() {
    let app = boot().await;
    let page = app
        .post("/ep/input")
        .header("accept", "text/html")
        .body("text=a", "text/plain")
        .send()
        .await;
    assert_eq!(page.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(is_html(&page), "{:?}", page.header("content-type"));
    assert!(
        page.text().contains("Format not accepted"),
        "{}",
        page.text()
    );

    let json = app
        .post("/ep/input")
        .accept_json()
        .body("text=a", "text/plain")
        .send()
        .await;
    assert_eq!(json.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(
        json.json_value(),
        json!({ "error": "Expected a form or JSON body", "code": "unsupported_media_type" })
    );
}
