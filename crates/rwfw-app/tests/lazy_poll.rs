//! R08: `<x-lazy>` and `<x-poll>`, the demo pages that use them, and the boot check on their `src`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use common::TestApp;
use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::reactive::minijinja;
use rwfw_core::view::{TemplateRoot, ViewRenderer};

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
    let dir = std::env::temp_dir().join(format!("rwfw_lazy_poll_{}_{n}", std::process::id()));
    std::fs::create_dir_all(dir.join("templates")).unwrap();
    std::fs::write(dir.join("templates/probe.html.j2"), template).unwrap();
    dir
}

/// Render `template` with the app's components (`crates/rwfw-app/web/templates/components`).
fn render(template: &str, ctx: minijinja::Value) -> Result<String, minijinja::Error> {
    let app_templates = Path::new(env!("CARGO_MANIFEST_DIR")).join("web/templates");
    let probe = web_root_with(template).join("templates");
    let view = ViewRenderer::new(vec![
        TemplateRoot::app(app_templates),
        TemplateRoot::app(probe),
    ]);
    view.render_to_string("probe", ctx)
}

/// The error and its causes: the component's error is the source of the include's.
fn chain(error: &minijinja::Error) -> String {
    let mut out = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        out.push_str(" / ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

fn render_ok(template: &str) -> String {
    render(template, minijinja::context! {}).unwrap_or_else(|error| panic!("{error:#}"))
}

/// The start tag of the element whose start tag begins with `open`.
fn start_tag<'a>(html: &'a str, open: &str) -> &'a str {
    let start = html
        .find(open)
        .unwrap_or_else(|| panic!("no {open} in {html}"));
    let end = start + html[start..].find('>').unwrap() + 1;
    &html[start..end]
}

#[test]
fn lazy_renders_a_lazy_frame_with_the_skeleton_and_the_error_slot() {
    let html = render_ok(
        r#"<x-lazy id="stats" src="/dashboard/stats">
  <div class="skeleton"></div>
  <x-slot name="error"><p>Não deu para carregar.</p></x-slot>
</x-lazy>"#,
    );
    let frame = start_tag(&html, "<turbo-frame");
    for attr in [
        r#"id="stats""#,
        r#"loading="lazy""#,
        r#"target="_top""#,
        r#"refresh="morph""#,
        r#"data-controller="lazy""#,
    ] {
        assert!(frame.contains(attr), "{attr} missing: {frame}");
    }
    // A literal `src` is escaped by the autoescape; the browser reads it back as written.
    assert!(
        frame.contains(r#"src="&#x2f;dashboard&#x2f;stats""#),
        "{frame}"
    );
    assert!(!frame.contains(" complete"), "{frame}");
    assert!(
        html.contains(
            r#"<template data-lazy-target="error"><p>Não deu para carregar.</p></template>"#
        ),
        "{html}"
    );
    assert!(html.contains(r#"<div class="skeleton"></div>"#), "{html}");
    assert!(!html.contains("x-slot"), "{html}");
}

#[test]
fn lazy_without_an_error_slot_has_a_default_and_takes_eager_and_classes() {
    let html = render_ok(
        r#"<x-lazy id="totals" :src="'/totals'" loading="eager" class="block p-4" data-kind="card"></x-lazy>"#,
    );
    let frame = start_tag(&html, "<turbo-frame");
    assert!(frame.contains(r#"loading="eager""#), "{frame}");
    assert!(frame.contains(r#"class="block p-4""#), "{frame}");
    assert!(frame.contains(r#"data-kind="card""#), "{frame}");
    // The text is a key of the app's catalog (R38), which a renderer without a boot does not
    // load; `demo_i18n.rs` reads it in the app.
    assert!(
        html.contains("app.components.lazy.error"),
        "default error text: {html}"
    );
}

#[test]
fn poll_with_a_body_comes_disabled_with_its_controller_inside() {
    let html =
        render_ok(r#"<x-poll id="job" every="5s" src="/exports/7" class="block">40%</x-poll>"#);
    let frame = start_tag(&html, "<turbo-frame");
    for attr in [
        r#"id="job""#,
        r#"target="_top""#,
        r#"refresh="morph""#,
        " disabled",
        r#"class="block""#,
    ] {
        assert!(frame.contains(attr), "{attr} missing: {frame}");
    }
    assert!(!frame.contains("data-controller"), "{frame}");
    assert!(!frame.contains("loading="), "{frame}");
    assert!(
        html.contains(
            r#"<span hidden data-controller="poll" data-poll-every-value="5000"></span>40%"#
        ),
        "{html}"
    );
}

#[test]
fn poll_with_an_empty_body_loads_at_once() {
    let html = render_ok(r#"<x-poll id="job" src="/exports/7" />"#);
    let frame = start_tag(&html, "<turbo-frame");
    assert!(!frame.contains(" disabled"), "{frame}");
    assert!(
        html.contains(r#"data-poll-every-value="10000""#),
        "the default is 10s: {html}"
    );
}

#[test]
fn poll_until_true_leaves_the_controller_out() {
    let template = r#"<x-poll id="job" every="5s" src="/exports/7" :until="done">{{ 100 if done else 40 }}%</x-poll>"#;
    let running = render(template, minijinja::context! { done => false }).unwrap();
    assert!(running.contains(r#"data-controller="poll""#), "{running}");
    let done = render(template, minijinja::context! { done => true }).unwrap();
    assert!(!done.contains("data-controller"), "{done}");
    assert!(done.contains("100%"), "{done}");
}

#[test]
fn in_their_own_frame_answer_lazy_and_poll_leave_src_out() {
    // Turbo refuses a matching frame whose `src` is the URL it came from.
    for template in [
        r#"<x-poll id="job" src="/exports/7">40%</x-poll>"#,
        r#"<x-lazy id="job" src="/exports/7">...</x-lazy>"#,
    ] {
        let own = render(template, minijinja::context! { turbo_frame => "job" }).unwrap();
        assert!(!start_tag(&own, "<turbo-frame").contains("src="), "{own}");
        let other = render(template, minijinja::context! { turbo_frame => "sidebar" }).unwrap();
        assert!(
            start_tag(&other, "<turbo-frame").contains("src="),
            "{other}"
        );
    }
}

#[test]
fn poll_with_a_bad_interval_breaks_the_render() {
    for (every, expected) in [
        ("10", "is not a duration"),
        ("fast", "is not a duration"),
        ("500ms", "shorter than the minimum, 1s"),
    ] {
        let error = render(
            &format!(r#"<x-poll id="job" every="{every}" src="/x" :until="true">x</x-poll>"#),
            minijinja::context! {},
        )
        .unwrap_err();
        let message = chain(&error);
        assert!(message.contains(expected), "{every}: {message}");
    }
}

#[tokio::test]
async fn the_lazy_demo_loads_each_panel_from_its_route() {
    let app = app_or_skip!("the_lazy_demo_loads_each_panel_from_its_route");

    let page = app.get("/demo/lazy").send().await.unwrap();
    assert_eq!(page.status(), reqwest::StatusCode::OK);
    let page = page.text().await.unwrap();
    for id in ["stats", "broken", "below"] {
        let frame = start_tag(&page, &format!(r#"<turbo-frame id="{id}""#));
        assert!(
            frame.contains(&format!(r#"src="/demo/lazy/{id}""#)),
            "{frame}"
        );
        assert!(frame.contains(r#"data-controller="lazy""#), "{frame}");
    }
    assert!(
        !page.contains("Load #"),
        "the page does not wait for the panels"
    );

    // The frame gets the `stats` block alone; a direct visit gets a page.
    let frame = app
        .get("/demo/lazy/stats")
        .header("Turbo-Frame", "stats")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        frame
            .trim_start()
            .starts_with(r#"<turbo-frame id="stats">"#),
        "{frame}"
    );
    assert!(
        frame.contains("Load #") && !frame.contains("<html"),
        "{frame}"
    );
    let direct = app
        .get("/demo/lazy/stats")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        direct.contains("<html") && direct.contains("Load #"),
        "{direct}"
    );

    let broken = app.get("/demo/lazy/broken").send().await.unwrap();
    assert_eq!(broken.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(broken.headers()["content-type"], "application/json");
}

#[tokio::test]
async fn the_poll_demo_answers_a_poll_with_the_job_block() {
    let app = app_or_skip!("the_poll_demo_answers_a_poll_with_the_job_block");

    let token = app.csrf_token("/demo/poll").await;
    let started = app
        .post("/demo/poll")
        .form(&[("_csrf", token.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(started.status(), reqwest::StatusCode::SEE_OTHER);
    let location = started.headers()["location"].to_str().unwrap().to_string();
    assert!(location.starts_with("/demo/poll?job="), "{location}");

    let page = app
        .get(&location)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let frame = start_tag(&page, r#"<turbo-frame id="job""#);
    assert!(
        frame.contains(&format!(r#"src="{location}""#)),
        "the poll asks the page itself: {frame}"
    );
    assert!(frame.contains(" disabled"), "{frame}");

    for polls in 1..=2 {
        let block = app
            .get(&location)
            .header("Turbo-Frame", "job")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            block.trim_start().starts_with(r#"<turbo-frame id="job""#),
            "{block}"
        );
        assert!(!block.contains("<html"), "{block}");
        assert!(
            !start_tag(&block, "<turbo-frame").contains("src="),
            "the answer points the frame at itself: {block}"
        );
        assert!(block.contains(r#"data-controller="poll""#), "{block}");
        assert!(
            block.contains(&format!(r#"<span id="job-polls">{polls}</span>"#)),
            "{block}"
        );
    }
}

/// Build the app with every module and a web root holding `template`.
async fn build_with(template: &str) -> anyhow::Result<axum::Router> {
    let config = AppConfig::for_test_sqlite(":memory:")?;
    let mut app = RwfwApp::new(config).web_root(web_root_with(template));
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.build().await
}

#[tokio::test]
async fn the_boot_checks_the_src_of_lazy_and_poll() {
    let error = build_with(
        "<x-lazy id=\"stats\" :src=\"route('/demo/lazy/stat')\"></x-lazy>\n\
         <x-poll id=\"job\" :src=\"route('/demo/poll')\">x</x-poll>",
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.starts_with("route check failed: 1 link to fix"),
        "{error}"
    );
    assert!(
        error.contains("probe.html.j2:1  route(\"/demo/lazy/stat\")"),
        "{error}"
    );
    assert!(
        error.contains("did you mean \"/demo/lazy/stats\"?"),
        "{error}"
    );
}
