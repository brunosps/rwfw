//! Browser end-to-end test (npm-free) — drives a real headless Chromium via
//! `chromiumoxide` (no Node/Playwright) to validate the JS behaviour the
//! HTTP-level tests can't: that the vendored Turbo/Stimulus boot from external
//! module files under a CSP without `'unsafe-inline'`, and that Turbo Drive
//! navigates without a full page reload.
//!
//! Gated behind `RWFW_E2E=1` (and a usable Chromium); skips cleanly otherwise so
//! a plain `cargo test` stays green without a browser.

mod common;

use std::time::Duration;

use chromiumoxide::cdp::browser_protocol::emulation::SetDeviceMetricsOverrideParams;
use chromiumoxide::{Browser, BrowserConfig};
use common::{MockIdp, TestApp};
use futures::StreamExt;
use rwfw_core::config::{AppConfig, STRICT_CONTENT_SECURITY_POLICY};

/// Launch headless Chromium with a profile directory of its own. chromiumoxide
/// defaults every browser to the same `/tmp/chromiumoxide-runner` profile, so
/// tests running in parallel hit Chromium's profile lock. With `RWFW_E2E=1` a
/// launch failure fails the test instead of skipping it, so a broken browser
/// setup cannot pass as green. Keep the returned guard alive for the test.
async fn launch_browser() -> (Browser, chromiumoxide::Handler, ProfileDir) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let profile = ProfileDir(std::env::temp_dir().join(format!(
        "rwfw-e2e-chromium-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )));

    let config = BrowserConfig::builder()
        .no_sandbox()
        .arg("--disable-dev-shm-usage")
        .user_data_dir(&profile.0)
        .build()
        .expect("browser config");

    match Browser::launch(config).await {
        Ok((browser, handler)) => (browser, handler, profile),
        Err(error) => panic!("RWFW_E2E=1 but Chromium did not launch: {error}"),
    }
}

/// Removes the per-test Chromium profile when the test ends.
struct ProfileDir(std::path::PathBuf);

impl Drop for ProfileDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Browser tests run under the strict CSP the generated config ships: if the
/// layout ever needs an inline script again, Turbo/Stimulus stop booting here.
fn strict_csp(config: AppConfig) -> AppConfig {
    config
        .with_override(
            "security.content_security_policy",
            STRICT_CONTENT_SECURITY_POLICY,
        )
        .expect("override CSP")
}

#[tokio::test]
async fn turbo_drive_navigates_without_full_reload() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/home")).await.expect("goto /home");
    page.wait_for_navigation().await.expect("home loaded");

    // The vendored ESM loaded via the import map (the core "Hotwire without npm" claim).
    let turbo_loaded: bool = page
        .evaluate("typeof window.Turbo !== 'undefined'")
        .await
        .expect("eval turbo")
        .into_value()
        .expect("turbo bool");
    let stimulus_loaded: bool = page
        .evaluate("typeof window.Stimulus !== 'undefined'")
        .await
        .expect("eval stimulus")
        .into_value()
        .expect("stimulus bool");
    assert!(turbo_loaded, "Turbo did not load (blocked by CSP?)");
    assert!(stimulus_loaded, "Stimulus did not start");

    // Tag the JS context; a Turbo Drive visit swaps <body> but preserves window.
    page.evaluate("window.__rwfw_marker = 'kept'")
        .await
        .expect("set marker");

    // Click the sidebar "Posts" link — Turbo Drive intercepts it.
    page.find_element("a[href='/blog/posts']")
        .await
        .expect("posts link")
        .click()
        .await
        .expect("click posts");

    // Wait for the Turbo Drive navigation to land.
    let mut navigated = false;
    for _ in 0..50 {
        let path: String = page
            .evaluate("window.location.pathname")
            .await
            .ok()
            .and_then(|r| r.into_value().ok())
            .unwrap_or_default();
        if path == "/blog/posts" {
            let body = page.content().await.unwrap_or_default();
            if body.contains("New Post")
                || body.contains("No posts yet")
                || body.contains("Sign in")
            {
                navigated = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(navigated, "Turbo Drive did not navigate to /blog/posts");

    // The marker survived => Turbo Drive (not a full page reload).
    let marker: Option<String> = page
        .evaluate("window.__rwfw_marker || null")
        .await
        .expect("eval marker")
        .into_value()
        .expect("marker value");
    assert_eq!(
        marker.as_deref(),
        Some("kept"),
        "window was reset => a full reload happened instead of a Turbo Drive visit"
    );

    let _ = browser.close().await;
    handler_task.abort();
}

#[tokio::test]
async fn a_turbo_visit_after_a_deploy_loads_the_whole_page() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/home")).await.expect("goto /home");
    page.wait_for_navigation().await.expect("home loaded");
    wait_until(&page, "window.Turbo && window.Stimulus").await;

    let stylesheet = "document.querySelector('link[rel=stylesheet][data-turbo-track=reload]')";
    let css = eval(&page, &format!("{stylesheet}.getAttribute('href')")).await;
    let css = css.as_str().expect("a tracked stylesheet").to_string();
    assert!(css.starts_with("/assets/app.css?v="), "{css}");

    // The same CSS and JS on both pages: Turbo swaps the body and keeps the window.
    eval(
        &page,
        "(window.__rwfw_marker = 'kept', Turbo.visit('/demo/poll'), true)",
    )
    .await;
    wait_until(
        &page,
        "location.pathname === '/demo/poll' && document.querySelector('form#start')",
    )
    .await;
    assert_eq!(
        eval(&page, "window.__rwfw_marker").await,
        "kept",
        "a visit between pages with the same assets stays a Turbo visit"
    );

    // The tab was opened before a deploy changed app.css: its link names the old version.
    eval(
        &page,
        &format!(
            "({stylesheet}.setAttribute('href', '/assets/app.css?v=0000000000000000'), \
             Turbo.visit('/home'), true)"
        ),
    )
    .await;
    wait_until(
        &page,
        "location.pathname === '/home' && window.__rwfw_marker === undefined \
         && document.readyState === 'complete'",
    )
    .await;
    assert_eq!(
        eval(&page, &format!("{stylesheet}.getAttribute('href')")).await,
        css.as_str(),
        "the whole page loaded again, with the current CSS"
    );
    // That load took app.css from the browser's cache, without asking the server: the URL
    // with the version is cached as immutable.
    assert_eq!(
        eval(
            &page,
            "performance.getEntriesByType('resource')\
             .filter(e => e.name.includes('/assets/app.css?v='))\
             .map(e => e.transferSize)",
        )
        .await,
        serde_json::json!([0]),
    );

    let _ = browser.close().await;
    handler_task.abort();
}

/// Record every CSP violation of the pages `page` opens, in `window.__violations`.
async fn record_csp_violations(page: &chromiumoxide::Page) {
    use chromiumoxide::cdp::browser_protocol::page::AddScriptToEvaluateOnNewDocumentParams;
    page.evaluate_on_new_document(AddScriptToEvaluateOnNewDocumentParams::new(
        "window.__violations = []; document.addEventListener('securitypolicyviolation', \
         (e) => window.__violations.push(e.violatedDirective + ' ' + e.blockedURI))",
    ))
    .await
    .expect("record CSP violations");
}

/// The path and query of every JS module the page loaded from `/vendor` or `/assets`, with the
/// bytes that came over the network for it (0 from the cache).
const LOADED_MODULES: &str = "performance.getEntriesByType('resource')\
    .filter(e => /\\/(vendor|assets)\\/.*\\.m?js/.test(e.name))\
    .map(e => { const url = new URL(e.name); return [url.pathname + url.search, e.transferSize]; })";

#[tokio::test]
async fn the_import_map_runs_under_the_strict_csp_and_versions_every_module() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    record_csp_violations(&page).await;
    page.goto(app.url("/home")).await.expect("goto /home");
    page.wait_for_navigation().await.expect("home loaded");
    wait_until(&page, "window.Turbo && window.Stimulus").await;
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([]),
        "the CSP let the import map and every module run"
    );

    // By name, the very module boot.js imported by path.
    assert_eq!(
        eval_async(
            &page,
            "import('@hotwired/stimulus').then(m => window.Stimulus instanceof m.Application)"
        )
        .await,
        true
    );
    assert!(
        eval_async(
            &page,
            "import('@hotwired/turbo').then(m => m.visit === Turbo.visit)"
        )
        .await
            == true
    );

    // Every module came with its version: the imports by path went through the map.
    let loaded = eval(&page, LOADED_MODULES).await;
    let urls: Vec<&str> = loaded
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry[0].as_str().unwrap())
        .collect();
    for wanted in [
        "/vendor/turbo.min.js?v=",
        "/vendor/stimulus.min.js?v=",
        "/assets/boot.js?v=",
        "/assets/reactive.js?v=",
        "/assets/lazy.js?v=",
        "/assets/poll.js?v=",
        "/assets/precognition.js?v=",
    ] {
        assert!(
            urls.iter().any(|url| url.starts_with(wanted)),
            "{wanted} not in {urls:?}"
        );
    }
    assert!(urls.iter().all(|url| url.contains("?v=")), "{urls:?}");

    // A full load of another page takes every module from the cache, without asking.
    page.goto(app.url("/demo/poll"))
        .await
        .expect("goto /demo/poll");
    page.wait_for_navigation().await.expect("poll loaded");
    wait_until(
        &page,
        "window.Turbo && window.Stimulus && document.readyState === 'complete'",
    )
    .await;
    let loaded = eval(&page, LOADED_MODULES).await;
    let loaded = loaded.as_array().unwrap();
    assert!(loaded.len() >= 6, "{loaded:?}");
    for entry in loaded {
        assert_eq!(
            entry[1], 0,
            "{} came over the network: {loaded:?}",
            entry[0]
        );
    }
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([])
    );

    let _ = browser.close().await;
    handler_task.abort();
}

#[tokio::test]
async fn a_turbo_visit_after_the_map_changes_loads_the_whole_page() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    record_csp_violations(&page).await;
    page.goto(app.url("/home")).await.expect("goto /home");
    page.wait_for_navigation().await.expect("home loaded");
    wait_until(&page, "window.Turbo && window.Stimulus").await;

    eval(
        &page,
        "(window.__rwfw_marker = 'kept', Turbo.visit('/demo/poll'), true)",
    )
    .await;
    wait_until(
        &page,
        "location.pathname === '/demo/poll' && document.querySelector('form#start')",
    )
    .await;
    assert_eq!(
        eval(&page, "window.__rwfw_marker").await,
        "kept",
        "the same map on both pages: a Turbo visit"
    );

    // The tab was opened before a deploy changed a file of the map: its map is the old one.
    eval(
        &page,
        "(document.querySelector('script[type=importmap]').textContent += ' ', \
         Turbo.visit('/home'), true)",
    )
    .await;
    wait_until(
        &page,
        "location.pathname === '/home' && window.__rwfw_marker === undefined \
         && document.readyState === 'complete' && window.Stimulus",
    )
    .await;
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([]),
        "the whole page loaded again, and the new map ran"
    );

    let _ = browser.close().await;
    handler_task.abort();
}

/// `sha384-…` of `text`.
fn sri(text: &str) -> String {
    use base64::Engine as _;
    use sha2::{Digest, Sha384};
    format!(
        "sha384-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha384::digest(text.as_bytes()))
    )
}

#[tokio::test]
async fn a_vendored_file_changed_without_the_lock_is_refused() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let web = std::env::temp_dir().join(format!("rwfw-e2e-integrity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&web);
    for folder in ["templates", "assets", "vendor"] {
        std::fs::create_dir_all(web.join(folder)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(web.join(path), text).unwrap();
    write(
        "templates/probe.html.j2",
        "<!DOCTYPE html><html><head>{{ importmap() }}\
         <script type=\"module\" src=\"{{ asset('main.js') }}\"></script></head>\
         <body>probe</body></html>",
    );
    write(
        "assets/main.js",
        "import('good').then((m) => { window.__good = m.value; }, () => { window.__good = 'refused'; });\n\
         import('bad').then(() => { window.__bad = 'loaded'; }, () => { window.__bad = 'refused'; });\n",
    );
    let good = "export const value = 'good';\n";
    write("vendor/good.js", good);
    // Edited after `rwfw vendor add` locked it.
    write("vendor/bad.js", "export const value = 'changed';\n");
    write(
        "vendor.lock",
        &format!(
            "[good]\nversion = \"1.0.0\"\nfile = \"vendor/good.js\"\n\
             source = \"https://cdn.jsdelivr.net/npm/good@1.0.0/+esm\"\nintegrity = \"{}\"\n\n\
             [bad]\nversion = \"1.0.0\"\nfile = \"vendor/bad.js\"\n\
             source = \"https://cdn.jsdelivr.net/npm/bad@1.0.0/+esm\"\nintegrity = \"{}\"\n",
            sri(good),
            sri("export const value = 'bad';\n")
        ),
    );

    let config = strict_csp(AppConfig::for_test_sqlite(":memory:").expect("config"));
    let mut app = rwfw_core::app::RwfwApp::new(config)
        .web_root(web.clone())
        .fallback(|view: rwfw_core::view::View| async move {
            view.render("probe", serde_json::json!({}))
        });
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    let router = app.build().await.expect("build the probe app");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    record_csp_violations(&page).await;
    page.goto(format!("http://{addr}/probe"))
        .await
        .expect("goto probe");
    page.wait_for_navigation().await.expect("probe loaded");
    wait_until(&page, "window.__good && window.__bad").await;
    assert_eq!(eval(&page, "window.__good").await, "good");
    assert_eq!(
        eval(&page, "window.__bad").await,
        "refused",
        "the map's integrity stops a file that does not match the lock"
    );
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([])
    );

    let _ = browser.close().await;
    handler_task.abort();
    let _ = std::fs::remove_dir_all(&web);
}

#[tokio::test]
async fn reactive_counter_updates_without_reload_and_rejects_tampering() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/demo/counter"))
        .await
        .expect("goto counter");
    page.wait_for_navigation().await.expect("counter loaded");

    page.evaluate("window.__rwfw_marker = 'kept'")
        .await
        .expect("set marker");

    page.find_element("[data-reactive-action='increment']")
        .await
        .expect("increment")
        .click()
        .await
        .expect("click increment");
    wait_for_count(&page, 1).await;

    page.find_element("[data-reactive-action='increment']")
        .await
        .expect("increment")
        .click()
        .await
        .expect("click increment");
    wait_for_count(&page, 2).await;

    page.find_element("[data-reactive-action='decrement']")
        .await
        .expect("decrement")
        .click()
        .await
        .expect("click decrement");
    wait_for_count(&page, 1).await;

    let marker: Option<String> = page
        .evaluate("window.__rwfw_marker || null")
        .await
        .expect("eval marker")
        .into_value()
        .expect("marker value");
    assert_eq!(marker.as_deref(), Some("kept"));

    page.evaluate(
        "document.querySelector('[data-controller~=reactive]').dataset.reactiveToken += 'x'",
    )
    .await
    .expect("tamper token");
    page.find_element("[data-reactive-action='increment']")
        .await
        .expect("increment")
        .click()
        .await
        .expect("click tampered increment");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(count_value(&page).await, 1);

    let _ = browser.close().await;
    handler_task.abort();
}

#[tokio::test]
async fn turbo_frame_pages_with_a_fragment_response() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/demo/frames"))
        .await
        .expect("goto /demo/frames");
    page.wait_for_navigation().await.expect("frames loaded");
    wait_for_text(&page, "#page-number", "Page 1 of 3").await;
    let rendered = text_of(&page, "#page-render").await;

    // Record what the frame sends and receives, and any missing-frame error.
    // Only the frame's own requests: once the new page is in, the pointer rests
    // on a link of it and Turbo prefetches that link (the event target is then
    // the link, not the frame).
    page.evaluate(
        "window.__rwfw_marker = 'kept';
         window.__frame = { requests: [], fragments: [], missing: false };
         document.addEventListener('turbo:before-fetch-request', (e) => {
           if (e.target.tagName !== 'TURBO-FRAME') return;
           window.__frame.requests.push(e.detail.fetchOptions.headers['Turbo-Frame'] || null);
         });
         document.addEventListener('turbo:before-fetch-response', async (e) => {
           if (e.target.tagName !== 'TURBO-FRAME') return;
           const html = await e.detail.fetchResponse.responseHTML;
           window.__frame.fragments.push(!html.includes('<html'));
         });
         document.addEventListener('turbo:frame-missing', () => { window.__frame.missing = true; });",
    )
    .await
    .expect("install listeners");

    page.find_element("#next")
        .await
        .expect("next link")
        .click()
        .await
        .expect("click next");
    wait_for_text(&page, "#page-number", "Page 2 of 3").await;

    let items = text_of(&page, "turbo-frame#results ul").await;
    assert!(
        items.contains("Item 5") && !items.contains("Item 1"),
        "{items}"
    );
    // Outside the frame nothing changed: same render stamp, same window, same URL.
    assert_eq!(text_of(&page, "#page-render").await, rendered);
    let state: serde_json::Value = page
        .evaluate(
            "({ marker: window.__rwfw_marker || null, path: location.pathname + location.search,
                frame: window.__frame })",
        )
        .await
        .expect("eval state")
        .into_value()
        .expect("state");
    assert_eq!(state["marker"], "kept", "the page reloaded");
    assert_eq!(state["path"], "/demo/frames");
    assert_eq!(state["frame"]["requests"], serde_json::json!(["results"]));
    assert_eq!(state["frame"]["fragments"], serde_json::json!([true]));
    assert_eq!(state["frame"]["missing"], false);

    let _ = browser.close().await;
    handler_task.abort();
}

/// R04: a form that redirects back to the same URL refreshes the page by
/// morphing it (`turbo-refresh-method=morph`) and keeps the scroll
/// (`turbo-refresh-scroll=preserve`).
#[tokio::test]
async fn a_form_redirect_to_the_same_page_morphs_and_keeps_the_scroll() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/demo/refresh"))
        .await
        .expect("goto /demo/refresh");
    page.wait_for_navigation().await.expect("refresh loaded");
    let count: i64 = text_of(&page, "#count").await.parse().expect("count");

    page.evaluate(
        "window.__rwfw_marker = 'kept';
         window.__morphs = 0;
         document.addEventListener('turbo:morph', () => { window.__morphs += 1; });
         window.scrollTo(0, document.documentElement.scrollHeight);",
    )
    .await
    .expect("install listeners");
    let button = page
        .find_element("#increment button")
        .await
        .expect("add one button");
    button.scroll_into_view().await.expect("button in view");
    let scrolled = eval(&page, "window.scrollY").await.as_f64().unwrap();
    assert!(scrolled > 100.0, "the page is not tall enough: {scrolled}");

    button.click().await.expect("click add one");
    wait_for_text(&page, "#count", &(count + 1).to_string()).await;
    wait_until(&page, "window.__morphs > 0").await;

    let state = eval(
        &page,
        "({ marker: window.__rwfw_marker || null, morphs: window.__morphs,
            scroll: window.scrollY, path: location.pathname })",
    )
    .await;
    assert_eq!(state["marker"], "kept", "the page reloaded");
    assert_eq!(state["path"], "/demo/refresh");
    let scroll = state["scroll"].as_f64().unwrap();
    assert!(
        (scroll - scrolled).abs() < 2.0,
        "scroll moved from {scrolled} to {scroll}"
    );

    let _ = browser.close().await;
    handler_task.abort();
}

/// R04: Turbo prefetches the report link on hover, `no_prefetch` answers 204
/// without running the handler, and the click reloads the URL, which runs it
/// once.
#[tokio::test]
async fn hovering_a_no_prefetch_link_does_not_run_its_handler() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/demo/report"))
        .await
        .expect("goto /demo/report");
    page.wait_for_navigation().await.expect("report loaded");
    let runs: u64 = text_of(&page, "#report-runs").await.parse().expect("runs");

    page.goto(app.url("/demo/refresh"))
        .await
        .expect("goto /demo/refresh");
    page.wait_for_navigation().await.expect("refresh loaded");
    page.evaluate(
        "window.__rwfw_marker = 'kept';
         window.__nav = { prefetches: [], statuses: [] };
         document.addEventListener('turbo:before-fetch-request', (e) => {
           if (e.detail.fetchOptions.headers['X-Sec-Purpose'] === 'prefetch') {
             window.__nav.prefetches.push(e.detail.url.pathname);
           }
         });
         document.addEventListener('turbo:before-fetch-response', (e) => {
           window.__nav.statuses.push(e.detail.fetchResponse.statusCode);
         });",
    )
    .await
    .expect("install listeners");

    let link = page
        .find_element("#report-link")
        .await
        .expect("report link");
    link.hover().await.expect("hover report link");
    wait_until(&page, "window.__nav.statuses.length > 0").await;
    let nav = eval(&page, "window.__nav").await;
    assert_eq!(nav["prefetches"], serde_json::json!(["/demo/report"]));
    assert_eq!(nav["statuses"], serde_json::json!([204]));

    link.click().await.expect("click report link");
    wait_for_text(&page, "#report-runs", &(runs + 1).to_string()).await;
    let marker = eval(&page, "window.__rwfw_marker || null").await;
    assert!(marker.is_null(), "the click did not reload the page");

    let _ = browser.close().await;
    handler_task.abort();
}

/// R04: the layout's logout form posts without Turbo, so the login page after
/// it loads from scratch (a new `window`, no Turbo caches). `sessionStorage`
/// outlives the page load and records whether Turbo took the submission.
#[tokio::test]
async fn logout_loads_the_login_page_from_scratch() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    let (_, token) = app.admin_session(None).await;
    sign_in(&page, &app, &token).await;

    page.evaluate(
        "window.__rwfw_marker = 'kept';
         document.addEventListener('turbo:submit-start', () => {
           sessionStorage.setItem('rwfw-turbo-submit', 'yes');
         });",
    )
    .await
    .expect("install listeners");
    page.find_element("form[action='/auth/logout'] button")
        .await
        .expect("sign out button")
        .click()
        .await
        .expect("click sign out");
    wait_until(
        &page,
        "location.pathname === '/auth/login' && !!document.querySelector('#email')",
    )
    .await;
    let state = eval(
        &page,
        "({ marker: window.__rwfw_marker || null,
            turbo: sessionStorage.getItem('rwfw-turbo-submit') })",
    )
    .await;
    assert!(
        state["marker"].is_null(),
        "the login page did not load from scratch"
    );
    assert!(state["turbo"].is_null(), "logout went through Turbo");

    let _ = browser.close().await;
    handler_task.abort();
}

/// R04: the login layout has `turbo-visit-control=reload`, so a Turbo visit
/// that ends on the login page turns into a full page load.
#[tokio::test]
async fn a_turbo_visit_to_the_login_page_reloads_it() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/demo/frames"))
        .await
        .expect("goto /demo/frames");
    page.wait_for_navigation().await.expect("frames loaded");
    page.evaluate(
        "window.__rwfw_marker = 'kept';
         document.addEventListener('turbo:reload', (e) => {
           sessionStorage.setItem('rwfw-reload', e.detail.reason);
         });",
    )
    .await
    .expect("install listeners");
    page.find_element("aside a[href='/auth/login']")
        .await
        .expect("sign in link")
        .click()
        .await
        .expect("click sign in");
    wait_until(
        &page,
        "location.pathname === '/auth/login' && !!document.querySelector('#email')",
    )
    .await;
    let state = eval(
        &page,
        "({ marker: window.__rwfw_marker || null, reason: sessionStorage.getItem('rwfw-reload') })",
    )
    .await;
    assert!(
        state["marker"].is_null(),
        "Turbo rendered the login page in place"
    );
    assert_eq!(state["reason"], "turbo_visit_control_is_reload");

    let _ = browser.close().await;
    handler_task.abort();
}

/// R04: the SSO logout redirects to the IdP, another origin. Through Turbo the
/// browser never gets there (Turbo's `fetch` cannot follow the redirect), the
/// screen stays signed in and the IdP keeps its session. As a normal form post,
/// which the layout now uses, the browser lands on the IdP.
#[tokio::test]
async fn sso_logout_reaches_the_idp_only_without_turbo() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let idp = MockIdp::spawn().await;
    let Some(app) =
        TestApp::spawn_with(|config| idp.configure(strict_csp(config), "mock-logout")).await
    else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    let sso = Some(("mock-logout", "mock.id.token"));

    // The form as it was before R04: a Turbo form post.
    let (_, token) = app.admin_session(sso).await;
    sign_in(&page, &app, &token).await;
    // The screen is read at the error itself: the sign out also tells the open pages of the session,
    // and this one shows itself signed out as soon as the notice comes.
    page.evaluate(
        "window.__rwfw_marker = 'kept';
         document.addEventListener('turbo:fetch-request-error', () => {
           window.__at_error ??= {
             marker: window.__rwfw_marker || null,
             origin: location.origin,
             signed_in: !!document.querySelector(\"form[action='/auth/logout']\"),
           };
         });
         document.querySelector(\"form[action='/auth/logout']\").removeAttribute('data-turbo');",
    )
    .await
    .expect("install listeners");
    page.find_element("form[action='/auth/logout'] button")
        .await
        .expect("sign out button")
        .click()
        .await
        .expect("click sign out");
    wait_until(&page, "!!window.__at_error").await;
    let state = eval(&page, "window.__at_error").await;
    assert_eq!(state["marker"], "kept");
    assert_eq!(state["origin"], app.base_url.as_str());
    assert_eq!(
        state["signed_in"], true,
        "the screen should still look signed in"
    );
    assert_eq!(idp.logout_hits(), 0, "Turbo reached the IdP");

    // The layout's form: a normal post that follows the redirect to the IdP.
    let (_, token) = app.admin_session(sso).await;
    sign_in(&page, &app, &token).await;
    page.find_element("form[action='/auth/logout'] button")
        .await
        .expect("sign out button")
        .click()
        .await
        .expect("click sign out");
    wait_until(&page, "!!document.querySelector('#idp-logout')").await;
    let origin = eval(&page, "location.origin").await;
    assert_eq!(origin, idp.base_url.as_str());
    assert_eq!(idp.logout_hits(), 1);

    let _ = browser.close().await;
    handler_task.abort();
}

#[tokio::test]
async fn a_turbo_visit_swaps_the_title_and_the_description() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    // A post to visit, created over HTTP. Its page needs `blog.posts.view`, so
    // the browser signs in too.
    app.login_admin().await;
    let token = app.csrf_token("/blog/posts/create").await;
    let title = format!("Head swap {}", uuid::Uuid::new_v4().simple());
    let body = "Each Turbo visit brings the head of the new page along.";
    let res = app
        .post("/blog/posts")
        .header("x-csrf-token", &token)
        .form(&[("title", title.as_str()), ("body", body)])
        .send()
        .await
        .expect("create post");
    assert_eq!(res.status().as_u16(), 303);
    let location = res.headers()["location"].to_str().unwrap().to_string();

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    let (_, session) = app.admin_session(None).await;
    sign_in(&page, &app, &session).await;
    page.goto(app.url("/blog/posts")).await.expect("goto posts");
    page.wait_for_navigation().await.expect("posts loaded");
    wait_until(&page, "document.title === 'Posts · RWFW' && !!window.Turbo").await;
    let description = "document.querySelector('meta[name=description]')?.content";
    let og_type = "document.querySelector('meta[property=\"og:type\"]')?.content";
    assert_eq!(eval(&page, description).await, serde_json::Value::Null);
    page.evaluate("window.__rwfw_marker = 'kept'")
        .await
        .expect("set marker");

    page.find_element(format!("a[href='{location}']"))
        .await
        .expect("post link");
    // A click on the element, not at a point of the screen: the list updates live while the
    // other tests add posts, and a point taken before an update lands on another link.
    page.evaluate(format!(
        "document.querySelector(\"a[href='{location}']\").click()"
    ))
    .await
    .expect("click post");
    let expected = serde_json::to_string(&format!("{title} · RWFW")).unwrap();
    wait_until(&page, &format!("document.title === {expected}")).await;
    assert_eq!(eval(&page, description).await, body);
    assert_eq!(eval(&page, og_type).await, "article");
    assert_eq!(eval(&page, "window.__rwfw_marker").await, "kept");

    // Back to the list: Turbo restores its head, without the description.
    page.evaluate("history.back()").await.expect("history back");
    wait_until(&page, "document.title === 'Posts · RWFW'").await;
    assert_eq!(eval(&page, description).await, serde_json::Value::Null);
    assert_eq!(eval(&page, og_type).await, "website");
    assert_eq!(eval(&page, "window.__rwfw_marker").await, "kept");

    let _ = browser.close().await;
    handler_task.abort();
}

/// Create a blog post over HTTP as an admin; returns its URL.
async fn create_post(app: &TestApp, title: &str) -> String {
    app.login_admin().await;
    let token = app.csrf_token("/blog/posts/create").await;
    let res = app
        .post("/blog/posts")
        .header("x-csrf-token", &token)
        .form(&[
            ("title", title),
            ("body", "A body long enough to pass validation."),
        ])
        .send()
        .await
        .expect("create post");
    assert_eq!(res.status().as_u16(), 303);
    res.headers()["location"].to_str().unwrap().to_string()
}

#[tokio::test]
async fn the_edit_form_saves_with_and_without_turbo() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };
    let location = create_post(&app, "Edit me").await;

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    let (_, session) = app.admin_session(None).await;
    sign_in(&page, &app, &session).await;

    let save = format!("form[action='{location}'] button[type=submit]");
    for (turbo, title) in [(true, "Saved by Turbo"), (false, "Saved without Turbo")] {
        page.goto(app.url(&format!("{location}/edit")))
            .await
            .expect("goto edit");
        page.wait_for_navigation().await.expect("edit loaded");
        wait_until(
            &page,
            "!!window.Turbo && !!document.querySelector('input[name=title]')",
        )
        .await;
        let setup = format!(
            "window.__rwfw_marker = 'kept';
             Turbo.session.drive = {turbo};
             document.querySelector('input[name=title]').value = {};",
            serde_json::to_string(title).unwrap()
        );
        page.evaluate(setup).await.expect("fill the form");
        page.find_element(save.as_str())
            .await
            .expect("save button")
            .click()
            .await
            .expect("click save");

        let expected = serde_json::to_string(&format!("{title} · RWFW")).unwrap();
        wait_until(
            &page,
            &format!("location.pathname === '{location}' && document.title === {expected}"),
        )
        .await;
        // With Turbo the window survives; without it the browser loaded a new page.
        let marker = eval(&page, "window.__rwfw_marker").await;
        if turbo {
            assert_eq!(marker, "kept");
        } else {
            assert_eq!(marker, serde_json::Value::Null);
        }
    }

    let _ = browser.close().await;
    handler_task.abort();
}

#[tokio::test]
async fn the_delete_button_asks_and_deletes() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };
    let location = create_post(&app, "Delete me").await;

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    let (_, session) = app.admin_session(None).await;
    sign_in(&page, &app, &session).await;

    page.goto(app.url(&location)).await.expect("goto post");
    page.wait_for_navigation().await.expect("post loaded");
    wait_until(&page, "!!window.Turbo").await;
    page.evaluate(
        "Turbo.config.forms.confirm = (message) => {
           window.__asked = message;
           return Promise.resolve(true);
         }",
    )
    .await
    .expect("answer the confirmation");
    page.find_element(format!("form[action='{location}'] button[type=submit]"))
        .await
        .expect("delete button")
        .click()
        .await
        .expect("click delete");

    wait_until(&page, "location.pathname === '/blog/posts'").await;
    assert_eq!(
        eval(&page, "window.__asked").await,
        "Are you sure you want to delete this post?"
    );
    let res = app.get(&location).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 404);

    let _ = browser.close().await;
    handler_task.abort();
}

/// R08: `<x-lazy>` panels load after the page, the one below the fold only once it
/// is scrolled to, a failing one shows its `error` slot, a page morph (R04) reloads
/// them without putting the skeleton back, and a link inside navigates the page.
#[tokio::test]
async fn lazy_parts_load_after_the_page_and_fail_into_their_error_slot() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/demo/lazy"))
        .await
        .expect("goto /demo/lazy");
    page.wait_for_navigation().await.expect("lazy page loaded");

    // The stats route takes 400 ms: the skeleton is there first, then the panel.
    assert_eq!(
        eval(&page, "!!document.querySelector('#stats .skeleton')").await,
        true,
        "the skeleton shows while the slow part loads"
    );
    wait_until(&page, "document.querySelector('#stats-load')").await;
    assert_eq!(
        eval(&page, "!!document.querySelector('#stats .skeleton')").await,
        false
    );

    // The failing route answers JSON 503: the error slot replaces the skeleton.
    wait_until(&page, "document.querySelector('#broken-error')").await;
    assert_eq!(
        eval(
            &page,
            "document.querySelector('#broken').querySelectorAll('.skeleton, template').length"
        )
        .await,
        0
    );

    // The panel below the fold waits until it is scrolled into view.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        eval(&page, "[!!document.querySelector('#below .skeleton'), !!document.querySelector('#below-load')]").await,
        serde_json::json!([true, false]),
        "the panel below the fold loaded before it was on screen"
    );
    page.evaluate("document.querySelector('#below').scrollIntoView()")
        .await
        .expect("scroll to the panel below");
    wait_until(&page, "document.querySelector('#below-load')").await;

    // Saving comes back to the same page, which Turbo morphs. The panels reload from
    // their routes, and the skeleton never comes back.
    let load_before = text_of(&page, "#stats-load").await;
    let saves_before = text_of(&page, "#saves").await;
    page.evaluate(
        "window.__rwfw_marker = 'kept';
         window.__skeleton = false;
         new MutationObserver(() => {
           if (document.querySelector('#stats .skeleton, #below .skeleton')) window.__skeleton = true;
         }).observe(document.body, { subtree: true, childList: true });
         document.querySelector('#save button').click();",
    )
    .await
    .expect("save");
    wait_until(
        &page,
        &format!("document.querySelector('#saves').textContent !== {saves_before:?}"),
    )
    .await;
    wait_until(
        &page,
        &format!(
            "document.querySelector('#stats-load') && document.querySelector('#stats-load').textContent.trim() !== {load_before:?}"
        ),
    )
    .await;
    assert_eq!(
        eval(&page, "({ marker: window.__rwfw_marker || null, skeleton: window.__skeleton, below: !!document.querySelector('#below-load') })").await,
        serde_json::json!({ "marker": "kept", "skeleton": false, "below": true }),
    );

    // A link inside the panel navigates the page, not the frame.
    page.evaluate("document.querySelector('#stats-link').click()")
        .await
        .expect("click the link in the panel");
    wait_until(&page, "location.pathname === '/demo/frames'").await;
    wait_for_text(&page, "#page-number", "Page 1 of 3").await;

    let _ = browser.close().await;
    handler_task.abort();
}

/// R08: `<x-poll>` asks nothing at entry (the frame comes `disabled`), polls every
/// second, sends nothing while the tab is hidden and one request as soon as it is
/// back, stops when the server renders the frame with `until`, and on a route that
/// fails keeps its content and waits longer.
#[tokio::test]
async fn polling_pauses_with_the_tab_hidden_and_stops_when_the_job_is_done() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/demo/poll"))
        .await
        .expect("goto /demo/poll");
    page.wait_for_navigation().await.expect("poll page loaded");
    wait_until(&page, "window.Stimulus").await;

    // Every frame request, with its frame and time; and a way to hide the tab.
    page.evaluate(
        "window.__polls = [];
         document.addEventListener('turbo:before-fetch-request', (e) => {
           if (e.target.tagName === 'TURBO-FRAME') window.__polls.push({ id: e.target.id, at: performance.now() });
         });
         document.addEventListener('turbo:load', () => { window.__loaded = performance.now(); });
         window.__hide = (hidden) => {
           Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
           Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => hidden ? 'hidden' : 'visible' });
           document.dispatchEvent(new Event('visibilitychange'));
         };
         window.__logs = [];
         for (const level of ['warn', 'error']) {
           const original = console[level].bind(console);
           console[level] = (...args) => { window.__logs.push(level + ': ' + args.map(String).join(' ')); original(...args); };
         }
         window.__count = (id, since) => window.__polls.filter((p) => p.id === id && p.at >= (since || 0)).length;",
    )
    .await
    .expect("install listeners");

    // Start an export. The redirect back to /demo/poll is a page refresh for Turbo, which
    // morphs the page and reloads every frame with `refresh="morph"` once.
    page.evaluate("document.querySelector('#start button').click()")
        .await
        .expect("start an export");
    wait_until(&page, "document.querySelector('#job-progress')").await;
    let job_url = eval(&page, "location.pathname + location.search").await;
    let job_url = job_url.as_str().unwrap().to_string();
    assert!(job_url.starts_with("/demo/poll?job="), "{job_url}");

    // Open the export's page directly: the frame comes `disabled` and the controller
    // turns it on marked loaded, so nothing is requested at entry, and the first poll
    // comes about a second later.
    page.goto(app.url(&job_url)).await.expect("goto the export");
    page.wait_for_navigation()
        .await
        .expect("export page loaded");
    wait_until(&page, "window.Stimulus").await;
    let started = eval(&page, "performance.now()").await.as_f64().unwrap();
    page.evaluate(
        "window.__polls = [];
         document.addEventListener('turbo:before-fetch-request', (e) => {
           if (e.target.tagName === 'TURBO-FRAME') window.__polls.push({ id: e.target.id, at: performance.now() });
         });
         window.__logs = [];
         for (const level of ['warn', 'error']) {
           const original = console[level].bind(console);
           console[level] = (...args) => { window.__logs.push(level + ': ' + args.map(String).join(' ')); original(...args); };
         }
         window.__hide = (hidden) => {
           Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
           Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => hidden ? 'hidden' : 'visible' });
           document.dispatchEvent(new Event('visibilitychange'));
         };
         window.__count = (id, since) => window.__polls.filter((p) => p.id === id && p.at >= (since || 0)).length;",
    )
    .await
    .expect("install listeners again");
    wait_until_within(&page, "window.__count('job') >= 2", Duration::from_secs(5)).await;
    // Resource timing has every fetch since the page loaded, from before the listeners too.
    let timing = eval(
        &page,
        "({ entry: performance.getEntriesByType('navigation')[0].domContentLoadedEventEnd,
            polls: performance.getEntriesByType('resource')
              .filter((e) => e.initiatorType === 'fetch' && e.name.includes('/demo/poll?job='))
              .map((e) => e.startTime) })",
    )
    .await;
    let entry = timing["entry"].as_f64().unwrap();
    let first = timing["polls"][0].as_f64().unwrap();
    assert!(
        first - entry >= 900.0,
        "the frame was requested at entry: {timing}"
    );
    wait_until(
        &page,
        "Number(document.querySelector('#job-polls').textContent) >= 2",
    )
    .await;
    assert_eq!(
        eval(
            &page,
            "window.__logs.filter((l) => !l.includes('x-poll id=\"flaky\"'))"
        )
        .await,
        serde_json::json!([]),
        "the job poll logged a problem"
    );

    // Hidden tab: no request for 2.5 s. Back: one request at once.
    let hidden_at = eval(&page, "(window.__hide(true), performance.now())").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        eval(&page, &format!("window.__count('job', {hidden_at})")).await,
        0,
        "polled with the tab hidden"
    );
    let shown_at = eval(&page, "(window.__hide(false), performance.now())").await;
    wait_until_within(
        &page,
        &format!("window.__count('job', {shown_at}) === 1"),
        Duration::from_millis(800),
    )
    .await;

    // The export ends after six seconds; the server then leaves the controller out.
    wait_until_within(
        &page,
        "document.querySelector('#job-progress').textContent.includes('is done')",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(
        eval(
            &page,
            "!!document.querySelector('#job [data-controller=poll]')"
        )
        .await,
        false
    );
    let done_at = eval(&page, "performance.now()").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        eval(&page, &format!("window.__count('job', {done_at})")).await,
        0,
        "kept polling after the export was done"
    );

    // The route that always fails: the content stays and the waits grow.
    let flaky = eval(
        &page,
        &format!(
            "window.__polls.filter((p) => p.id === 'flaky' && p.at >= {started}).map((p) => p.at)"
        ),
    )
    .await;
    let times: Vec<f64> = flaky
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_f64().unwrap())
        .collect();
    assert!(times.len() >= 2, "the failing route was polled {times:?}");
    for pair in times.windows(2) {
        assert!(
            pair[1] - pair[0] >= 1800.0,
            "a poll after a failure came within {} ms: {times:?}",
            pair[1] - pair[0]
        );
    }
    assert!(
        text_of(&page, "#flaky-content")
            .await
            .starts_with("This panel polls a route that always fails."),
        "the failing poll replaced the content"
    );

    let _ = browser.close().await;
    handler_task.abort();
}

/// Put the session cookie in the browser and open `/home` signed in.
/// R12: a form that fails validation comes back to its own page with the errors and what was
/// typed. Turbo follows the redirect to the same URL and morphs the page, so the window and the
/// scroll stay. The errors are read once: opening the page again shows it clean.
#[tokio::test]
async fn a_form_with_errors_comes_back_to_its_page_with_what_was_typed() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    let (_, session) = app.admin_session(None).await;
    sign_in(&page, &app, &session).await;

    // A short window makes the form taller than the screen, so there is a scroll to keep.
    page.execute(SetDeviceMetricsOverrideParams::new(800, 320, 1.0, false))
        .await
        .expect("short window");
    page.goto(app.url("/blog/posts/create"))
        .await
        .expect("goto create");
    page.wait_for_navigation().await.expect("create loaded");
    wait_until(
        &page,
        "!!window.Turbo && !!document.querySelector('textarea[name=body]')",
    )
    .await;
    // `noValidate`: the browser would stop an empty required field before the server sees it. The
    // form is filled on the click itself: a refresh of the page's stream before the click morphs
    // it back to the server's HTML, empty and without `novalidate`.
    page.evaluate(
        "window.__rwfw_marker = 'kept';
         window.__morphs = 0;
         document.addEventListener('turbo:morph', () => { window.__morphs += 1; });
         document.addEventListener('click', () => {
             document.querySelector(\"form[action='/blog/posts']\").noValidate = true;
             document.querySelector('input[name=title]').value = '';
             document.querySelector('textarea[name=body]').value = 'A body long enough to pass';
         }, { capture: true, once: true });",
    )
    .await
    .expect("fill the form");
    let button = page
        .find_element("form[action='/blog/posts'] button[type=submit]")
        .await
        .expect("create button");
    button.scroll_into_view().await.expect("button in view");
    let scrolled = eval(&page, "window.scrollY").await.as_f64().unwrap();
    assert!(
        scrolled > 50.0,
        "the page is not taller than the window: {scrolled}"
    );
    button.click().await.expect("click create");

    wait_until(
        &page,
        "document.body.innerText.includes('Title is required')",
    )
    .await;
    let state = eval(
        &page,
        "({ path: location.pathname, marker: window.__rwfw_marker || null,
            morphs: window.__morphs, scroll: window.scrollY,
            body: document.querySelector('textarea[name=body]').value })",
    )
    .await;
    assert_eq!(state["path"], "/blog/posts/create");
    let scroll = state["scroll"].as_f64().unwrap();
    assert!(
        (scroll - scrolled).abs() < 2.0,
        "scroll moved from {scrolled} to {scroll}"
    );
    assert_eq!(state["marker"], "kept", "the page reloaded: {state}");
    assert!(
        state["morphs"].as_i64().unwrap_or(0) > 0,
        "Turbo did not morph: {state}"
    );
    assert_eq!(state["body"], "A body long enough to pass");

    page.goto(app.url("/blog/posts/create"))
        .await
        .expect("goto create again");
    page.wait_for_navigation()
        .await
        .expect("create loaded again");
    wait_until(&page, "!!document.querySelector('textarea[name=body]')").await;
    let again = eval(
        &page,
        "({ error: document.body.innerText.includes('Title is required'),
            body: document.querySelector('textarea[name=body]').value })",
    )
    .await;
    assert_eq!(again["error"], false, "the errors came back: {again}");
    assert_eq!(again["body"], "");

    let _ = browser.close().await;
    handler_task.abort();
}

/// R12: a failed sign-in comes back to the login page with the email filled in and the
/// password empty.
#[tokio::test]
async fn a_failed_sign_in_keeps_the_email_and_not_the_password() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");

    page.goto(app.url("/auth/login")).await.expect("goto login");
    page.wait_for_navigation().await.expect("login loaded");
    wait_until(
        &page,
        "!!window.Turbo && !!document.querySelector('#password')",
    )
    .await;
    page.evaluate(
        "document.querySelector('#email').value = 'someone@example.test';
         document.querySelector('#password').value = 'not-the-password';",
    )
    .await
    .expect("fill the form");
    page.find_element("form[action='/auth/login'] button[type=submit]")
        .await
        .expect("sign in button")
        .click()
        .await
        .expect("click sign in");

    wait_until(
        &page,
        "document.body.innerText.includes('Invalid email or password')",
    )
    .await;
    let state = eval(
        &page,
        "({ path: location.pathname,
            email: document.querySelector('#email').value,
            password: document.querySelector('#password').value })",
    )
    .await;
    assert_eq!(state["path"], "/auth/login");
    assert_eq!(state["email"], "someone@example.test");
    assert_eq!(state["password"], "");

    let _ = browser.close().await;
    handler_task.abort();
}

/// R13: leaving a field shows its error without a reload and without creating the post; typing
/// the fix clears it; a field never touched shows nothing; the submit creates the post once.
#[tokio::test]
async fn live_validation_shows_and_clears_the_error_of_a_touched_field() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    let (_, session) = app.admin_session(None).await;
    sign_in(&page, &app, &session).await;

    page.goto(app.url("/blog/posts/create"))
        .await
        .expect("goto create");
    page.wait_for_navigation().await.expect("create loaded");
    wait_for_precognition(&page).await;
    page.evaluate("window.__rwfw_marker = 'kept'")
        .await
        .expect("marker");
    // Other tests create posts at the same time: count the ones with this test's mark.
    let mark = uuid::Uuid::new_v4().to_string();

    // A body too short, left with Tab: its error shows, the title's does not.
    let body = click_into(&page, "textarea[name=body]").await;
    body.type_str("short").await.expect("type body");
    body.press_key("Tab").await.expect("leave body");
    wait_until(
        &page,
        "!document.querySelector('#body-error').hidden
         && document.querySelector('#body-error').innerText.includes('at least 10 characters')",
    )
    .await;
    let state = eval(
        &page,
        "({ marker: window.__rwfw_marker || null,
            invalid: document.querySelector('textarea[name=body]').getAttribute('aria-invalid'),
            red: document.querySelector('textarea[name=body]').classList.contains('border-rose-300'),
            grey: document.querySelector('textarea[name=body]').classList.contains('border-slate-300'),
            title: document.querySelector('#title-error').hidden })",
    )
    .await;
    assert_eq!(state["marker"], "kept", "the page reloaded: {state}");
    assert_eq!(state["invalid"], "true", "{state}");
    assert_eq!(state["red"], true, "{state}");
    assert_eq!(state["grey"], false, "{state}");
    assert_eq!(
        state["title"], true,
        "an untouched field shows an error: {state}"
    );

    // Typing the fix clears the error while the field still has the focus.
    body.click().await.expect("back to body");
    body.type_str(format!(" but now long enough {mark}"))
        .await
        .expect("fix body");
    wait_until(&page, "document.querySelector('#body-error').hidden").await;
    let state = eval(
        &page,
        "({ focus: document.activeElement && document.activeElement.name,
            invalid: document.querySelector('textarea[name=body]').getAttribute('aria-invalid'),
            grey: document.querySelector('textarea[name=body]').classList.contains('border-slate-300') })",
    )
    .await;
    assert_eq!(state["focus"], "body", "{state}");
    assert_eq!(state["invalid"], serde_json::Value::Null, "{state}");
    assert_eq!(state["grey"], true, "{state}");
    assert_eq!(
        posts(&app, &mark).await,
        0,
        "live validation created a post"
    );

    // The submit goes as before and creates the post once.
    let title = page
        .find_element("input[name=title]")
        .await
        .expect("title field");
    title.click().await.expect("focus title");
    title.type_str("Validated live").await.expect("type title");
    page.find_element("form[action='/blog/posts'] button[type=submit]")
        .await
        .expect("create button")
        .click()
        .await
        .expect("click create");
    wait_until(
        &page,
        "/^\\/blog\\/posts\\/[0-9a-f-]+$/.test(location.pathname)
         && document.body.innerText.includes('Validated live')",
    )
    .await;
    assert_eq!(posts(&app, &mark).await, 1);

    let _ = browser.close().await;
    handler_task.abort();
}

/// R13: the sign-up page says the email is taken as the user leaves the field (the input's
/// `check`).
#[tokio::test]
async fn the_sign_up_page_says_the_email_is_taken_on_leaving_the_field() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let Some(app) = TestApp::spawn_with(strict_csp).await else {
        eprintln!("skipping e2e: RWFW_TEST_DATABASE_URL not set");
        return;
    };
    let taken = format!("e2e-taken-{}@test.local", uuid::Uuid::new_v4());
    app.seed_user(&taken, "supersecret123").await;

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(app.url("/auth/register"))
        .await
        .expect("goto register");
    page.wait_for_navigation().await.expect("register loaded");
    wait_for_precognition(&page).await;

    let email = click_into(&page, "#email").await;
    email.type_str(&taken).await.expect("type email");
    email.press_key("Tab").await.expect("leave email");
    wait_until(
        &page,
        "!document.querySelector('#email-error').hidden
         && document.querySelector('#email-error').innerText.includes('Email already taken')",
    )
    .await;
    let state = eval(
        &page,
        "({ path: location.pathname,
            name: document.querySelector('#name-error').hidden,
            invalid: document.querySelector('#email').getAttribute('aria-invalid') })",
    )
    .await;
    assert_eq!(state["path"], "/auth/register");
    assert_eq!(state["name"], true, "{state}");
    assert_eq!(state["invalid"], "true", "{state}");

    let _ = browser.close().await;
    handler_task.abort();
}

/// Clicks the field until it has the focus: a click computed before the layout settled lands
/// outside it, and what is typed next goes nowhere.
async fn click_into(page: &chromiumoxide::Page, selector: &str) -> chromiumoxide::Element {
    let field = page
        .find_element(selector)
        .await
        .unwrap_or_else(|error| panic!("{selector}: {error}"));
    let focused = format!("document.activeElement === document.querySelector({selector:?})");
    for _ in 0..10 {
        field
            .click()
            .await
            .unwrap_or_else(|error| panic!("click {selector}: {error}"));
        if eval(page, &focused).await == true {
            return field;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("a click on {selector} never gave it the focus");
}

/// Turbo and Stimulus booted, and the form's precognition controller connected.
async fn wait_for_precognition(page: &chromiumoxide::Page) {
    wait_until(
        page,
        "!!window.Stimulus && window.Stimulus.controllers.some((c) => c.identifier === 'precognition')",
    )
    .await;
}

/// The posts whose body has `mark` (a UUID).
async fn posts(app: &TestApp, mark: &str) -> i64 {
    use sea_orm::{ConnectionTrait, Statement};
    let row = app
        .db
        .query_one(Statement::from_string(
            app.db.get_database_backend(),
            format!("SELECT COUNT(*) AS n FROM blog_posts WHERE body LIKE '%{mark}%'"),
        ))
        .await
        .expect("count posts")
        .expect("a row");
    row.try_get::<i64>("", "n").expect("the count")
}

async fn sign_in(page: &chromiumoxide::Page, app: &TestApp, token: &str) {
    use chromiumoxide::cdp::browser_protocol::network::CookieParam;
    let mut cookie = CookieParam::new("rwfw_session", token);
    cookie.url = Some(app.url("/"));
    page.set_cookie(cookie).await.expect("set session cookie");
    page.goto(app.url("/home")).await.expect("goto /home");
    page.wait_for_navigation().await.expect("home loaded");
    wait_until(
        page,
        "!!document.querySelector(\"form[action='/auth/logout']\")",
    )
    .await;
}

/// Evaluate `script` and return its value as JSON (`null` included).
async fn eval(page: &chromiumoxide::Page, script: &str) -> serde_json::Value {
    let json: String = page
        .evaluate(format!("JSON.stringify(({script}) ?? null)"))
        .await
        .unwrap_or_else(|error| panic!("evaluate {script}: {error}"))
        .into_value()
        .unwrap_or_else(|error| panic!("value of {script}: {error}"));
    serde_json::from_str(&json).unwrap()
}

/// Evaluate `script`, wait for the promise it gives, and return its value as JSON.
async fn eval_async(page: &chromiumoxide::Page, script: &str) -> serde_json::Value {
    let json: String = page
        .evaluate(format!(
            "Promise.resolve({script}).then((value) => JSON.stringify(value ?? null))"
        ))
        .await
        .unwrap_or_else(|error| panic!("evaluate {script}: {error}"))
        .into_value()
        .unwrap_or_else(|error| panic!("value of {script}: {error}"));
    serde_json::from_str(&json).unwrap()
}

async fn wait_until(page: &chromiumoxide::Page, condition: &str) {
    wait_until_within(page, condition, Duration::from_secs(5)).await
}

async fn wait_until_within(page: &chromiumoxide::Page, condition: &str, limit: Duration) {
    let script = format!("Boolean({condition})");
    for _ in 0..limit.as_millis().div_ceil(100) {
        let met = page
            .evaluate(script.as_str())
            .await
            .ok()
            .and_then(|value| value.into_value::<bool>().ok())
            .unwrap_or(false);
        if met {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let at = eval(
        page,
        "({ url: location.href,
            focus: document.activeElement
                && (document.activeElement.name || document.activeElement.tagName),
            text: document.body ? document.body.innerText.slice(0, 300) : '' })",
    )
    .await;
    panic!("never true: {condition}; page: {at}");
}

async fn wait_for_text(page: &chromiumoxide::Page, selector: &str, expected: &str) {
    for _ in 0..50 {
        if text_of(page, selector).await == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{selector} never read {expected:?}");
}

async fn text_of(page: &chromiumoxide::Page, selector: &str) -> String {
    let script = format!(
        "(document.querySelector({}) || {{ textContent: '' }}).textContent.trim()",
        serde_json::to_string(selector).unwrap()
    );
    page.evaluate(script)
        .await
        .ok()
        .and_then(|value| value.into_value().ok())
        .unwrap_or_default()
}

async fn wait_for_count(page: &chromiumoxide::Page, expected: i64) {
    for _ in 0..50 {
        if count_value(page).await == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("counter did not reach {expected}");
}

async fn count_value(page: &chromiumoxide::Page) -> i64 {
    page.evaluate("Number(document.querySelector('[data-testid=count]').textContent.trim())")
        .await
        .expect("eval count")
        .into_value()
        .expect("count")
}

// --- R22a: the password reset and the confirmed sign-up, in the browser -----------------------

/// The harness of `rwfw_core::testing`, served on a port: it has the worker and the `memory`
/// mail transport, so the link comes from the mail the worker sent.
async fn served(
    builder: rwfw_core::testing::TestAppBuilder,
) -> (rwfw_core::testing::TestApp, String) {
    let app = builder
        .config(
            "security.content_security_policy",
            STRICT_CONTENT_SECURITY_POLICY,
        )
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await;
    // As `e2e_bell.rs` and `e2e_upload.rs`: the bus listens before a page opens (on Postgres
    // its first listen is a gap to every subscription), and the first page comes after the
    // slack of "changed since". Either refreshes the page in its first seconds otherwise, and
    // the refresh takes away a flash or a form's errors.
    let _bus = app.bus().await;
    let base = app.serve().await;
    tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
    (app, base)
}

/// The path of the link with `fragment` in the last mail to `email`.
fn mailed_path(app: &rwfw_core::testing::TestApp, email: &str, fragment: &str) -> String {
    let link = app
        .mail()
        .last_to(email)
        .link_containing(fragment)
        .unwrap_or_else(|| panic!("no link with {fragment} in the mail to {email}"));
    let at = link.find(fragment).expect("the fragment");
    link[at..].to_string()
}

async fn click(page: &chromiumoxide::Page, selector: &str) {
    page.find_element(selector)
        .await
        .unwrap_or_else(|error| panic!("{selector}: {error}"))
        .click()
        .await
        .unwrap_or_else(|error| panic!("click {selector}: {error}"));
}

#[rwfw_macros::test]
async fn a_password_reset_in_the_browser() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let (app, base) =
        served(rwfw_core::testing::TestApp::builder().config("auth.password_reset", true)).await;
    rwfw_core::testing::UserFactory::new()
        .email("ana@example.com")
        .password("supersecret123")
        .create(&app)
        .await;

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");

    // From the login page to the request.
    page.goto(format!("{base}/auth/login"))
        .await
        .expect("goto login");
    page.wait_for_navigation().await.expect("login loaded");
    wait_until(
        &page,
        "!!window.Turbo && !!document.querySelector('#email')",
    )
    .await;
    click(&page, "a[href='/auth/password/forgot']").await;
    wait_until(&page, "location.pathname === '/auth/password/forgot'").await;
    page.evaluate("document.querySelector('#email').value = 'ana@example.com'")
        .await
        .expect("type the email");
    click(
        &page,
        "form[action='/auth/password/forgot'] button[type=submit]",
    )
    .await;
    wait_until(
        &page,
        "document.body.innerText.includes('If an account uses this email, we sent a link')",
    )
    .await;

    // The worker sends the mail; its link opens the page.
    app.jobs().drain().await.assert_all_completed();
    let path = mailed_path(&app, "ana@example.com", "/auth/password/reset/");
    page.goto(format!("{base}{path}"))
        .await
        .expect("goto the link");
    page.wait_for_navigation().await.expect("reset page loaded");
    wait_until(&page, "!!document.querySelector('#password')").await;

    // A short password goes back to the same page, which sends no Referer: by `_back`.
    page.evaluate(
        "for (const id of ['password', 'password_confirmation']) {
           const field = document.querySelector('#' + id);
           field.removeAttribute('minlength');
           field.value = 'short';
         }",
    )
    .await
    .expect("type a short password");
    click(&page, "form button[type=submit]").await;
    wait_until(
        &page,
        "document.body.innerText.includes('Password must be at least 8 characters')",
    )
    .await;
    let back = eval(&page, "location.pathname").await;
    assert_eq!(back, path.as_str());

    // The new password, then the sign-in with it.
    page.evaluate(
        "for (const id of ['password', 'password_confirmation']) {
           document.querySelector('#' + id).value = 'a-brand-new-one-42';
         }",
    )
    .await
    .expect("type the new password");
    click(&page, "form button[type=submit]").await;
    wait_until(
        &page,
        "location.pathname === '/auth/login'
         && document.body.innerText.includes('Your password was changed')",
    )
    .await;
    page.evaluate(
        "document.querySelector('#email').value = 'ana@example.com';
         document.querySelector('#password').value = 'a-brand-new-one-42';",
    )
    .await
    .expect("fill the login");
    click(&page, "form[action='/auth/login'] button[type=submit]").await;
    wait_until(
        &page,
        "location.pathname === '/home' && !!document.querySelector(\"form[action='/auth/logout']\")",
    )
    .await;

    let _ = browser.close().await;
    handler_task.abort();
}

/// R39: two-step sign-in, from the setup to a sensitive action that asks again.
#[rwfw_macros::test]
async fn two_step_sign_in_in_the_browser() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let (app, base) =
        served(rwfw_core::testing::TestApp::builder().config("auth.second_factor.enabled", true))
            .await;
    let ana = rwfw_core::testing::UserFactory::new()
        .email("ana@example.com")
        .password("supersecret123")
        .create(&app)
        .await;
    app.sign_in(ana.id).await;
    app.post("/demo/projects/sample").await;
    // The one of the organization she owns.
    let project: i64 = rwfw_core::sql::sql!("SELECT MIN(id) AS id FROM demo_projects")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "id")
        .unwrap();
    let project = format!("/demo/projects/{project}");

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_csp_violations(&page).await;

    let sign_in = async || {
        page.goto(format!("{base}/auth/login"))
            .await
            .expect("goto login");
        wait_until(&page, "!!document.querySelector('#password')").await;
        page.evaluate(
            "document.querySelector('#email').value = 'ana@example.com';
             document.querySelector('#password').value = 'supersecret123';",
        )
        .await
        .expect("fill the login");
        click(&page, "form[action='/auth/login'] button[type=submit]").await;
    };
    let type_code = async |form: &str, code: String| {
        wait_until(&page, "document.activeElement?.id === 'one_time_code'").await;
        page.evaluate(format!(
            "document.querySelector('#one_time_code').value = '{code}'"
        ))
        .await
        .expect("type the code");
        // Twice, as with a double click: the second one does not go.
        wait_until(
            &page,
            "!!window.Turbo && document.readyState === 'complete'",
        )
        .await;
        let stopped = eval(
            &page,
            &format!(
                "(() => {{
                    const form = document.querySelector(\"form[action='{form}']\");
                    const button = form.querySelector('button[type=submit]');
                    const stopped = [];
                    window.addEventListener('submit', (e) => stopped.push(e.defaultPrevented));
                    form.requestSubmit(button);
                    form.requestSubmit(button);
                    return stopped;
                }})()"
            ),
        )
        .await;
        assert_eq!(stopped, serde_json::json!([false, true]));
    };

    // Set it up: the QR is drawn, and the codes to keep come once.
    sign_in().await;
    wait_until(&page, "location.pathname === '/home'").await;
    page.goto(format!("{base}/auth/second-factor"))
        .await
        .expect("goto the second factor");
    click(&page, "a[href='/auth/second-factor/setup']").await;
    wait_until(
        &page,
        "document.querySelector('svg[role=img] path')?.getBoundingClientRect().width > 100",
    )
    .await;
    let phone = app.authenticator(&text_of(&page, "code").await);
    type_code("/auth/second-factor/setup", phone.code()).await;
    wait_until(&page, "document.querySelectorAll('ul li').length === 10").await;
    let recovery = text_of(&page, "ul li").await;

    // Out, and in again with the code, to the page asked for.
    let sign_out = async || {
        page.goto(format!("{base}/home")).await.expect("goto home");
        click(&page, "form[action='/auth/logout'] button").await;
        wait_until(&page, "location.pathname === '/auth/login'").await;
    };
    sign_out().await;
    sign_in().await;
    wait_until(&page, "location.pathname === '/auth/second-factor/code'").await;
    type_code("/auth/second-factor/code", phone.code()).await;
    wait_until(&page, "location.pathname === '/home'").await;

    // And with a recovery code.
    sign_out().await;
    sign_in().await;
    wait_until(&page, "location.pathname === '/auth/second-factor/code'").await;
    click(&page, "a[href*='recovery=1']").await;
    wait_until(&page, "location.search.includes('recovery=1')").await;
    type_code("/auth/second-factor/code", recovery).await;
    wait_until(&page, "location.pathname === '/home'").await;

    // Sixteen minutes later a sensitive action asks again, and comes back to the page.
    app.travel(chrono::Duration::minutes(16));
    page.goto(format!("{base}{project}"))
        .await
        .expect("goto the project");
    wait_until(
        &page,
        "!!window.Turbo && !!document.querySelector('#archive')",
    )
    .await;
    click(&page, "#archive").await;
    wait_until(&page, "location.pathname === '/auth/confirm'").await;
    type_code("/auth/confirm", phone.code()).await;
    wait_until(&page, &format!("location.pathname === '{project}'")).await;
    wait_until(
        &page,
        "!!window.Turbo && !!document.querySelector('#archive')",
    )
    .await;
    click(&page, "#archive").await;
    wait_until(&page, "!document.querySelector('#archive')").await;

    let _ = browser.close().await;
    handler_task.abort();
}

/// R40: an account blocked with its page open, and let back.
#[rwfw_macros::test]
async fn a_blocked_account_in_the_browser() {
    use mod_auth::accounts;
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let (app, base) = served(rwfw_core::testing::TestApp::builder()).await;
    let ana = rwfw_core::testing::UserFactory::new()
        .email("ana@example.com")
        .password("supersecret123")
        .create(&app)
        .await;

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_csp_violations(&page).await;
    let sign_in = async || {
        wait_until(&page, "!!document.querySelector('#password')").await;
        page.evaluate(
            "document.querySelector('#email').value = 'ana@example.com';
             document.querySelector('#password').value = 'supersecret123';",
        )
        .await
        .expect("fill the login");
        click(&page, "form[action='/auth/login'] button[type=submit]").await;
    };
    page.goto(format!("{base}/auth/login"))
        .await
        .expect("goto login");
    sign_in().await;
    wait_until(&page, "location.pathname === '/home'").await;

    let block = accounts::Block::by("bruno", "a disputed charge");
    accounts::block(app.state(), app.db(), ana.id, block)
        .await
        .expect("block");
    // The next step ends at the login, and the login at the page of the block.
    page.goto(format!("{base}/demo/projects"))
        .await
        .expect("goto projects");
    wait_until(&page, "location.pathname === '/auth/login'").await;
    sign_in().await;
    wait_until(&page, "location.pathname === '/auth/blocked'").await;
    assert_eq!(text_of(&page, "h2").await, "Your account is blocked");
    page.goto(format!("{base}/demo/projects"))
        .await
        .expect("goto projects");
    wait_until(&page, "location.pathname === '/auth/blocked'").await;
    click(&page, "form[action='/auth/logout'] button").await;
    wait_until(&page, "location.pathname === '/auth/login'").await;

    accounts::unblock(app.db(), ana.id, "bruno")
        .await
        .expect("unblock");
    sign_in().await;
    wait_until(&page, "location.pathname === '/home'").await;

    let _ = browser.close().await;
    handler_task.abort();
}

/// R30: a dead job of `/demo/batch`, found in the panel and retried by its button.
#[rwfw_macros::test]
async fn a_dead_job_retried_in_the_panel() {
    use rwfw_core::jobs::Failures;
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let (app, base) =
        served(rwfw_core::testing::TestApp::builder().config("jobs.panel", true)).await;
    rwfw_core::testing::UserFactory::new()
        .email("ana@example.com")
        .password("supersecret123")
        .permission("jobs.view")
        .permission("jobs.retry")
        .create(&app)
        .await;
    app.post("/demo/batch/run")
        .form(&[("fail", "1"), ("ms", "0")])
        .await;
    app.jobs().drain().await;

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    page.goto(format!("{base}/admin/queues"))
        .await
        .expect("goto the panel");
    wait_until(&page, "!!document.querySelector('#password')").await;
    page.evaluate(
        "document.querySelector('#email').value = 'ana@example.com';
         document.querySelector('#password').value = 'supersecret123';",
    )
    .await
    .expect("fill the login");
    click(&page, "form[action='/auth/login'] button[type=submit]").await;
    wait_until(&page, "location.pathname === '/home'").await;
    page.goto(format!("{base}/admin/queues"))
        .await
        .expect("goto the panel");
    wait_until(&page, "location.pathname === '/admin/queues'").await;
    click(&page, "tbody th a[href^='/admin/queues/']").await;
    wait_until(
        &page,
        "!!document.querySelector('form[action$=\"/retry\"]')",
    )
    .await;
    assert_eq!(text_of(&page, "pre").await, "item 3 fails on purpose");
    click(&page, "form[action$='/retry'] button").await;
    wait_until(&page, "!!document.querySelector('[role=status]')").await;
    wait_until(&page, "!document.querySelector('form[action$=\"/retry\"]')").await;
    let which = Failures::dead().name("demo.batch_item");
    let dead = app.state().jobs.failures(which).await.expect("failures");
    assert!(dead.is_empty(), "{dead:?}");

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_sign_up_confirmed_by_its_link_in_the_browser() {
    if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
        eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
        return;
    }
    let (app, base) = served(
        rwfw_core::testing::TestApp::builder().config("auth.email_confirmation", "required"),
    )
    .await;

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");

    page.goto(format!("{base}/auth/register"))
        .await
        .expect("goto register");
    page.wait_for_navigation().await.expect("register loaded");
    wait_until(
        &page,
        "!!window.Turbo && !!document.querySelector('#email')",
    )
    .await;
    page.evaluate(
        "document.querySelector('#name').value = 'Bea';
         document.querySelector('#email').value = 'bea@example.com';
         document.querySelector('#password').value = 'supersecret123';
         document.querySelector('#password_confirmation').value = 'supersecret123';",
    )
    .await
    .expect("fill the sign-up");
    click(&page, "form[action='/auth/register'] button[type=submit]").await;
    wait_until(
        &page,
        "location.pathname === '/auth/email/sent'
         && document.body.innerText.includes('we sent a link to bea@example.com')",
    )
    .await;

    // The account is made by the link, with the password chosen.
    app.jobs().drain().await.assert_all_completed();
    let path = mailed_path(&app, "bea@example.com", "/auth/email/confirm/");
    page.goto(format!("{base}{path}"))
        .await
        .expect("goto the link");
    page.wait_for_navigation()
        .await
        .expect("confirm page loaded");
    wait_until(&page, "!!document.querySelector('#password')").await;
    page.evaluate("document.querySelector('#password').value = 'supersecret123'")
        .await
        .expect("type the password");
    click(&page, "form button[type=submit]").await;
    wait_until(
        &page,
        "location.pathname === '/home'
         && document.body.innerText.includes('Your account is ready.')
         && !!document.querySelector(\"form[action='/auth/logout']\")",
    )
    .await;

    let _ = browser.close().await;
    handler_task.abort();
}

// --- R23: the live pages, in the browser ---------------------------------------------------------

/// What each live board shows, by the key of its test (the tests run at once, in one process).
#[derive(Clone, Default)]
struct Board {
    state: u64,
    /// How long the board's GET takes.
    slow_ms: u64,
    /// The next GETs of a refresh (`X-Rwfw-Refresh`) that answer 500.
    fails: u64,
    /// The GETs of a refresh (`X-Rwfw-Refresh`) the board received.
    refreshes: u64,
    /// How long only the GETs of a refresh take (after the state is read, as `slow_ms`).
    refresh_slow_ms: u64,
    /// How long the board's slow POST takes.
    post_ms: u64,
}

/// What each page of blocks shows and has been asked, by the key of its test.
#[derive(Clone, Default)]
struct BlockPage {
    state: u64,
    tally: u64,
    /// The GETs of the page, whatever they asked for: what `#stamp` shows.
    renders: u64,
    /// The GETs with `X-Rwfw-Block`, and the last value the header had.
    block_gets: u64,
    last_block: Option<String>,
    /// The GETs of a refresh (`X-Rwfw-Refresh`) without `X-Rwfw-Block`.
    plain_refreshes: u64,
}

static BLOCK_PAGES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, BlockPage>>,
> = std::sync::LazyLock::new(Default::default);

fn set_blocks(key: &str, change: impl FnOnce(&mut BlockPage)) -> BlockPage {
    let mut pages = BLOCK_PAGES.lock().unwrap();
    let page = pages.entry(key.to_string()).or_default();
    change(page);
    page.clone()
}

fn blocks_of(key: &str) -> BlockPage {
    set_blocks(key, |_| {})
}

static BOARDS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Board>>> =
    std::sync::LazyLock::new(Default::default);

fn set_board(key: &str, change: impl FnOnce(&mut Board)) {
    change(BOARDS.lock().unwrap().entry(key.to_string()).or_default());
}

/// Pages of the tests: a board with two streams, another page with a channel of its own, and a
/// page for the signed-in only.
struct LivePages;

impl rwfw_core::module::Module for LivePages {
    fn name(&self) -> &str {
        "live"
    }

    fn routes(&self) -> axum::Router<rwfw_core::app::AppState> {
        use axum::routing::{get, post};
        use rwfw_core::routes::declare;
        axum::Router::new()
            .route(declare("/board/{key}"), get(live_board))
            .route(declare("/board/{key}/slow-post"), post(live_slow_post))
            .route(declare("/other/{key}"), get(live_other))
            .route(declare("/private/{key}"), get(live_private))
            .route(declare("/blocks/{key}"), get(live_blocks))
            .route(declare("/bad-blocks/{key}"), get(live_bad_blocks))
            .route(declare("/framed/{key}"), get(live_framed))
            .route(declare("/framed/{key}/second"), get(live_framed_second))
            .route(declare("/side/{key}"), get(live_side))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[
            (
                "board.html.j2",
                r#"{% extends "layouts/app.html.j2" %}{% block content %}
<p id="state">{{ state }}</p>
<input id="note" type="text" value="">
<form id="slow-form" method="post" action="/live/board/{{ key }}/slow-post">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <button id="slow-send" type="submit">Send</button>
</form>
<a id="to-other" href="{{ route('/live/other/{key}', key=key) }}">Other</a>
<x-stream :channel="channel('live.board.{key}', key=key)" />
<x-stream :channel="channel('live.extra.{key}', key=key)" />
{% endblock %}"#,
            ),
            (
                "other.html.j2",
                r#"{% extends "layouts/app.html.j2" %}{% block content %}
<p id="other">other</p>
<x-stream :channel="channel('live.other.{key}', key=key)" />
{% endblock %}"#,
            ),
            (
                "blocks.html.j2",
                r#"{% extends "layouts/app.html.j2" %}{% block content %}
<p id="stamp">{{ renders }}</p>
<details id="outside"><summary>s</summary>x</details>
{% block items %}<div id="items"><span id="items-state">{{ state }}</span><input id="inside" value=""><x-stream :channel="channel('live.items.{key}', key=key)" block="items" /></div>{% endblock %}
{% block tally %}<div id="tally">{{ tally }}</div>{% endblock %}
<x-stream :channel="channel('live.tally.{key}', key=key)" block="tally" />
<x-stream :channel="channel('live.whole.{key}', key=key)" />
{% endblock %}"#,
            ),
            (
                "bad_blocks.html.j2",
                r#"{% extends "layouts/app.html.j2" %}{% block content %}
<p id="stamp">{{ renders }}</p>
{% block items %}<div id="items"><span id="items-state">{{ state }}</span><x-stream :channel="channel('live.bad.{key}', key=key)" block="items" /></div>{% endblock %}
{% endblock %}"#,
            ),
            (
                "framed.html.j2",
                r#"{% extends "layouts/app.html.j2" %}{% block content %}
<p id="stamp">{{ renders }}</p>
<turbo-frame id="side-{{ key }}" src="{{ route('/live/side/{key}', key=key) }}{% if inside %}?inside=1{% endif %}" target="_top" refresh="morph" data-turbo-permanent></turbo-frame>
{% if not inside %}<x-stream :channel="channel('live.side.{key}', key=key)" :frame="'side-' ~ key" />{% endif %}
{% if second %}<x-stream :channel="channel('live.second.{key}', key=key)" />{% else %}<x-stream :channel="channel('live.page.{key}', key=key)" />{% endif %}
<a id="to-second" href="{{ route('/live/framed/{key}/second', key=key) }}{% if inside %}?inside=1{% endif %}">Second</a>
{% endblock %}"#,
            ),
            (
                "side.html.j2",
                r#"<turbo-frame id="side-{{ key }}"><span id="side-count">{{ gets }}</span>{% if inside %}<x-stream :channel="channel('live.side.{key}', key=key)" :frame="'side-' ~ key" />{% endif %}</turbo-frame>"#,
            ),
            (
                "private.html.j2",
                r#"{% extends "layouts/app.html.j2" %}{% block content %}
<p id="private">private {{ state }}</p>
<x-stream :channel="channel('live.private.{key}', key=key)" />
{% endblock %}"#,
            ),
        ]
    }

    fn channels(&self, c: &mut rwfw_core::streams::Channels) {
        use rwfw_core::streams::rules;
        c.channel("live.board.{key}", rules::anyone);
        c.channel("live.extra.{key}", rules::anyone);
        c.channel("live.other.{key}", rules::anyone);
        c.channel("live.private.{key}", rules::authenticated);
        c.channel("live.items.{key}", rules::anyone);
        c.channel("live.tally.{key}", rules::anyone);
        c.channel("live.whole.{key}", rules::anyone);
        c.channel("live.bad.{key}", rules::anyone);
        c.channel("live.side.{key}", rules::anyone);
        c.channel("live.page.{key}", rules::anyone);
        c.channel("live.second.{key}", rules::anyone);
    }
}

async fn live_board(
    v: rwfw_core::view::View,
    axum::extract::Path(key): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let refresh = headers.contains_key("x-rwfw-refresh");
    let mut fail = false;
    let mut board = Board::default();
    set_board(&key, |found| {
        if refresh {
            found.refreshes += 1;
        }
        if refresh && found.fails > 0 {
            found.fails -= 1;
            fail = true;
        }
        board = found.clone();
    });
    if fail {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    // The state is read before the wait: a slow page shows what was there when it began.
    tokio::time::sleep(Duration::from_millis(board.slow_ms)).await;
    if refresh {
        tokio::time::sleep(Duration::from_millis(board.refresh_slow_ms)).await;
    }
    v.render(
        "live/board",
        serde_json::json!({ "key": key, "state": board.state }),
    )
}

/// A form that takes `post_ms` and answers 422 with the same page: Turbo renders it in place.
async fn live_slow_post(
    v: rwfw_core::view::View,
    axum::extract::Path(key): axum::extract::Path<String>,
) -> axum::response::Response {
    let mut board = Board::default();
    set_board(&key, |found| board = found.clone());
    tokio::time::sleep(Duration::from_millis(board.post_ms)).await;
    let mut response = v.render(
        "live/board",
        serde_json::json!({ "key": key, "state": board.state }),
    );
    *response.status_mut() = axum::http::StatusCode::UNPROCESSABLE_ENTITY;
    response
}

async fn live_other(
    v: rwfw_core::view::View,
    axum::extract::Path(key): axum::extract::Path<String>,
) -> axum::response::Response {
    v.render("live/other", serde_json::json!({ "key": key }))
}

async fn live_private(
    v: rwfw_core::view::View,
    _user: rwfw_core::auth::CurrentUser,
    axum::extract::Path(key): axum::extract::Path<String>,
) -> axum::response::Response {
    v.render(
        "live/private",
        serde_json::json!({ "key": key, "state": 0 }),
    )
}

/// A page with two blocks and a stream of the whole page. `renders` goes up at each GET.
async fn live_blocks(
    v: rwfw_core::view::View,
    axum::extract::Path(key): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let asked = headers
        .get("x-rwfw-block")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let refresh = headers.contains_key("x-rwfw-refresh");
    let page = set_blocks(&key, |found| {
        found.renders += 1;
        if asked.is_some() {
            found.block_gets += 1;
            found.last_block = asked.clone();
        } else if refresh {
            found.plain_refreshes += 1;
        }
    });
    v.render(
        "live/blocks",
        serde_json::json!({
            "key": key,
            "state": page.state,
            "tally": page.tally,
            "renders": page.renders,
        }),
    )
}

/// A page whose answer to a request for its block is made by hand, with two elements in it.
async fn live_bad_blocks(
    v: rwfw_core::view::View,
    axum::extract::Path(key): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if headers.contains_key("x-rwfw-block") {
        set_blocks(&key, |found| found.block_gets += 1);
        return (
            [
                ("x-rwfw-block", "items"),
                ("content-type", "text/html; charset=utf-8"),
            ],
            r#"<template data-rwfw-block="items"><p>a</p><p>b</p></template>"#,
        )
            .into_response();
    }
    let refresh = headers.contains_key("x-rwfw-refresh");
    let page = set_blocks(&key, |found| {
        found.renders += 1;
        if refresh {
            found.plain_refreshes += 1;
        }
    });
    v.render(
        "live/bad_blocks",
        serde_json::json!({ "key": key, "state": page.state, "renders": page.renders }),
    )
}

/// What the pages with a frame have been asked, by the key of their test.
#[derive(Clone, Default)]
struct FramePage {
    /// The GETs of the first page, and those of a refresh (`X-Rwfw-Refresh`).
    renders: u64,
    refreshes: u64,
    /// The same of the second page, which has the same frame and another channel.
    second_renders: u64,
    second_refreshes: u64,
    /// The GETs of the frame: what `#side-count` shows.
    side_gets: u64,
}

static FRAME_PAGES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, FramePage>>,
> = std::sync::LazyLock::new(Default::default);

fn set_frames(key: &str, change: impl FnOnce(&mut FramePage)) -> FramePage {
    let mut pages = FRAME_PAGES.lock().unwrap();
    let page = pages.entry(key.to_string()).or_default();
    change(page);
    page.clone()
}

fn frames_of(key: &str) -> FramePage {
    set_frames(key, |_| {})
}

/// `?inside=1`: the frame's <x-stream> is in the frame's answer, not in the page.
#[derive(serde::Deserialize)]
struct Inside {
    inside: Option<u8>,
}

/// A page with a permanent frame that reloads by its channel, and a channel of its own.
async fn live_framed(
    v: rwfw_core::view::View,
    axum::extract::Path(key): axum::extract::Path<String>,
    axum::extract::Query(inside): axum::extract::Query<Inside>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let refresh = headers.contains_key("x-rwfw-refresh");
    let page = set_frames(&key, |found| {
        found.renders += 1;
        if refresh {
            found.refreshes += 1;
        }
    });
    v.render(
        "live/framed",
        serde_json::json!({
            "key": key,
            "renders": page.renders,
            "inside": inside.inside.is_some(),
            "second": false,
        }),
    )
}

/// The same frame on another page, with another channel.
async fn live_framed_second(
    v: rwfw_core::view::View,
    axum::extract::Path(key): axum::extract::Path<String>,
    axum::extract::Query(inside): axum::extract::Query<Inside>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let refresh = headers.contains_key("x-rwfw-refresh");
    let page = set_frames(&key, |found| {
        found.second_renders += 1;
        if refresh {
            found.second_refreshes += 1;
        }
    });
    v.render(
        "live/framed",
        serde_json::json!({
            "key": key,
            "renders": page.second_renders,
            "inside": inside.inside.is_some(),
            "second": true,
        }),
    )
}

/// The frame's answer: how many times it was asked.
async fn live_side(
    v: rwfw_core::view::View,
    axum::extract::Path(key): axum::extract::Path<String>,
    axum::extract::Query(inside): axum::extract::Query<Inside>,
) -> axum::response::Response {
    let page = set_frames(&key, |found| found.side_gets += 1);
    v.render(
        "live/side",
        serde_json::json!({ "key": key, "gets": page.side_gets, "inside": inside.inside.is_some() }),
    )
}

/// The dogfood with the pages of the tests.
async fn build_live(config: AppConfig) -> anyhow::Result<axum::Router> {
    let mut app = rwfw_core::app::RwfwApp::new(config)
        .web_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web"))
        .template_embed(rwfw_app::embed::template_embed())
        .asset_embed(rwfw_app::embed::asset_embed());
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.module(Box::new(LivePages)).build().await
}

/// The app served under the strict CSP, its bus listening for over the slack of "changed since"
/// (a page from the instance's first 2 s refreshes once at its opening).
async fn live_app(
    builder: rwfw_core::testing::TestAppBuilder,
) -> (
    rwfw_core::testing::TestApp,
    String,
    rwfw_core::testing::TestBus,
) {
    let app = builder
        .config(
            "security.content_security_policy",
            STRICT_CONTENT_SECURITY_POLICY,
        )
        .boot(build_live, rwfw_app::run_migrations)
        .await;
    let bus = app.bus().await;
    let base = app.serve().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    (app, base, bus)
}

/// Record the URL of every `EventSource` the pages of `page` open (`window.__opened`), the
/// errors and warnings they log (`window.__errors`, `window.__warns`) and the CSP violations.
async fn record_streams(page: &chromiumoxide::Page) {
    page.evaluate_on_new_document(
        "window.__opened = []; window.__errors = [];
         const Native = window.EventSource;
         window.EventSource = class extends Native {
           constructor(url, init) { super(url, init); window.__opened.push(String(url)); }
         };
         window.addEventListener('error', (e) => window.__errors.push(String(e.message)));
         const original = console.error.bind(console);
         console.error = (...args) => { window.__errors.push(args.map(String).join(' ')); original(...args); };
         window.__warns = [];
         const warn = console.warn.bind(console);
         console.warn = (...args) => { window.__warns.push(args.map(String).join(' ')); warn(...args); };",
    )
    .await
    .expect("record the streams");
    record_csp_violations(page).await;
}

/// Open `path` and wait for its streams to listen.
async fn open_live(page: &chromiumoxide::Page, base: &str, path: &str) {
    page.goto(format!("{base}{path}"))
        .await
        .unwrap_or_else(|error| panic!("goto {path}: {error}"));
    page.wait_for_navigation().await.expect("page loaded");
    wait_until(page, "!!document.querySelector('rwfw-stream[connected]')").await;
}

async fn publish(app: &rwfw_core::testing::TestApp, channel: &str, id: u64) {
    app.state()
        .bus
        .publish(rwfw_core::bus::Message::new(channel, id))
        .await
        .expect("publish");
}

/// The streams open on the served app, by its `/health`.
async fn open_streams(base: &str) -> u64 {
    let health: serde_json::Value = reqwest::get(format!("{base}/health"))
        .await
        .expect("GET /health")
        .json()
        .await
        .expect("health");
    health["streams"]["open"].as_u64().expect("streams.open")
}

macro_rules! e2e_only {
    () => {
        if std::env::var("RWFW_E2E").ok().as_deref() != Some("1") {
            eprintln!("skipping e2e: set RWFW_E2E=1 (and have Chromium) to run browser tests");
            return;
        }
    };
}

#[rwfw_macros::test]
async fn a_live_list_refreshes_by_morph_when_another_client_publishes() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/blog/posts").await;
    page.evaluate("window.__mark = 'same document'; window.scrollTo(0, 40);")
        .await
        .expect("mark the document");

    // Another client creates a post: the list refreshes in place, without a reload.
    app.sign_in_admin().await;
    app.post("/blog/posts")
        .form(&[
            ("title", "Arrived live"),
            ("body", "A body long enough to pass validation."),
        ])
        .await
        .assert_status(303);
    wait_until(
        &page,
        "document.querySelector('#posts').innerText.includes('Arrived live')",
    )
    .await;
    assert_eq!(eval(&page, "window.__mark").await, "same document");
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([])
    );
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn two_messages_on_a_slow_page_end_on_the_second_state() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/slow").await;

    set_board("slow", |board| {
        board.slow_ms = 1_500;
        board.state = 1;
    });
    publish(&app, "live.board.slow", 1).await;
    // The second message comes while the first refresh's GET is still on its way.
    tokio::time::sleep(Duration::from_millis(400)).await;
    set_board("slow", |board| board.state = 2);
    publish(&app, "live.board.slow", 2).await;
    wait_until_within(
        &page,
        "document.querySelector('#state').textContent.trim() === '2'",
        Duration::from_secs(8),
    )
    .await;

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_refresh_keeps_the_field_in_focus_and_what_was_typed() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/focus").await;
    page.evaluate("const note = document.querySelector('#note'); note.focus(); note.value = 'half a thought';")
        .await
        .expect("type");

    set_board("focus", |board| board.state = 7);
    publish(&app, "live.board.focus", 7).await;
    wait_for_text(&page, "#state", "7").await;
    assert_eq!(
        eval(&page, "document.querySelector('#note').value").await,
        "half a thought"
    );
    assert_eq!(eval(&page, "document.activeElement.id").await, "note");

    let _ = browser.close().await;
    handler_task.abort();
}

/// `/blog/posts/create` for the admin, with its stream open and a count of the page's loads
/// (`window.__loads`), which each refresh adds to.
async fn open_create(page: &chromiumoxide::Page, app: &rwfw_core::testing::TestApp, base: &str) {
    app.sign_in_admin().await;
    let session = app
        .cookie(rwfw_core::auth::SESSION_COOKIE)
        .expect("the admin's session");
    let mut cookie = chromiumoxide::cdp::browser_protocol::network::CookieParam::new(
        rwfw_core::auth::SESSION_COOKIE,
        session,
    );
    cookie.url = Some(format!("{base}/"));
    page.set_cookie(cookie).await.expect("the admin's session");
    page.evaluate_on_new_document(
        "window.__loads = 0; document.addEventListener('turbo:load', () => window.__loads++);",
    )
    .await
    .expect("count the loads");
    open_live(page, base, "/blog/posts/create").await;
    wait_for_precognition(page).await;
    page.evaluate("window.__mark = 'same document'")
        .await
        .expect("mark the document");
}

/// A gap of the bus, which refreshes the whole page, until its morph ends.
async fn refresh_whole(page: &chromiumoxide::Page, bus: &rwfw_core::testing::TestBus) {
    let loads = eval(page, "window.__loads").await.as_u64().expect("loads");
    bus.gap().await;
    wait_until(page, &format!("window.__loads > {loads}")).await;
}

/// A field's error as the page shows it: the message (null when hidden), and the field's mark and
/// red border, which go with it.
async fn field_error(page: &chromiumoxide::Page, name: &str) -> serde_json::Value {
    eval(
        page,
        &format!(
            "(() => {{
               const field = document.querySelector('[name={name}]');
               const place = document.querySelector('#{name}-error');
               return {{ message: place.hidden ? null : place.innerText.trim(),
                         invalid: field.getAttribute('aria-invalid') === 'true',
                         red: field.classList.contains('border-rose-300'),
                         value: field.value }};
             }})()"
        ),
    )
    .await
}

fn shows_an_error(state: &serde_json::Value) -> bool {
    state["message"]
        .as_str()
        .is_some_and(|text| !text.is_empty())
        && state["invalid"] == true
        && state["red"] == true
}

fn shows_no_error(state: &serde_json::Value) -> bool {
    state["message"].is_null() && state["invalid"] == false && state["red"] == false
}

#[rwfw_macros::test]
async fn a_refresh_keeps_an_error_of_live_validation_with_its_field() {
    e2e_only!();
    let (app, base, bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_create(&page, &app, &base).await;

    // A body too short, left: a refresh knows nothing of its error, and it stays.
    let body = click_into(&page, "textarea[name=body]").await;
    body.type_str("short").await.expect("type body");
    body.press_key("Tab").await.expect("leave body");
    wait_until(&page, "!document.querySelector('#body-error').hidden").await;
    let shown = field_error(&page, "body").await;
    assert!(shows_an_error(&shown), "{shown}");
    refresh_whole(&page, &bus).await;
    assert_eq!(field_error(&page, "body").await, shown);

    // The same with the person back in the field, about to fix it.
    let body = click_into(&page, "textarea[name=body]").await;
    refresh_whole(&page, &bus).await;
    assert_eq!(field_error(&page, "body").await, shown);

    // The fix clears the message and the mark, and a refresh brings neither back.
    body.type_str(" but now long enough")
        .await
        .expect("fix body");
    wait_until(&page, "document.querySelector('#body-error').hidden").await;
    let fixed = field_error(&page, "body").await;
    assert!(shows_no_error(&fixed), "{fixed}");
    refresh_whole(&page, &bus).await;
    assert_eq!(field_error(&page, "body").await, fixed);

    // A title typed and then erased is again the empty one of the page's HTML, and has not the
    // focus: its error still holds, and stays.
    let title = click_into(&page, "input[name=title]").await;
    title.type_str("x").await.expect("type title");
    title.press_key("Tab").await.expect("leave title");
    let title = click_into(&page, "input[name=title]").await;
    title.press_key("Backspace").await.expect("erase title");
    title.press_key("Tab").await.expect("leave title again");
    wait_until(&page, "!document.querySelector('#title-error').hidden").await;
    let shown = field_error(&page, "title").await;
    assert!(shows_an_error(&shown), "{shown}");
    assert_eq!(shown["value"], "");
    assert_ne!(eval(&page, "document.activeElement.name").await, "title");
    refresh_whole(&page, &bus).await;
    assert_eq!(field_error(&page, "title").await, shown);

    assert_eq!(eval(&page, "window.__mark").await, "same document");
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));
    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_refresh_keeps_the_servers_error_until_the_field_is_fixed() {
    e2e_only!();
    let (app, base, bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_create(&page, &app, &base).await;

    // The server refuses the form: its error is in the HTML, and in each refresh's.
    page.evaluate(
        "document.querySelector('[name=title]').value = 'Refused';
         document.querySelector('[name=body]').value = 'short';
         document.querySelector(\"form[action='/blog/posts'] button[type=submit]\").click();",
    )
    .await
    .expect("send the form");
    wait_until(
        &page,
        "document.querySelector('[name=body]').defaultValue === 'short'
         && !document.querySelector('#body-error').hidden",
    )
    .await;
    let shown = field_error(&page, "body").await;
    assert!(shows_an_error(&shown), "{shown}");
    refresh_whole(&page, &bus).await;
    assert_eq!(field_error(&page, "body").await, shown);

    // Fixed here and not sent yet: the refresh's HTML still has the error, which is not the
    // field's any more.
    let body = click_into(&page, "textarea[name=body]").await;
    body.type_str(" but now long enough")
        .await
        .expect("fix body");
    // Typing is enough, also for an error that came after the form connected.
    wait_until(&page, "document.querySelector('#body-error').hidden").await;
    body.press_key("Tab").await.expect("leave body");
    let fixed = field_error(&page, "body").await;
    assert!(shows_no_error(&fixed), "{fixed}");
    refresh_whole(&page, &bus).await;
    assert_eq!(field_error(&page, "body").await, fixed);

    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));
    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_failed_refresh_keeps_the_page_and_the_next_one_updates_it() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/fails").await;

    set_board("fails", |board| {
        board.state = 3;
        board.fails = 2;
    });
    publish(&app, "live.board.fails", 3).await;
    // Two refreshes answer 500 (1 s, then 2 s apart): the page stays as it was meanwhile.
    for _ in 0..60 {
        if BOARDS.lock().unwrap()["fails"].fails == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        BOARDS.lock().unwrap()["fails"].fails,
        0,
        "both failures were served"
    );
    assert_eq!(text_of(&page, "#state").await, "0");
    assert!(
        eval(&page, "!!document.querySelector('#note')")
            .await
            .as_bool()
            .unwrap()
    );
    wait_until_within(
        &page,
        "document.querySelector('#state').textContent.trim() === '3'",
        Duration::from_secs(8),
    )
    .await;

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn two_streams_of_a_page_share_one_connection() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/one").await;

    assert_eq!(eval(&page, "window.__opened.length").await, 1);
    let url = eval(&page, "window.__opened[0]").await;
    let url = url.as_str().unwrap();
    assert_eq!(url.matches("c=").count(), 2, "{url}");
    assert_eq!(open_streams(&base).await, 1);
    // Either channel refreshes the page.
    set_board("one", |board| board.state = 4);
    publish(&app, "live.extra.one", 4).await;
    wait_for_text(&page, "#state", "4").await;

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn another_channel_reopens_and_a_cached_page_checks_on_its_way_back() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/nav").await;

    click(&page, "#to-other").await;
    wait_until(&page, "!!document.querySelector('#other')").await;
    wait_until(&page, "window.__opened.length === 2").await;
    assert!(
        eval(&page, "window.__opened[1]")
            .await
            .as_str()
            .unwrap()
            .contains(".live.other.nav."),
        "the other page's channel"
    );

    // Meanwhile the board changed; its page in Turbo's cache does not know.
    set_board("nav", |board| board.state = 9);
    publish(&app, "live.board.nav", 9).await;
    page.evaluate("history.back()").await.expect("back");
    wait_until(&page, "!!document.querySelector('#state')").await;
    wait_until(&page, "window.__opened.length === 3").await;
    assert!(
        eval(&page, "window.__opened[2]")
            .await
            .as_str()
            .unwrap()
            .contains("r=back"),
        "a restored page reopens with r=back"
    );
    wait_for_text(&page, "#state", "9").await;

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_stream_that_ends_reopens_without_losing_the_refresh() {
    e2e_only!();
    let (app, base, _bus) =
        live_app(rwfw_core::testing::TestApp::builder().config("streams.max_lifetime_secs", 3))
            .await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/ends").await;

    // The server ends the stream (its lifetime); a message while it is closed still comes.
    wait_until_within(
        &page,
        "window.__rwfwStreams.stopped?.reason === 'renew'",
        Duration::from_secs(6),
    )
    .await;
    set_board("ends", |board| board.state = 5);
    publish(&app, "live.board.ends", 5).await;
    wait_for_text(&page, "#state", "5").await;
    wait_until(&page, "window.__opened.length >= 2").await;

    let _ = browser.close().await;
    handler_task.abort();
}

/// A TCP proxy in front of the served app: `cut` ends every connection through it, as a restart of
/// the server does, and refuses new ones for a while.
struct CutProxy {
    base: String,
    links: std::sync::Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    refuse_until: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>,
}

impl CutProxy {
    async fn start(upstream: &str) -> Self {
        let upstream = upstream.trim_start_matches("http://").to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let links = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let refuse_until = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (linked, refusing) = (links.clone(), refuse_until.clone());
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let down = refusing
                    .lock()
                    .unwrap()
                    .is_some_and(|until| std::time::Instant::now() < until);
                if down {
                    continue; // dropped: the connection closes at once
                }
                let upstream = upstream.clone();
                let link = tokio::spawn(async move {
                    if let Ok(mut server) = tokio::net::TcpStream::connect(&upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
                linked.lock().unwrap().push(link);
            }
        });
        Self {
            base,
            links,
            refuse_until,
        }
    }

    fn cut(&self, down: Duration) {
        *self.refuse_until.lock().unwrap() = Some(std::time::Instant::now() + down);
        for link in self.links.lock().unwrap().drain(..) {
            link.abort();
        }
    }
}

#[rwfw_macros::test]
async fn a_cut_connection_reopens_without_losing_the_refresh() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let proxy = CutProxy::start(&base).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &proxy.base, "/live/board/cut").await;
    page.evaluate("window.__mark = 'same document'")
        .await
        .expect("mark the document");

    // The server goes away without a stop event; a message comes while the page cannot hear.
    proxy.cut(Duration::from_millis(1_500));
    wait_until(&page, "!document.querySelector('rwfw-stream[connected]')").await;
    set_board("cut", |board| board.state = 8);
    publish(&app, "live.board.cut", 8).await;

    // Back up: the page opens again with `r=retry` and its `since`, and the server owes the refresh.
    wait_until_within(
        &page,
        "document.querySelector('#state').textContent.trim() === '8'",
        Duration::from_secs(15),
    )
    .await;
    let reopened = eval(&page, "window.__opened[window.__opened.length - 1]").await;
    let reopened = reopened.as_str().unwrap();
    assert!(
        reopened.contains("r=retry") && reopened.contains("since="),
        "{reopened}"
    );
    assert_eq!(eval(&page, "window.__mark").await, "same document");
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_logout_in_another_tab_takes_this_one_to_the_login() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let user = rwfw_core::testing::UserFactory::new().create(&app).await;
    app.sign_in(user.id).await;
    let session = app
        .cookie(rwfw_core::auth::SESSION_COOKIE)
        .expect("a session");
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    let mut cookie = chromiumoxide::cdp::browser_protocol::network::CookieParam::new(
        rwfw_core::auth::SESSION_COOKIE,
        session,
    );
    cookie.url = Some(format!("{base}/"));
    page.set_cookie(cookie).await.expect("the session's cookie");
    open_live(&page, &base, "/live/private/out").await;

    // In a window of its own: a tab behind another one is hidden, and a render of Turbo caught
    // half way there waits until it comes back.
    let other = browser
        .new_page(
            chromiumoxide::cdp::browser_protocol::target::CreateTargetParams::builder()
                .url("about:blank")
                .new_window(true)
                .build()
                .expect("a window"),
        )
        .await
        .expect("another tab");
    other
        .goto(format!("{base}/home"))
        .await
        .expect("goto /home");
    other.wait_for_navigation().await.expect("home loaded");
    wait_until(
        &other,
        "!!document.querySelector(\"form[action='/auth/logout']\")",
    )
    .await;
    other
        .evaluate("document.querySelector(\"form[action='/auth/logout']\").requestSubmit()")
        .await
        .expect("sign out");

    wait_until(&page, "location.pathname === '/auth/login'").await;

    let _ = browser.close().await;
    handler_task.abort();
}

/// A confirmation in another tab gives the session a new value: this page checks again, sees the same
/// person and goes on live.
#[rwfw_macros::test]
async fn a_session_with_a_new_value_keeps_this_page_live() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let user = rwfw_core::testing::UserFactory::new().create(&app).await;
    app.sign_in(user.id).await;
    let old = app
        .cookie(rwfw_core::auth::SESSION_COOKIE)
        .expect("a session");
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    let give = async |session: &str| {
        let mut cookie = chromiumoxide::cdp::browser_protocol::network::CookieParam::new(
            rwfw_core::auth::SESSION_COOKIE,
            session,
        );
        cookie.url = Some(format!("{base}/"));
        page.set_cookie(cookie).await.expect("the session's cookie");
    };
    give(&old).await;
    open_live(&page, &base, "/live/private/renewed").await;

    let new = app
        .clock()
        .scope(rwfw_core::auth::confirm_session(app.db(), &old))
        .await
        .unwrap()
        .expect("the session is there");
    give(&new).await;
    rwfw_core::streams::recheck_user(&app.state().bus, app.db(), user.id)
        .await
        .unwrap();
    wait_until(
        &page,
        "window.__opened.length === 2 && !!document.querySelector('rwfw-stream[connected]')",
    )
    .await;
    assert_eq!(
        eval(&page, "location.pathname").await,
        "/live/private/renewed"
    );
    assert_eq!(open_streams(&base).await, 1);

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn another_version_of_the_script_in_the_tab_keeps_the_first() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/twice").await;

    // A deploy's page brings stream.js under another URL: another module, run again.
    page.evaluate(
        "const script = document.createElement('script');
         script.type = 'module';
         script.src = '/__rwfw/assets/stream.js?v=another';
         script.onload = () => { window.__second = true; };
         document.head.appendChild(script);",
    )
    .await
    .expect("load the script again");
    wait_until(&page, "window.__second === true").await;
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));
    assert_eq!(eval(&page, "window.__opened.length").await, 1);

    set_board("twice", |board| board.state = 6);
    publish(&app, "live.board.twice", 6).await;
    wait_for_text(&page, "#state", "6").await;
    assert_eq!(open_streams(&base).await, 1);

    let _ = browser.close().await;
    handler_task.abort();
}

fn refreshes_of(key: &str) -> u64 {
    BOARDS.lock().unwrap().get(key).map_or(0, |b| b.refreshes)
}

#[rwfw_macros::test]
async fn a_refresh_waits_for_the_form_in_flight_and_goes_when_it_ends() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/form").await;

    set_board("form", |board| board.post_ms = 2_000);
    let before = refreshes_of("form");
    page.evaluate("document.querySelector('#slow-send').click()")
        .await
        .expect("send the form");
    tokio::time::sleep(Duration::from_millis(200)).await;
    set_board("form", |board| board.state = 5);
    publish(&app, "live.board.form", 5).await;

    // The form is in flight: the refresh is owed, not sent.
    for _ in 0..10 {
        assert_eq!(
            refreshes_of("form"),
            before,
            "a refresh left during the form"
        );
        assert_eq!(text_of(&page, "#state").await, "0");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The POST answers (422, rendered in place) and the owed refresh goes.
    wait_until_within(
        &page,
        "document.querySelector('#state').textContent.trim() === '5'",
        Duration::from_secs(8),
    )
    .await;
    assert!(refreshes_of("form") > before, "the owed refresh went");

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_refresh_answer_from_before_a_visit_is_dropped_and_asked_again() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/board/gen").await;

    set_board("gen", |board| {
        board.refresh_slow_ms = 1_500;
        board.state = 1;
    });
    publish(&app, "live.board.gen", 1).await;
    // The first refresh's GET is on its way, and will take 1.5 s.
    for _ in 0..50 {
        if refreshes_of("gen") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(refreshes_of("gen"), 1, "the first refresh is in flight");

    // Meanwhile a visit brings the new state and moves the generation.
    set_board("gen", |board| {
        board.state = 2;
        board.refresh_slow_ms = 0;
    });
    page.evaluate("Turbo.visit(location.pathname + '?again=1')")
        .await
        .expect("visit");
    wait_for_text(&page, "#state", "2").await;

    // The old answer (state 1) is dropped and the batch is asked again.
    for _ in 0..100 {
        if refreshes_of("gen") >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(refreshes_of("gen") >= 2, "the refresh was asked again");
    for _ in 0..20 {
        assert_eq!(
            text_of(&page, "#state").await,
            "2",
            "the old answer was applied"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let _ = browser.close().await;
    handler_task.abort();
}

// --- R24: the block of a page, in the browser ----------------------------------------------------

/// Open `/live/blocks/<key>`, mark the document (the `<details>` outside the blocks open) and let
/// the page age.
async fn open_blocks(page: &chromiumoxide::Page, base: &str, key: &str) {
    open_live(page, base, &format!("/live/blocks/{key}")).await;
    page.evaluate(
        "document.querySelector('#outside').open = true; window.__mark = 'same document';",
    )
    .await
    .expect("mark the document");
    // Past the 2 s of slack that `stream.js` allows between the tokens and the page's watermark:
    // the tokens that stay are older than a block's refresh.
    tokio::time::sleep(Duration::from_millis(2_300)).await;
}

#[rwfw_macros::test]
async fn a_block_refreshes_only_its_element() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_blocks(&page, &base, "apply").await;
    assert_eq!(text_of(&page, "#stamp").await, "1");

    set_blocks("apply", |found| found.state = 4);
    publish(&app, "live.items.apply", 4).await;
    wait_for_text(&page, "#items-state", "4").await;

    // The rest of the page was not touched: not rendered again, and not morphed.
    assert_eq!(text_of(&page, "#stamp").await, "1");
    assert_eq!(
        eval(&page, "document.querySelector('#outside').open").await,
        true
    );
    assert_eq!(eval(&page, "window.__mark").await, "same document");
    let found = blocks_of("apply");
    assert_eq!(found.last_block.as_deref(), Some("items"));
    assert_eq!(found.block_gets, 1);
    assert_eq!(found.plain_refreshes, 0);
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));
    assert_eq!(eval(&page, "window.__warns").await, serde_json::json!([]));
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([])
    );

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_block_refresh_keeps_the_field_inside_it() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_blocks(&page, &base, "field").await;
    page.evaluate(
        "const inside = document.querySelector('#inside'); inside.focus(); inside.value = 'half a thought';",
    )
    .await
    .expect("type");

    set_blocks("field", |found| found.state = 9);
    publish(&app, "live.items.field", 9).await;
    wait_for_text(&page, "#items-state", "9").await;
    assert_eq!(
        eval(&page, "document.querySelector('#inside').value").await,
        "half a thought"
    );
    assert_eq!(eval(&page, "document.activeElement.id").await, "inside");
    assert_eq!(blocks_of("field").block_gets, 1);

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn two_channels_in_a_window_ask_for_both_blocks_at_once() {
    e2e_only!();
    let (app, base, _bus) =
        live_app(rwfw_core::testing::TestApp::builder().config("streams.refresh_min_ms", 1_500))
            .await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_blocks(&page, &base, "batch").await;

    // A first refresh (the whole page) arms the window.
    publish(&app, "live.whole.batch", 1).await;
    wait_for_text(&page, "#stamp", "2").await;
    assert_eq!(blocks_of("batch").block_gets, 0);
    // The whole page's morph closed it again: open it for the blocks' turn.
    page.evaluate("document.querySelector('#outside').open = true")
        .await
        .expect("open the details");

    // Two messages inside the window: one refresh, of both channels.
    set_blocks("batch", |found| {
        found.state = 3;
        found.tally = 5;
    });
    publish(&app, "live.items.batch", 2).await;
    publish(&app, "live.tally.batch", 3).await;
    wait_until_within(
        &page,
        "document.querySelector('#items-state').textContent.trim() === '3' && document.querySelector('#tally').textContent.trim() === '5'",
        Duration::from_secs(8),
    )
    .await;
    let found = blocks_of("batch");
    assert_eq!(found.block_gets, 1, "one GET for the two blocks");
    let mut asked: Vec<String> = found
        .last_block
        .expect("the header")
        .split(' ')
        .map(str::to_string)
        .collect();
    asked.sort();
    assert_eq!(asked, ["items", "tally"]);
    // Neither moved the page: the stamp is what the whole page's refresh left.
    assert_eq!(text_of(&page, "#stamp").await, "2");
    assert_eq!(
        eval(&page, "document.querySelector('#outside').open").await,
        true
    );

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_channel_without_a_block_refreshes_the_whole_page() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_blocks(&page, &base, "whole").await;

    set_blocks("whole", |found| found.state = 2);
    publish(&app, "live.whole.whole", 2).await;
    wait_for_text(&page, "#stamp", "2").await;
    wait_for_text(&page, "#items-state", "2").await;
    let found = blocks_of("whole");
    assert_eq!(found.block_gets, 0, "no request for a block");
    assert_eq!(found.last_block, None);
    assert_eq!(found.plain_refreshes, 1);
    assert_eq!(eval(&page, "window.__warns").await, serde_json::json!([]));

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn after_a_block_the_page_is_not_taken_for_a_cached_one() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_blocks(&page, &base, "fresh").await;
    assert_eq!(eval(&page, "window.__opened.length").await, 1);

    // The block carries its own <x-stream>: the morph gives it a token of now, past the other
    // streams' tokens of the page. Without `fresh`, the page looks restored from a cache.
    set_blocks("fresh", |found| found.state = 1);
    publish(&app, "live.items.fresh", 1).await;
    wait_for_text(&page, "#items-state", "1").await;
    // The check runs when the DOM changes, and the first block's morph runs it before the block
    // is counted: the second block's morph is the one that sees the watermark it left.
    set_blocks("fresh", |found| found.state = 2);
    publish(&app, "live.items.fresh", 2).await;
    wait_for_text(&page, "#items-state", "2").await;
    for _ in 0..15 {
        assert_eq!(
            eval(&page, "window.__opened.length").await,
            1,
            "the stream was opened again: {:?}",
            eval(&page, "window.__opened").await
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(blocks_of("fresh").block_gets, 2);

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_bad_answer_for_a_block_refreshes_the_whole_page() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/live/bad-blocks/bad").await;
    assert_eq!(text_of(&page, "#stamp").await, "1");

    set_blocks("bad", |found| found.state = 6);
    publish(&app, "live.bad.bad", 6).await;
    // The block comes with two elements: the client asks for the page, and applies it.
    wait_for_text(&page, "#items-state", "6").await;
    let found = blocks_of("bad");
    assert_eq!(found.block_gets, 1, "the block was asked once");
    assert_eq!(found.plain_refreshes, 1, "and then the whole page");
    assert_eq!(text_of(&page, "#stamp").await, "2");
    // Nothing of the bad answer reached the page.
    assert_eq!(
        eval(&page, "document.querySelectorAll('#items p').length").await,
        0
    );
    let warns = eval(&page, "window.__warns").await;
    assert!(
        warns
            .as_array()
            .unwrap()
            .iter()
            .any(|warn| warn.as_str().unwrap().contains("[rwfw-stream]")),
        "{warns}"
    );

    let _ = browser.close().await;
    handler_task.abort();
}

// --- R24: the blog's list, live, in two tabs ------------------------------------------------------
//
// A form in flight in the tab that listens holds the refresh until it ends: the list has no form,
// so that case is `a_refresh_waits_for_the_form_in_flight_and_goes_when_it_ends`, above.

/// The GETs of `/blog/posts`: the value of `X-Rwfw-Refresh` and of `X-Rwfw-Block`, if any.
type ListGets = std::sync::Arc<std::sync::Mutex<Vec<(Option<String>, Option<String>)>>>;

/// The real app, a layer in front of it that records the headers of the GETs of the list.
async fn build_logged_blog(log: ListGets, config: AppConfig) -> anyhow::Result<axum::Router> {
    let router = rwfw_app::build_router(config).await?;
    Ok(router.layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let log = log.clone();
            async move {
                if request.method() == axum::http::Method::GET
                    && request.uri().path() == "/blog/posts"
                {
                    let header = |name: &str| {
                        request
                            .headers()
                            .get(name)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string)
                    };
                    log.lock()
                        .unwrap()
                        .push((header("x-rwfw-refresh"), header("x-rwfw-block")));
                }
                next.run(request).await
            }
        },
    )))
}

/// The dogfood served on a port, signed in as the admin on the server's side (`app.post` creates a
/// post), its bus listening and past the first 2 s, as `live_app`.
async fn blog_app() -> (
    rwfw_core::testing::TestApp,
    String,
    ListGets,
    rwfw_core::testing::TestBus,
) {
    let log = ListGets::default();
    let app = rwfw_core::testing::TestApp::builder()
        .config(
            "security.content_security_policy",
            STRICT_CONTENT_SECURITY_POLICY,
        )
        .boot(
            {
                let log = log.clone();
                async move |config| build_logged_blog(log, config).await
            },
            rwfw_app::run_migrations,
        )
        .await;
    app.sign_in_admin().await;
    let bus = app.bus().await;
    let base = app.serve().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    (app, base, log, bus)
}

#[rwfw_macros::test]
async fn a_post_created_elsewhere_refreshes_only_the_block_of_the_list() {
    e2e_only!();
    let (app, base, log, _bus) = blog_app().await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    // Tab B: anonymous, on the list.
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_live(&page, &base, "/blog/posts").await;
    // Past the slack of `stream.js`, so a block's refresh does not look like a cached page's.
    tokio::time::sleep(Duration::from_millis(2_300)).await;
    // A field the server does not have, before the block: a morph of the page would erase it.
    page.evaluate(
        "const typed = document.createElement('input');
         typed.id = 'typed';
         document.querySelector('#posts').before(typed);
         typed.value = 'meio digitado';
         typed.focus();
         window.__mark = 'same document';",
    )
    .await
    .expect("type outside the block");
    let gets_before = log.lock().unwrap().len();

    let title = format!("Live block {}", uuid::Uuid::new_v4().simple());
    app.post("/blog/posts")
        .form(&[
            ("title", title.as_str()),
            ("body", "A body long enough to pass validation."),
        ])
        .await
        .assert_status(303);
    wait_until_within(
        &page,
        &format!(
            "document.querySelector('#posts').innerText.includes({})",
            serde_json::to_string(&title).unwrap()
        ),
        Duration::from_secs(8),
    )
    .await;

    assert_eq!(
        eval(&page, "document.querySelector('#typed').value").await,
        "meio digitado"
    );
    assert_eq!(eval(&page, "document.activeElement.id").await, "typed");
    assert_eq!(eval(&page, "window.__mark").await, "same document");
    // The server saw one refresh, for the block, and none for the page.
    let gets: Vec<_> = log.lock().unwrap()[gets_before..].to_vec();
    assert_eq!(
        gets,
        [(Some("1".to_string()), Some("posts".to_string()))],
        "the GETs of the list since the page opened"
    );
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));
    assert_eq!(eval(&page, "window.__warns").await, serde_json::json!([]));
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([])
    );

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_post_created_in_one_tab_shows_in_the_list_of_the_other() {
    e2e_only!();
    let (app, base, log, _bus) = blog_app().await;
    let session = app
        .cookie(rwfw_core::auth::SESSION_COOKIE)
        .expect("the admin's session");
    // Two browsers, so the tabs share no cookies: A is the admin, B is anonymous.
    let (mut browser_a, mut handler_a, _profile_a) = launch_browser().await;
    let task_a = tokio::spawn(async move { while handler_a.next().await.is_some() {} });
    let (mut browser_b, mut handler_b, _profile_b) = launch_browser().await;
    let task_b = tokio::spawn(async move { while handler_b.next().await.is_some() {} });

    let tab_b = browser_b.new_page("about:blank").await.expect("tab B");
    record_streams(&tab_b).await;
    open_live(&tab_b, &base, "/blog/posts").await;
    tokio::time::sleep(Duration::from_millis(2_300)).await;
    tab_b
        .evaluate("window.__mark = 'same document'")
        .await
        .expect("mark B");
    let gets_before = log.lock().unwrap().len();

    let tab_a = browser_a.new_page("about:blank").await.expect("tab A");
    let mut cookie = chromiumoxide::cdp::browser_protocol::network::CookieParam::new(
        rwfw_core::auth::SESSION_COOKIE,
        session,
    );
    cookie.url = Some(format!("{base}/"));
    tab_a.set_cookie(cookie).await.expect("A's session");
    tab_a
        .goto(format!("{base}/blog/posts/create"))
        .await
        .expect("goto create");
    tab_a.wait_for_navigation().await.expect("create loaded");
    wait_until(
        &tab_a,
        "!!window.Turbo && !!document.querySelector('textarea[name=body]')",
    )
    .await;
    let title = format!("Two tabs {}", uuid::Uuid::new_v4().simple());
    tab_a
        .evaluate(format!(
            "document.querySelector('input[name=title]').value = {};
             document.querySelector('textarea[name=body]').value = 'A body long enough to pass validation.';",
            serde_json::to_string(&title).unwrap()
        ))
        .await
        .expect("fill the form");
    tab_a
        .find_element("form[action='/blog/posts'] button[type=submit]")
        .await
        .expect("create button")
        .click()
        .await
        .expect("click create");

    // A went to the post; B, which never navigated, shows it in its list.
    wait_until_within(
        &tab_a,
        &format!(
            "/^\\/blog\\/posts\\/[^/]+$/.test(location.pathname) && document.body.innerText.includes({})",
            serde_json::to_string(&title).unwrap()
        ),
        Duration::from_secs(8),
    )
    .await;
    wait_until_within(
        &tab_b,
        &format!(
            "document.querySelector('#posts').innerText.includes({})",
            serde_json::to_string(&title).unwrap()
        ),
        Duration::from_secs(8),
    )
    .await;
    assert_eq!(eval(&tab_b, "window.__mark").await, "same document");
    assert_eq!(eval(&tab_b, "location.pathname").await, "/blog/posts");
    let refreshes: Vec<_> = log.lock().unwrap()[gets_before..]
        .iter()
        .filter(|(refresh, _)| refresh.is_some())
        .cloned()
        .collect();
    assert_eq!(
        refreshes,
        [(Some("1".to_string()), Some("posts".to_string()))]
    );
    assert_eq!(eval(&tab_b, "window.__errors").await, serde_json::json!([]));

    let _ = browser_a.close().await;
    let _ = browser_b.close().await;
    task_a.abort();
    task_b.abort();
}

/// Open a page with a frame and wait for the frame's first answer.
async fn open_framed(page: &chromiumoxide::Page, base: &str, path: &str) {
    open_live(page, base, path).await;
    wait_for_text(page, "#side-count", "1").await;
    page.evaluate("window.__mark = 'same document';")
        .await
        .expect("mark the document");
}

#[rwfw_macros::test]
async fn a_message_for_a_frame_reloads_the_frame_and_not_the_page() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_framed(&page, &base, "/live/framed/only").await;

    publish(&app, "live.side.only", 1).await;
    wait_for_text(&page, "#side-count", "2").await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let found = frames_of("only");
    assert_eq!(
        (found.renders, found.refreshes),
        (1, 0),
        "the page was not asked again"
    );
    assert_eq!(found.side_gets, 2);
    assert_eq!(eval(&page, "window.__mark").await, "same document");
    assert_eq!(eval(&page, "window.__opened.length").await, 1);
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));
    assert_eq!(eval(&page, "window.__warns").await, serde_json::json!([]));
    assert_eq!(
        eval(&page, "window.__violations").await,
        serde_json::json!([])
    );

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_frame_and_the_page_together_reload_both() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_framed(&page, &base, "/live/framed/mixed").await;

    publish(&app, "live.side.mixed", 1).await;
    publish(&app, "live.page.mixed", 1).await;
    wait_for_text(&page, "#stamp", "2").await;
    wait_for_text(&page, "#side-count", "2").await;
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let found = frames_of("mixed");
    assert_eq!((found.renders, found.refreshes), (2, 1));
    // The page's refresh leaves the permanent frame alone: one reload, by its channel.
    assert_eq!(found.side_gets, 2);
    assert_eq!(eval(&page, "window.__mark").await, "same document");

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_refresh_of_everything_also_reloads_the_permanent_frame() {
    e2e_only!();
    let (_app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_framed(&page, &base, "/live/framed/all").await;

    // What the server sends after a gap: `1`, everything.
    page.evaluate(
        "const m = window.__rwfwStreams;
         m.refreshEvent(m.current, new MessageEvent('rwfw-refresh', { data: '1', lastEventId: '' }));",
    )
    .await
    .expect("a refresh of everything");
    wait_for_text(&page, "#stamp", "2").await;
    wait_for_text(&page, "#side-count", "2").await;
    let found = frames_of("all");
    assert_eq!((found.renders, found.refreshes, found.side_gets), (2, 1, 2));

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn the_token_of_a_permanent_frame_does_not_age_the_next_page() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    // The frame's <x-stream> is inside the frame: its token is as old as the frame.
    open_framed(&page, &base, "/live/framed/aged?inside=1").await;

    // The second page's channel changes after the frame's token and before the second page is
    // rendered, past the 2 s of slack on each side.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    publish(&app, "live.second.aged", 1).await;
    tokio::time::sleep(Duration::from_millis(3_000)).await;
    click(&page, "#to-second").await;
    wait_until(&page, "location.pathname.endsWith('/second')").await;
    wait_until(&page, "!!document.querySelector('rwfw-stream[connected]')").await;
    tokio::time::sleep(Duration::from_millis(2_500)).await;

    // The frame came along without a reload, and the second page was not refreshed: the
    // stream opened with the second page's age, not the frame's.
    let found = frames_of("aged");
    assert_eq!(
        found.side_gets, 1,
        "the permanent frame was not asked again"
    );
    assert_eq!(
        (found.second_renders, found.second_refreshes),
        (1, 0),
        "the visit refreshed the page: {:?}",
        eval(&page, "window.__opened").await
    );
    assert_eq!(eval(&page, "window.__mark").await, "same document");

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_held_frame_reloads_once_the_page_lets_it() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_framed(&page, &base, "/live/framed/held").await;
    page.evaluate(
        "window.__hold = true;
         document.addEventListener('rwfw:before-frame-reload', (event) => {
           if (window.__hold) event.preventDefault();
         });",
    )
    .await
    .expect("hold the frame");

    publish(&app, "live.side.held", 1).await;
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    assert_eq!(
        text_of(&page, "#side-count").await,
        "1",
        "held, the frame waits"
    );
    page.evaluate("window.__hold = false;")
        .await
        .expect("let it go");
    wait_for_text(&page, "#side-count", "2").await;
    assert_eq!(frames_of("held").refreshes, 0);

    let _ = browser.close().await;
    handler_task.abort();
}

#[rwfw_macros::test]
async fn a_burst_for_a_frame_reloads_it_once_or_twice() {
    e2e_only!();
    let (app, base, _bus) = live_app(rwfw_core::testing::TestApp::builder()).await;
    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    open_framed(&page, &base, "/live/framed/burst").await;

    for id in 1..=6 {
        publish(&app, "live.side.burst", id).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    wait_for_text(&page, "#side-count", "2").await;
    tokio::time::sleep(Duration::from_millis(4_500)).await;
    let found = frames_of("burst");
    // One reload, and at most one more for the messages after it, 2 s later.
    assert!(
        (2..=3).contains(&found.side_gets),
        "{} GETs of the frame",
        found.side_gets
    );
    assert_eq!((found.renders, found.refreshes), (1, 0));

    let _ = browser.close().await;
    handler_task.abort();
}

/// R37: a page with a form, its errors, `old` and flash, and a stream.
struct FlashPages;

impl rwfw_core::module::Module for FlashPages {
    fn name(&self) -> &str {
        "flashy"
    }

    fn routes(&self) -> axum::Router<rwfw_core::app::AppState> {
        use axum::routing::{get, post};
        use rwfw_core::routes::declare;
        axum::Router::new()
            .route(declare("/page"), get(flashy_page))
            .route(declare("/save"), post(flashy_save))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[(
            "page.html.j2",
            r#"{% extends "layouts/app.html.j2" %}{% block content %}
<p id="err">{{ errors.title }}</p><p id="flash-message">{{ flash.success }}</p>
<form id="flash-form" method="post" action="{{ route('/flashy/save') }}">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <input id="title" name="title" value="{{ old.title }}">
  <input id="note" name="note" value="{{ old.note }}">
  <button id="send" type="submit">Send</button>
</form>
<x-stream :channel="channel('flashy.board')" />
{% endblock %}"#,
        )]
    }

    fn channels(&self, c: &mut rwfw_core::streams::Channels) {
        c.channel("flashy.board", rwfw_core::streams::rules::anyone);
    }
}

async fn flashy_page(v: rwfw_core::view::View) -> axum::response::Response {
    v.render("flashy/page", serde_json::json!({}))
}

#[derive(serde::Deserialize)]
struct FlashyForm {
    title: String,
    #[allow(dead_code)]
    #[serde(default)]
    note: String,
}

/// An empty title fails validation; anything else is saved with a flash.
async fn flashy_save(
    axum::extract::Form(form): axum::extract::Form<FlashyForm>,
) -> Result<axum::response::Response, rwfw_core::error::AppError> {
    use axum::response::IntoResponse;
    use rwfw_core::view::RedirectExt;
    if form.title.trim().is_empty() {
        return Err(rwfw_core::error::AppError::Validation(
            [("title".to_string(), vec!["Title is required".to_string()])].into(),
        ));
    }
    Ok(axum::response::Redirect::to("/flashy/page")
        .with_success("Saved")
        .into_response())
}

async fn build_flashy(config: AppConfig) -> anyhow::Result<axum::Router> {
    let mut app = rwfw_core::app::RwfwApp::new(config)
        .web_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web"))
        .template_embed(rwfw_app::embed::template_embed())
        .asset_embed(rwfw_app::embed::asset_embed());
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.module(Box::new(FlashPages)).build().await
}

/// A form's errors, its `old` input and a flash survive the refresh of the page's stream. The
/// boot has no wait for the bus's first 2 s on purpose: the page refreshes itself at its opening
/// ("changed since"), and `gap()` forces one more, as a bus that listens again does. Before R37
/// the page took the row and the refresh found nothing, so the errors went away.
#[rwfw_macros::test]
async fn the_errors_and_the_flash_survive_the_refresh_of_the_stream() {
    e2e_only!();
    let app = rwfw_core::testing::TestApp::builder()
        .config(
            "security.content_security_policy",
            STRICT_CONTENT_SECURITY_POLICY,
        )
        .boot(build_flashy, rwfw_app::run_migrations)
        .await;
    let bus = app.bus().await;
    let base = app.serve().await;

    let (mut browser, mut handler, _profile) = launch_browser().await;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await.expect("new page");
    record_streams(&page).await;
    // Count the page's refreshes (`X-Rwfw-Refresh`), to know when one has come and gone.
    page.evaluate_on_new_document(
        "window.__refreshes = 0; const native = window.fetch.bind(window);
         window.fetch = (input, init) => {
           if (init && init.headers && init.headers['X-Rwfw-Refresh']) window.__refreshes++;
           return native(input, init);
         };",
    )
    .await
    .expect("count the refreshes");
    open_live(&page, &base, "/flashy/page").await;

    // A form with no title: back to the page with the error and what was typed in `note`.
    eval(&page, "document.querySelector('#note').value = 'kept'").await;
    page.find_element("#send")
        .await
        .expect("send")
        .click()
        .await
        .expect("click send");
    wait_for_text(&page, "#err", "Title is required").await;
    assert_eq!(
        eval(&page, "document.querySelector('#note').defaultValue").await,
        "kept"
    );
    assert!(
        eval(
            &page,
            "document.querySelector('rwfw-stream').getAttribute('flash')"
        )
        .await
        .is_string()
    );

    let before = eval(&page, "window.__refreshes").await.as_u64().unwrap();
    bus.gap().await;
    wait_until(&page, &format!("window.__refreshes > {before}")).await;
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert_eq!(
        eval(&page, "document.querySelector('#err').textContent").await,
        "Title is required"
    );
    assert_eq!(
        eval(&page, "document.querySelector('#note').defaultValue").await,
        "kept"
    );

    // A form that works: the flash stays through a refresh as well.
    eval(&page, "document.querySelector('#title').value = 'Hello'").await;
    page.find_element("#send")
        .await
        .expect("send")
        .click()
        .await
        .expect("click send");
    wait_for_text(&page, "#flash-message", "Saved").await;
    let before = eval(&page, "window.__refreshes").await.as_u64().unwrap();
    bus.gap().await;
    wait_until(&page, &format!("window.__refreshes > {before}")).await;
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert_eq!(
        eval(
            &page,
            "document.querySelector('#flash-message').textContent"
        )
        .await,
        "Saved"
    );
    assert_eq!(eval(&page, "window.__errors").await, serde_json::json!([]));

    let _ = browser.close().await;
    handler_task.abort();
}
