//! R07: the route table, `route()` and `route!`, and the check at boot.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use common::TestApp;
use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_macros::route;

macro_rules! app_or_skip {
    ($name:literal) => {
        match TestApp::spawn().await {
            Some(app) => app,
            None => {
                eprintln!(concat!(
                    "skipping ",
                    $name,
                    ": RWFW_TEST_DATABASE_URL not set"
                ));
                return;
            }
        }
    };
}

/// A web root with one template, `templates/probe.html.j2`.
fn web_root_with(template: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rwfw_routes_{}_{n}", std::process::id()));
    std::fs::create_dir_all(dir.join("templates")).unwrap();
    std::fs::write(dir.join("templates/probe.html.j2"), template).unwrap();
    dir
}

/// Build the app with every module, a route the app mounts itself (`/install.sh`) and a web root
/// holding `template`. The boot check only needs the database connection, not the migrations.
async fn build_with(template: &str) -> anyhow::Result<axum::Router> {
    let config = AppConfig::for_test_sqlite(":memory:")?;
    let mut app = RwfwApp::new(config)
        .web_root(web_root_with(template))
        .declare_route("/install.sh");
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.build().await
}

#[tokio::test]
async fn templates_link_to_every_kind_of_route() {
    let template = "\
        {{ route('/blog') }}\n\
        {{ route('/blog/posts/{id}/edit', id=1) }}\n\
        {{ route('/auth/sso/{provider}/start', provider='acme') }}\n\
        {{ route('/demo/counter') }}\n\
        {{ route('/health') }}\n\
        {{ route('/assets/{*path}', path='app.css') }}\n\
        {{ route('/install.sh') }}\n\
        <x-button :href=\"route('/blog/posts')\">Posts</x-button>";
    let _router = build_with(template).await.expect(
        "every link names a route: file routes, module root, hand-written, framework, declared",
    );
}

#[tokio::test]
async fn a_template_link_to_no_route_stops_the_boot() {
    let template = "<a href=\"{{ route('/blog/post/{id}', id=1) }}\">\n\
                    <a href=\"{{ route('/blog/posts/{id}') }}\">\n\
                    {# {{ route('/old/link') }} #}\n\
                    <a href=\"{{ route('/install.sh') }}\">";
    let error = build_with(template).await.unwrap_err().to_string();
    assert!(
        error.starts_with("route check failed: 2 links to fix"),
        "{error}"
    );
    assert!(
        error.contains("probe.html.j2:1  route(\"/blog/post/{id}\")"),
        "{error}"
    );
    assert!(
        error.contains("no such route; did you mean \"/blog/posts/{id}\"?"),
        "{error}"
    );
    assert!(
        error.contains("probe.html.j2:2  route(\"/blog/posts/{id}\")"),
        "{error}"
    );
    assert!(error.contains("missing parameter `id`"), "{error}");
}

#[tokio::test]
async fn a_route_the_app_mounts_after_build_needs_declaring() {
    let config = AppConfig::for_test_sqlite(":memory:").unwrap();
    let error = RwfwApp::new(config)
        .web_root(web_root_with("{{ route('/install.sh') }}"))
        .build()
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("route(\"/install.sh\")"), "{error}");

    let config = AppConfig::for_test_sqlite(":memory:").unwrap();
    let error = RwfwApp::new(config)
        .declare_route("install.sh")
        .build()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("RwfwApp::declare_route: `install.sh`: a route path starts with `/`"),
        "{error}"
    );
}

#[test]
fn the_route_macro_fills_the_path_and_the_query() {
    let id = 42;
    assert_eq!(route!("/blog/posts/{id}", id), "/blog/posts/42");
    assert_eq!(
        route!("/blog/posts/{id}/edit", id = id + 1),
        "/blog/posts/43/edit"
    );
    assert_eq!(
        route!("/auth/login", return_to = "/blog/posts?page=2&q=x"),
        "/auth/login?return_to=%2Fblog%2Fposts%3Fpage%3D2%26q%3Dx"
    );
    assert_eq!(
        route!("/auth/sso/{provider}/start", provider = "a b/c"),
        "/auth/sso/a%20b%2Fc/start"
    );
    assert_eq!(
        route!("/assets/{*path}", path = "css/app main.css"),
        "/assets/css/app%20main.css"
    );
}

#[tokio::test]
async fn the_return_to_passes_whole_between_login_and_register() {
    let app = app_or_skip!("the_return_to_passes_whole_between_login_and_register");
    let encoded = "%2Fblog%2Fposts%3Fpage%3D2%26q%3Dx";

    let login = app
        .get(&format!("/auth/login?return_to={encoded}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let to_register = format!(r#"href="/auth/register?return_to={encoded}""#);
    assert!(login.contains(&to_register), "{login}");

    let register = app
        .get(&format!("/auth/register?return_to={encoded}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        register.contains(r#"name="return_to" value="&#x2f;blog&#x2f;posts?page=2&amp;q=x""#),
        "{register}"
    );
    let to_login = format!(r#"href="/auth/login?return_to={encoded}""#);
    assert!(register.contains(&to_login), "{register}");
}

#[tokio::test]
async fn pages_keep_their_links() {
    let app = app_or_skip!("pages_keep_their_links");
    let login = app
        .get("/auth/login")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(login.contains(r#"action="/auth/login""#), "{login}");
    assert!(login.contains(r#"href="/auth/register""#), "{login}");

    let frames = app
        .get("/demo/frames?page=2")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(frames.contains(r#"href="/demo/frames?page=1""#), "{frames}");
    assert!(frames.contains(r#"href="/demo/frames?page=3""#), "{frames}");
}
