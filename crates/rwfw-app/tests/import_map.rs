//! R11: `importmap()` in the layout, its hash in the CSP, the cache of `/vendor` with `?v=`, and
//! the check at boot.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use common::TestApp;
use rwfw_core::app::RwfwApp;
use rwfw_core::assets::{AssetStore, IMMUTABLE};
use rwfw_core::config::{
    AppConfig, LEGACY_CONTENT_SECURITY_POLICY, STRICT_CONTENT_SECURITY_POLICY,
};
use rwfw_core::view::View;
use sha2::{Digest, Sha256};

const TURBO_SRI: &str = "sha384-NI8CHsRkv24yLcjakziHOUy0OgIw7LgwYbPOqGKuor2vpEPx5JrJOBoVjXzDrubd";
const MAP_OPEN: &str = "<script type=\"importmap\" data-turbo-track=\"reload\">";

fn csp(config: AppConfig, policy: &str) -> AppConfig {
    config
        .with_override("security.content_security_policy", policy)
        .expect("override CSP")
}

fn strict(config: AppConfig) -> AppConfig {
    csp(config, STRICT_CONTENT_SECURITY_POLICY)
}

macro_rules! app_or_skip {
    ($name:literal, $configure:expr) => {
        match TestApp::spawn_with($configure).await {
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

fn header(response: &reqwest::Response, name: &str) -> String {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// The text inside the page's `<script type="importmap">`.
fn map_text(page: &str) -> &str {
    let start = page
        .find(MAP_OPEN)
        .unwrap_or_else(|| panic!("no import map in the page:\n{page}"))
        + MAP_OPEN.len();
    let end = start + page[start..].find("</script>").unwrap();
    &page[start..end]
}

/// `'sha256-…'` of `text`, the CSP source that lets it run.
fn hash_source(text: &str) -> String {
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(text.as_bytes()))
    )
}

#[tokio::test]
async fn the_page_has_the_map_and_the_csp_its_hash() {
    let app = app_or_skip!("the_page_has_the_map_and_the_csp_its_hash", strict);
    let response = app.get("/auth/login").send().await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let policy = header(&response, "content-security-policy");
    let page = response.text().await.unwrap();
    let text = map_text(&page);

    assert_eq!(
        policy,
        STRICT_CONTENT_SECURITY_POLICY.replace(
            "script-src 'self'",
            &format!("script-src 'self' {}", hash_source(text))
        ),
        "the CSP lets exactly this map run"
    );
    // One map, before what the page puts in the head block and before any module.
    assert_eq!(page.matches("type=\"importmap\"").count(), 1, "{page}");
    let map_at = page.find(MAP_OPEN).unwrap();
    assert!(map_at < page.find("turbo-visit-control").unwrap(), "{page}");
    assert!(
        map_at < page.find("<script type=\"module\"").unwrap(),
        "{page}"
    );
    assert!(
        map_at < page.find("rel=\"modulepreload\"").unwrap(),
        "{page}"
    );

    let json: serde_json::Value = serde_json::from_str(text).unwrap();
    let imports = &json["imports"];
    let turbo = imports["@hotwired/turbo"].as_str().unwrap();
    let stimulus = imports["@hotwired/stimulus"].as_str().unwrap();
    assert!(turbo.starts_with("/vendor/turbo.min.js?v="), "{turbo}");
    assert!(
        stimulus.starts_with("/vendor/stimulus.min.js?v="),
        "{stimulus}"
    );
    // boot.js and the controllers import by path: the map gives those paths their version.
    assert_eq!(imports["/vendor/turbo.min.js"], turbo);
    assert_eq!(imports["/vendor/stimulus.min.js"], stimulus);
    for file in [
        "boot.js",
        "reactive.js",
        "lazy.js",
        "poll.js",
        "precognition.js",
    ] {
        let url = imports[format!("/assets/{file}")].as_str().unwrap();
        assert!(url.starts_with(&format!("/assets/{file}?v=")), "{url}");
    }
    assert_eq!(json["integrity"][turbo], TURBO_SRI);
    // The preloads load what the imports resolve to, checked against the lock.
    assert!(
        page.contains(&format!(
            "<link rel=\"modulepreload\" href=\"{turbo}\" integrity=\"{TURBO_SRI}\">"
        )),
        "{page}"
    );

    // That URL is cached for a year; the same file without the version still revalidates.
    let vendor = app.get(turbo).send().await.unwrap();
    assert_eq!(vendor.status().as_u16(), 200);
    assert_eq!(header(&vendor, "cache-control"), IMMUTABLE);

    // Another page, the same files: the same map and the same header.
    let home = app.get("/home").send().await.unwrap();
    assert_eq!(header(&home, "content-security-policy"), policy);
    assert_eq!(map_text(&home.text().await.unwrap()), text);
}

#[tokio::test]
async fn a_response_that_is_not_html_keeps_the_configured_csp() {
    let app = app_or_skip!(
        "a_response_that_is_not_html_keeps_the_configured_csp",
        strict
    );
    for path in ["/health", "/vendor/turbo.min.js", "/assets/app.css"] {
        let response = app.get(path).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200, "{path}");
        assert_eq!(
            header(&response, "content-security-policy"),
            STRICT_CONTENT_SECURITY_POLICY,
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_csp_with_unsafe_inline_stays_as_configured() {
    let app = app_or_skip!(
        "a_csp_with_unsafe_inline_stays_as_configured",
        |config| csp(config, LEGACY_CONTENT_SECURITY_POLICY)
    );
    let response = app.get("/home").send().await.unwrap();
    assert_eq!(
        header(&response, "content-security-policy"),
        LEGACY_CONTENT_SECURITY_POLICY,
        "a hash would turn 'unsafe-inline' off for the old layouts' inline scripts"
    );
    map_text(&response.text().await.unwrap());
}

/// A web root with `templates/probe.html.j2` holding `template`, `assets/main.js`, and
/// `vendor.lock` holding `lock` when there is one.
fn web_root_with(template: &str, lock: Option<&str>) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rwfw_import_map_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("templates")).unwrap();
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
    std::fs::write(dir.join("templates/probe.html.j2"), template).unwrap();
    std::fs::write(dir.join("assets/main.js"), "console.log('main')").unwrap();
    if let Some(lock) = lock {
        std::fs::write(dir.join("vendor.lock"), lock).unwrap();
    }
    dir
}

/// Build the app with every module (the `route!` in the binary need their routes), the strict
/// CSP, and a web root whose `probe` template answers every path no route matches.
async fn build_with(template: &str, lock: Option<&str>) -> anyhow::Result<axum::Router> {
    let config = strict(AppConfig::for_test_sqlite(":memory:")?);
    let mut app = RwfwApp::new(config)
        .web_root(web_root_with(template, lock))
        .fallback(|view: View| async move { view.render("probe", serde_json::json!({})) });
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.build().await
}

async fn serve(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

const CHART_LOCK: &str = r#"
["chart.js"]
version = "4.4.9"
file = "vendor/chart.js@4.4.9.js"
source = "https://cdn.jsdelivr.net/npm/chart.js@4.4.9/+esm"
integrity = "sha384-x"
"#;

#[tokio::test]
async fn a_lock_entry_without_its_file_stops_the_boot() {
    let error = build_with("<head>{{ importmap() }}</head>", Some(CHART_LOCK))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("import map check failed: 1 file to fix\n  "),
        "{error}"
    );
    assert!(
        error.ends_with(
            "vendor.lock [chart.js]\n      vendor/chart.js@4.4.9.js is not in web/vendor; \
             run `rwfw vendor verify`"
        ),
        "{error}"
    );

    let error = build_with("{{ importmap() }}", Some("[chart.js\n"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("import map check failed\n  "), "{error}");
    assert!(
        error.contains("vendor.lock does not read\n      "),
        "{error}"
    );

    // Without importmap() in any template, the lock is `rwfw vendor verify`'s business.
    let _router = build_with("<head></head>", Some(CHART_LOCK))
        .await
        .expect("no template calls importmap()");
}

#[tokio::test]
async fn an_app_without_importmap_keeps_the_fixed_csp() {
    let base = serve(
        build_with(
            "<!DOCTYPE html><head><script type=\"module\" src=\"{{ asset('main.js') }}\"></script></head>",
            None,
        )
        .await
        .unwrap(),
    )
    .await;
    let response = reqwest::get(format!("{base}/probe")).await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        header(&response, "content-security-policy"),
        STRICT_CONTENT_SECURITY_POLICY
    );

    // The same app with the map: the hash goes in, and the map has the app's assets only.
    let base = serve(
        build_with("<!DOCTYPE html><head>{{ importmap() }}</head>", None)
            .await
            .unwrap(),
    )
    .await;
    let response = reqwest::get(format!("{base}/probe")).await.unwrap();
    let policy = header(&response, "content-security-policy");
    let page = response.text().await.unwrap();
    let text = map_text(&page);
    assert!(policy.contains(&hash_source(text)), "{policy}");
    let json: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "imports": { "/assets/main.js": json["imports"]["/assets/main.js"] } })
    );
}

#[test]
fn the_binary_without_web_builds_the_same_map_from_the_embed() {
    let web = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web");
    let disk = AssetStore::new(None, Some(web), None).import_map();
    let embed = AssetStore::new(None, None, Some(rwfw_app::embed::asset_embed())).import_map();
    assert!(disk.problems().is_empty(), "{:?}", disk.problems());
    assert!(disk.resolve("@hotwired/turbo").is_some());
    assert!(disk.resolve("/assets/reactive.js").is_some());
    assert_eq!(embed.text(), disk.text());
    assert_eq!(embed.csp_source(), disk.csp_source());
}
