//! R37: the flash a page showed survives the refresh of its stream. A form fails, the redirect
//! brings the page, and the refresh (`X-Rwfw-Refresh` with the key the `<rwfw-stream>` carries)
//! shows the same errors, `old` and flash again, for that render and that session only.
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use axum::Router;
use axum::response::{Redirect, Response};
use axum::routing::{get, post};
use chrono::Duration;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::migration::MigrationReport;
use rwfw_core::module::Module;
use rwfw_core::streams::{Channels, rules};
use rwfw_core::testing::{TestApp, TestResponse};
use rwfw_core::view::{RedirectExt, View};
use rwfw_macros::input;
use serde_json::json;
use validator::Validate;

#[input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
struct Contact {
    #[validate(length(min = 1, message = "Name is required"))]
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    note: String,
}

struct Pages;

#[async_trait::async_trait]
impl Module for Pages {
    fn name(&self) -> &str {
        "t"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/page", get(page))
            .route("/hop", get(|| async { Redirect::to("/t/page") }))
            .route("/ping", get(|| async { "pong" }))
            .route(
                "/contact",
                post(|input: Contact| async move {
                    Redirect::to("/t/page").with_success(format!("Thanks, {}", input.name))
                }),
            )
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[(
            "page.html.j2",
            "<main><x-stream :channel=\"channel('t.board')\" />\
             <p id=\"error\">{{ errors.name }}</p><p id=\"old\">{{ old.note }}</p>\
             <p id=\"flash\">{{ flash.success }}</p></main>",
        )]
    }

    fn channels(&self, c: &mut Channels) {
        c.channel("t.board", rules::anyone);
    }
}

async fn page(v: View) -> Response {
    v.render("t/page", json!({}))
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Pages)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = rwfw_core::migration::run_pending_migrations(&db, &[]).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::boot(build, run_migrations).await
}

/// A form sent from `/t/page` that fails validation; the redirect is not followed.
async fn fail(app: &TestApp) -> TestResponse {
    app.post("/t/contact")
        .from("/t/page")
        .accept_turbo_stream()
        .form(&[("name", ""), ("note", "kept")])
        .send()
        .await
        .assert_redirect("/t/page")
}

/// A form that works and leaves a flash.
async fn succeed(app: &TestApp) {
    app.post("/t/contact")
        .from("/t/page")
        .accept_turbo_stream()
        .form(&[("name", "Ana")])
        .send()
        .await
        .assert_redirect("/t/page");
}

/// The key of the page's `<rwfw-stream>`, when it has one.
fn key_of(page: &TestResponse) -> Option<String> {
    page.select("rwfw-stream")
        .first()
        .and_then(|node| node.attr("flash"))
        .map(str::to_string)
}

/// The refresh of `stream.js`: a GET with `X-Rwfw-Refresh`, and the key when there is one.
async fn refresh(app: &TestApp, key: Option<&str>) -> TestResponse {
    let request = app.get("/t/page").header("x-rwfw-refresh", "1");
    match key {
        Some(key) => request.header("x-rwfw-flash", key),
        None => request,
    }
    .send()
    .await
    .assert_ok()
}

#[rwfw_macros::test(app = app)]
async fn the_refresh_with_the_key_shows_the_errors_the_old_input_and_the_flash(app: TestApp) {
    fail(&app).await;
    let page = app.get("/t/page").send().await.assert_ok();
    assert_eq!(page.select("#error")[0].text(), "Name is required");
    assert_eq!(page.select("#old")[0].text(), "kept");
    let key = key_of(&page).expect("the stream carries the key");
    assert_eq!(key.len(), 43, "32 bytes, base64url: {key}");
    // The page took the cookie.
    assert_eq!(app.cookie("rwfw_flash"), None);

    let again = refresh(&app, Some(&key)).await;
    assert_eq!(again.select("#error")[0].text(), "Name is required");
    assert_eq!(again.select("#old")[0].text(), "kept");
    assert_eq!(key_of(&again).as_deref(), Some(key.as_str()));
    // The same key, so the refreshes that follow work too, and they set no cookie.
    let third = refresh(&app, Some(&key)).await;
    assert_eq!(third.select("#error")[0].text(), "Name is required");
    assert!(third.headers().get("set-cookie").is_none());

    // A flash message works the same way.
    succeed(&app).await;
    let page = app.get("/t/page").send().await.assert_ok();
    assert_eq!(page.select("#flash")[0].text(), "Thanks, Ana");
    let key = key_of(&page).unwrap();
    let again = refresh(&app, Some(&key)).await;
    assert_eq!(again.select("#flash")[0].text(), "Thanks, Ana");
}

#[rwfw_macros::test(app = app)]
async fn a_refresh_without_the_key_or_with_another_shows_nothing(app: TestApp) {
    fail(&app).await;
    let page = app.get("/t/page").send().await.assert_ok();
    let key = key_of(&page).unwrap();

    let none = refresh(&app, None).await;
    assert_eq!(none.select("#error")[0].text(), "");
    assert_eq!(key_of(&none), None);

    let other = refresh(&app, Some("not-the-key")).await;
    assert_eq!(other.select("#error")[0].text(), "");
    assert_eq!(key_of(&other), None);

    // The right key still works afterwards: nothing changed the row.
    let right = refresh(&app, Some(&key)).await;
    assert_eq!(right.select("#error")[0].text(), "Name is required");
}

#[rwfw_macros::test(app = app)]
async fn a_refresh_from_another_session_shows_nothing(app: TestApp) {
    fail(&app).await;
    let page = app.get("/t/page").send().await.assert_ok();
    let key = key_of(&page).unwrap();

    // Signed in (or out) in another tab: the session is not the one the page was shown to.
    app.set_cookie("rwfw_session", "another-session");
    let other = refresh(&app, Some(&key)).await;
    assert_eq!(other.select("#error")[0].text(), "");
    app.remove_cookie("rwfw_session");
    let same = refresh(&app, Some(&key)).await;
    assert_eq!(same.select("#error")[0].text(), "Name is required");
}

#[rwfw_macros::test(app = app)]
async fn a_redirect_on_the_way_does_not_use_the_flash_up(app: TestApp) {
    fail(&app).await;
    let cookie = app.cookie("rwfw_flash").expect("the flash cookie");
    let hop = app.get("/t/hop").send().await.assert_redirect("/t/page");
    assert!(hop.headers().get("set-cookie").is_none());
    assert_eq!(app.cookie("rwfw_flash"), Some(cookie));

    let page = app.get("/t/page").send().await.assert_ok();
    assert_eq!(page.select("#error")[0].text(), "Name is required");
    assert!(key_of(&page).is_some());
    assert_eq!(app.cookie("rwfw_flash"), None);
}

#[rwfw_macros::test(app = app)]
async fn a_frame_a_favicon_and_a_ping_between_the_page_and_the_refresh_change_nothing(
    app: TestApp,
) {
    fail(&app).await;
    let page = app.get("/t/page").send().await.assert_ok();
    let key = key_of(&page).unwrap();

    app.get("/t/ping")
        .turbo_frame("results")
        .send()
        .await
        .assert_ok();
    app.get("/favicon.ico").send().await;
    app.get("/t/page")
        .turbo_frame("results")
        .send()
        .await
        .assert_ok();

    let again = refresh(&app, Some(&key)).await;
    assert_eq!(again.select("#error")[0].text(), "Name is required");
    // And the frame did not get the flash: the row was already shown.
    let frame = app.get("/t/page").turbo_frame("results").send().await;
    assert_eq!(frame.select("#error")[0].text(), "");
}

#[rwfw_macros::test(app = app)]
async fn the_refresh_stops_showing_after_120_seconds(app: TestApp) {
    fail(&app).await;
    let page = app.get("/t/page").send().await.assert_ok();
    let key = key_of(&page).unwrap();

    app.travel(Duration::seconds(110));
    let early = refresh(&app, Some(&key)).await;
    assert_eq!(early.select("#error")[0].text(), "Name is required");

    app.travel(Duration::seconds(11));
    let late = refresh(&app, Some(&key)).await;
    assert_eq!(late.select("#error")[0].text(), "");
}

#[rwfw_macros::test(app = app)]
async fn the_harness_carried_ignores_a_row_a_page_showed(app: TestApp) {
    let failed = fail(&app).await;
    assert!(failed.carried().is_some(), "left for the next page");
    app.get("/t/page").send().await.assert_ok();
    // The row is still in the table, shown: the cookie was the page's, and it is gone.
    app.assert_database_count("rwfw_flash", 1).await;
    let next = app.get("/t/ping").send().await;
    assert!(next.carried().is_none());
}

#[rwfw_macros::test(app = app)]
async fn the_stream_has_the_attribute_only_when_there_is_a_flash(app: TestApp) {
    let bare = app.get("/t/page").send().await.assert_ok();
    assert_eq!(bare.select("rwfw-stream").len(), 1);
    assert_eq!(key_of(&bare), None);
    assert!(!bare.text().contains("flash=\""), "{}", bare.text());

    succeed(&app).await;
    let flashed = app.get("/t/page").send().await.assert_ok();
    assert!(key_of(&flashed).is_some());
    assert_eq!(flashed.select("rwfw-stream[flash]").len(), 1);
}
