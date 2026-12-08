//! R09: `asset()` in the layout, the cache of `/assets` and `/vendor`, and the check at boot.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use common::TestApp;
use rwfw_core::app::RwfwApp;
use rwfw_core::assets::{IMMUTABLE, REVALIDATE};
use rwfw_core::config::AppConfig;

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

/// The version `asset()` put in the page for `file`: what follows `/assets/<file>?v=`.
fn version_in(page: &str, file: &str) -> String {
    let marker = format!("\"/assets/{file}?v=");
    let start = page
        .find(&marker)
        .unwrap_or_else(|| panic!("no {marker} in the page:\n{page}"))
        + marker.len();
    page[start..start + 16].to_string()
}

fn header(response: &reqwest::Response, name: &str) -> String {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn the_layout_links_its_css_and_js_with_their_version() {
    let app = app_or_skip!("the_layout_links_its_css_and_js_with_their_version");
    let page = app.get("/home").send().await.unwrap().text().await.unwrap();

    let css = version_in(&page, "app.css");
    let boot = version_in(&page, "boot.js");
    assert!(
        page.contains(&format!(
            "<link rel=\"stylesheet\" href=\"/assets/app.css?v={css}\" data-turbo-track=\"reload\">"
        )),
        "{page}"
    );
    assert!(
        page.contains(&format!(
            "<script type=\"module\" src=\"/assets/boot.js?v={boot}\" data-turbo-track=\"reload\"></script>"
        )),
        "{page}"
    );
    // Every /assets URL in the page has its version, the live-reload client's too.
    for (at, _) in page.match_indices("=\"/assets/") {
        let url = &page[at + 2..];
        let url = &url[..url.find('"').unwrap()];
        assert!(url.contains("?v="), "{url} has no version");
    }
    // The preloads name the URL the import map gives boot.js's imports, with the version.
    assert!(
        page.contains("<link rel=\"modulepreload\" href=\"/vendor/turbo.min.js?v="),
        "{page}"
    );
}

#[tokio::test]
async fn the_current_version_is_cached_for_a_year_and_any_other_revalidates() {
    let app = app_or_skip!("the_current_version_is_cached_for_a_year_and_any_other_revalidates");
    let page = app.get("/home").send().await.unwrap().text().await.unwrap();
    let version = version_in(&page, "app.css");
    let etag = format!("\"{version}\"");

    let current = app
        .get(&format!("/assets/app.css?v={version}"))
        .send()
        .await
        .unwrap();
    assert_eq!(current.status().as_u16(), 200);
    assert_eq!(header(&current, "cache-control"), IMMUTABLE);
    assert_eq!(header(&current, "etag"), etag);
    assert!(header(&current, "content-type").contains("css"));
    let body = current.text().await.unwrap();

    // A page from before a deploy asks for the old version: it gets today's file, not a 404,
    // and not for a year.
    for path in ["/assets/app.css?v=0000000000000000", "/assets/app.css"] {
        let response = app.get(path).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200, "{path}");
        assert_eq!(header(&response, "cache-control"), REVALIDATE, "{path}");
        assert_eq!(header(&response, "etag"), etag, "{path}");
        assert_eq!(response.text().await.unwrap(), body, "{path}");
    }

    let revalidated = app
        .get("/assets/app.css")
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(revalidated.status().as_u16(), 304);
    assert_eq!(header(&revalidated, "etag"), etag);
    assert!(revalidated.text().await.unwrap().is_empty());

    let changed = app
        .get("/assets/app.css")
        .header("if-none-match", "\"0000000000000000\"")
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status().as_u16(), 200);
}

#[tokio::test]
async fn vendor_without_a_version_revalidates_with_its_etag() {
    let app = app_or_skip!("vendor_without_a_version_revalidates_with_its_etag");
    let response = app.get("/vendor/turbo.min.js").send().await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(header(&response, "cache-control"), REVALIDATE);
    let etag = header(&response, "etag");
    assert_eq!(etag.len(), 18, "{etag}");

    let revalidated = app
        .get("/vendor/turbo.min.js")
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(revalidated.status().as_u16(), 304);
    assert_eq!(header(&revalidated, "cache-control"), REVALIDATE);
}

#[tokio::test]
async fn files_come_without_a_cookie() {
    let app = app_or_skip!("files_come_without_a_cookie");
    // A browser that never visited: no cookie to send, so a page would set one.
    let fresh = reqwest::Client::new();
    let page = fresh.get(app.url("/home")).send().await.unwrap();
    assert!(
        page.headers().get("set-cookie").is_some(),
        "a page sets the CSRF cookie, so the check below means something"
    );
    let version = version_in(&page.text().await.unwrap(), "app.css");

    for path in [
        format!("/assets/app.css?v={version}"),
        "/assets/app.css".to_string(),
        "/assets/boot.js".to_string(),
        "/vendor/turbo.min.js".to_string(),
        "/assets/missing.js".to_string(),
    ] {
        let response = fresh.get(app.url(&path)).send().await.unwrap();
        assert!(
            response.headers().get("set-cookie").is_none(),
            "{path} set a cookie: a public cache would hand it to the next person"
        );
    }
}

/// A web root with `templates/probe.html.j2` and `assets/app.css`.
fn web_root_with(template: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rwfw_asset_cache_{}_{n}", std::process::id()));
    std::fs::create_dir_all(dir.join("templates")).unwrap();
    std::fs::create_dir_all(dir.join("assets/brand")).unwrap();
    std::fs::write(dir.join("templates/probe.html.j2"), template).unwrap();
    std::fs::write(dir.join("assets/app.css"), "body {}").unwrap();
    std::fs::write(dir.join("assets/brand/logo.svg"), "<svg/>").unwrap();
    dir
}

/// Build the app with every module (the `route!` in the binary need their routes) and a web root
/// holding `template`.
async fn build_with(template: &str) -> anyhow::Result<axum::Router> {
    let config = AppConfig::for_test_sqlite(":memory:")?;
    let mut app = RwfwApp::new(config).web_root(web_root_with(template));
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.build().await
}

#[tokio::test]
async fn an_asset_that_is_not_there_stops_the_boot() {
    let template = "<link href=\"{{ asset('app.css') }}\">\n\
                    <link href=\"{{ asset('app.cs') }}\">\n\
                    {# {{ asset('old.css') }} #}<img src=\"{{ asset('logo.svg') }}\">";
    let error = build_with(template).await.unwrap_err().to_string();
    assert!(
        error.starts_with("asset check failed: 2 assets to fix"),
        "{error}"
    );
    assert!(
        error.contains(
            "probe.html.j2:2  asset(\"app.cs\")\n      \
             no such file under web/assets; did you mean \"app.css\"?"
        ),
        "{error}"
    );
    assert!(
        error.contains(
            "probe.html.j2:3  asset(\"logo.svg\")\n      \
             no such file under web/assets; did you mean \"brand/logo.svg\"?"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn every_asset_there_lets_the_app_boot() {
    let template = "{{ asset('app.css') }}{{ asset('brand/logo.svg') }}{{ asset(name) }}";
    let _router = build_with(template)
        .await
        .expect("every literal asset() names a file; a variable is left to the render");
}
