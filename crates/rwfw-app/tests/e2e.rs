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

use chromiumoxide::{Browser, BrowserConfig};
use common::TestApp;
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

    // Record what Turbo sends and receives, and any missing-frame error.
    page.evaluate(
        "window.__rwfw_marker = 'kept';
         window.__frame = { requests: [], fragments: [], missing: false };
         document.addEventListener('turbo:before-fetch-request', (e) => {
           window.__frame.requests.push(e.detail.fetchOptions.headers['Turbo-Frame'] || null);
         });
         document.addEventListener('turbo:before-fetch-response', async (e) => {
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
