//! R23: the channels of a module, `channel()` in a page and `channel!`, and what the boot
//! refuses. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.
//!
//! This binary is its own `[[test]]`: every `channel!` linked into a binary must name a channel
//! every app of that binary declares.

use std::sync::Mutex;
use std::time::Duration;

use axum::Router;
use axum::extract::Path;
use axum::response::Response;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::bus::Message;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::streams::{ChannelName, Channels, Data, Listen, rules};
use rwfw_core::testing::{TestApp, TestStream};
use rwfw_core::view::View;
use serde_json::json;

struct Live;

#[async_trait::async_trait]
impl Module for Live {
    fn name(&self) -> &str {
        "live"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route(declare("/orders/{id}"), get(order))
            .route(declare("/domains/{name}"), get(domain))
            .route(declare("/plain"), get(plain))
            .route(declare("/boards/{id}"), get(board))
            .route(declare("/sync/{id}"), get(sync))
            .route(declare("/loose"), get(loose))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[
            (
                "order.html.j2",
                "<i id=\"t\">{{ channel('live.orders.{id}', id=id) }}</i>",
            ),
            (
                "domain.html.j2",
                "<i id=\"t\">{{ channel('live.domains.{name}', name=name) }}</i>",
            ),
            ("plain.html.j2", "<p>no channel</p>"),
            (
                "board.html.j2",
                "<main><x-stream :channel=\"channel('live.orders.{id}', id=id)\" class=\"dot\" /></main>",
            ),
        ]
    }

    fn channels(&self, c: &mut Channels) {
        c.channel("live.orders.{id}", order_rule);
        c.channel("live.domains.{name}", rules::anyone);
        c.channel("live.devices.{id}", rules::nobody);
    }
}

/// The orders a test closed: their rule says no from then on.
static CLOSED: Mutex<Vec<i64>> = Mutex::new(Vec::new());
/// The orders whose rule fails from now on.
static FAILING: Mutex<Vec<i64>> = Mutex::new(Vec::new());
/// How many times the rule ran, by order.
static CHECKS: Mutex<Vec<i64>> = Mutex::new(Vec::new());

fn checks(id: i64) -> usize {
    CHECKS
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| **seen == id)
        .count()
}

/// An order is open when its id is positive and no test closed it; order 13 fails.
async fn order_rule(l: Listen) -> Result<bool, AppError> {
    let id: i64 = l.param("id")?;
    CHECKS.lock().unwrap().push(id);
    if id == 13 || FAILING.lock().unwrap().contains(&id) {
        return Err(AppError::Internal(anyhow::anyhow!(
            "the orders' database is down"
        )));
    }
    Ok(id > 0 && !CLOSED.lock().unwrap().contains(&id))
}

/// The devices whose access a test took away.
static REVOKED: Mutex<Vec<i64>> = Mutex::new(Vec::new());

/// A data stream behind the route's own authentication (`x-device: <id>`), on a channel no page
/// may listen to (`live.devices.{id}` is `nobody`).
async fn sync(
    data: Data,
    headers: axum::http::HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let device: i64 = headers
        .get("x-device")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .filter(|device| *device == id)
        .ok_or_else(|| AppError::Unauthorized("no device".into()))?;
    let name = rwfw_core::channel!("live.devices.{id}", id)?;
    Ok(data
        .channels([name])
        .user(uuid::Uuid::from_u128(device as u128))
        .key(format!("device:{device}"))
        .recheck(move |_state| async move { Ok(!REVOKED.lock().unwrap().contains(&device)) })
        .response())
}

/// A data stream of a name no pattern matches.
async fn loose(data: Data) -> Response {
    data.channels([ChannelName::unchecked("loose.things")])
        .no_recheck()
        .response()
}

async fn board(v: View, Path(id): Path<i64>) -> Response {
    v.render("live/board", json!({ "id": id }))
}

async fn order(v: View, Path(id): Path<i64>) -> Response {
    v.render("live/order", json!({ "id": id }))
}

async fn domain(v: View, Path(name): Path<String>) -> Response {
    v.render("live/domain", json!({ "name": name }))
}

async fn plain(v: View) -> Response {
    v.render("live/plain", json!({}))
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Live)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Live)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

/// The fields of a token: `(t, u, channel)`.
fn fields(token: &str) -> (u64, String, String) {
    let mut head = token.splitn(4, '.');
    assert_eq!(head.next(), Some("1"), "{token}");
    let t = u64::from_str_radix(head.next().unwrap(), 36).unwrap();
    let u = head.next().unwrap().to_string();
    let (channel, mac) = head.next().unwrap().rsplit_once('.').unwrap();
    assert_eq!(mac.len(), 22, "{token}");
    (t, u, channel.to_string())
}

fn token_of(html: &str) -> String {
    let start = html.find("<i id=\"t\">").unwrap() + "<i id=\"t\">".len();
    let end = html[start..].find("</i>").unwrap() + start;
    html[start..end].to_string()
}

#[rwfw_macros::test]
async fn a_page_signs_its_channels() {
    let app = TestApp::boot(build, run_migrations).await;
    let before = rwfw_core::streams::now_ms();
    let anonymous = app.get("/live/orders/42").send().await.assert_ok();
    assert_eq!(anonymous.header("cache-control"), Some("private"));
    let (t, u, channel) = fields(&token_of(&anonymous.text()));
    assert_eq!(u, "-");
    assert_eq!(channel, "live.orders.42");
    assert!(t >= before && t <= rwfw_core::streams::now_ms(), "{t}");

    // The signed-in user's tag is tested in the dogfood, which has mod-auth's tables.

    // A page without a channel is left to its own caching.
    let plain = app.get("/live/plain").send().await.assert_ok();
    assert_eq!(plain.header("cache-control"), None);
}

#[rwfw_macros::test]
async fn a_value_with_a_dot_is_encoded() {
    let app = TestApp::boot(build, run_migrations).await;
    let page = app
        .get("/live/domains/acme.com.br")
        .send()
        .await
        .assert_ok();
    let (_, _, channel) = fields(&token_of(&page.text()));
    assert_eq!(channel, "live.domains.acme:2Ecom:2Ebr");
}

#[rwfw_macros::test]
async fn channel_needs_a_page_request() {
    let app = TestApp::boot(build, run_migrations).await;
    let error = app
        .state()
        .view
        .render_to_string("live/order", minijinja::context! { id => 1 })
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("channel() needs a page request"),
        "{error:#}"
    );
}

#[rwfw_macros::test]
async fn channel_bang_encodes_and_registers() {
    let name = rwfw_core::channel!("live.domains.{name}", name = "a.b").unwrap();
    assert_eq!(name.as_str(), "live.domains.a:2Eb");
    let id = 7;
    let name = rwfw_core::channel!("live.devices.{id}", id).unwrap();
    assert_eq!(name.as_str(), "live.devices.7");
    let error = rwfw_core::channel!("live.orders.{id}", id = "").unwrap_err();
    assert_eq!(
        error.to_string(),
        "channel `live.orders.{id}`: parameter `id` is empty"
    );
    assert!(rwfw_core::streams::channel_uses().any(|found| found.pattern == "live.devices.{id}"));
}

struct Broken;

#[async_trait::async_trait]
impl Module for Broken {
    fn name(&self) -> &str {
        "broken"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[(
            "page.html.j2",
            "{{ channel('live.order.{id}', id=1) }}\n{{ channel('live.devices.{id}', id=1) }}\n\
             {{ channel('live.domains.{name}') }}\n{{ channel('live.domains.{name}', name=1, x=2) }}",
        )]
    }
}

#[rwfw_macros::test]
async fn the_boot_refuses_broken_channels() {
    let Err(error) = TestApp::builder()
        .try_boot(
            async |config| {
                RwfwApp::new(config)
                    .module(Box::new(Live))
                    .module(Box::new(Broken))
                    .build()
                    .await
            },
            run_migrations,
        )
        .await
    else {
        panic!("broken channels booted");
    };
    let error = format!("{error:#}");
    assert!(
        error.starts_with("channel check failed: 4 problems to fix"),
        "{error}"
    );
    for line in [
        "template module:broken/page.html.j2:1: channel('live.order.{id}'): no such channel; did you mean \"live.orders.{id}\"?",
        "template module:broken/page.html.j2:2: channel('live.devices.{id}'): the rule is nobody, so no page can listen to it",
        "template module:broken/page.html.j2:3: channel('live.domains.{name}'): missing parameter \"name\"",
        "template module:broken/page.html.j2:4: channel('live.domains.{name}'): unknown parameter \"x\"",
    ] {
        assert!(error.contains(line), "{line}\n---\n{error}");
    }

    let Err(error) = TestApp::builder()
        .try_boot(
            async |config| {
                RwfwApp::new(config)
                    .module(Box::new(Live))
                    .channels(|c| {
                        c.channel("live.orders.recent", rules::authenticated);
                        c.channel("rwfw.mine", rules::anyone);
                    })
                    .build()
                    .await
            },
            run_migrations,
        )
        .await
    else {
        panic!("ambiguous channels booted");
    };
    let error = format!("{error:#}");
    assert!(
        error.contains(
            "channel patterns \"live.orders.{id}\" (module `live`) and \"live.orders.recent\" \
             (module `app`) match the same names"
        ),
        "{error}"
    );
    assert!(
        error.contains(
            "module `app`: channel pattern \"rwfw.mine\": the prefix rwfw. belongs to the framework"
        ),
        "{error}"
    );
}

#[rwfw_macros::test]
async fn production_needs_the_secret() {
    let Err(error) = TestApp::builder()
        .config("streams.tick_secs", 15)
        .try_boot(
            async |config| {
                RwfwApp::new(config.with_override("env", "production")?)
                    .module(Box::new(Live))
                    .build()
                    .await
            },
            run_migrations,
        )
        .await
    else {
        panic!("production booted without a secret");
    };
    assert_eq!(
        format!("{error:#}"),
        "streams: RWFW_SECRET_KEY is required when env is production and module `live` declares \
         channels"
    );
}

/// A stream of `tokens` that opened, after its `rwfw-open`. Without `since`, it owes no
/// refresh at the opening.
async fn opened(app: &TestApp, tokens: &[&str]) -> TestStream {
    let mut stream = app.stream(tokens).open().await;
    let open = stream.wait_for("rwfw-open").await;
    assert_eq!(open.json()["v"], 1);
    stream
}

#[rwfw_macros::test]
async fn a_message_refreshes_the_page() {
    let app = TestApp::boot(build, run_migrations).await;
    // Right after the bus begins to listen (on Postgres, at the first subscription) a page is
    // "unknown"; past the slack it is known.
    let _listening = app.bus().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    let token = app.channel_token("live.domains.{name}", &[("name", "acme.com")], None);
    let mut stream = app
        .stream(&[&token])
        .since(rwfw_core::streams::now_ms())
        .open()
        .await;
    assert_eq!(stream.status(), 200);
    assert_eq!(stream.header("content-type"), Some("text/event-stream"));
    assert_eq!(
        stream.header("cache-control"),
        Some("no-cache, no-transform")
    );
    assert_eq!(stream.header("x-accel-buffering"), Some("no"));
    let open = stream.wait_for("rwfw-open").await;
    // The hidden tab closes after 30 s outside development; the open is in sync.
    assert_eq!(open.json(), json!({ "v": 1, "hide": 30 }));
    assert!(open.id.is_some(), "{open:?}");
    assert!((1_000..=10_000).contains(&open.retry.unwrap()));

    app.state()
        .bus
        .publish(Message::new("live.domains.acme:2Ecom", "1"))
        .await
        .unwrap();
    let refresh = stream.assert_refresh().await;
    // R24: the refresh names the channel whose message came.
    assert_eq!(refresh.data, r#"{"c":["live.domains.acme:2Ecom"]}"#);
    assert_eq!(
        refresh.channels(),
        Some(vec!["live.domains.acme:2Ecom".to_string()])
    );
    let id: u64 = refresh.id.unwrap().parse().unwrap();
    assert!(id <= rwfw_core::streams::now_ms());
    // Another channel is not this page's.
    app.state()
        .bus
        .publish(Message::new("live.domains.other", "1"))
        .await
        .unwrap();
    stream.assert_quiet(Duration::from_millis(300)).await;
}

#[rwfw_macros::test]
async fn a_page_older_than_a_message_refreshes_at_once() {
    let app = TestApp::boot(build, run_migrations).await;
    // Wait past the slack of the bus's start, so "since" is known.
    let _listening = app.bus().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    let page = rwfw_core::streams::now_ms();
    let token = app.channel_token("live.orders.{id}", &[("id", "7")], None);
    app.state()
        .bus
        .publish(Message::new("live.orders.7", "x"))
        .await
        .unwrap();
    let mut stream = app.stream(&[&token]).since(page).open().await;
    let open = stream.wait_for("rwfw-open").await;
    assert_eq!(open.id, None, "a refresh is owed: not in sync");
    // "Changed since" does not say which channel: everything.
    let refresh = stream.assert_refresh().await;
    assert_eq!(refresh.data, "1");
    assert_eq!(refresh.channels(), None);

    // Nothing new since a later instant: in sync, no refresh.
    let later = rwfw_core::streams::now_ms() + 2_100;
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    let mut fresh = app.stream(&[&token]).since(later).open().await;
    assert!(fresh.wait_for("rwfw-open").await.id.is_some());
    fresh.assert_quiet(Duration::from_millis(300)).await;
}

#[rwfw_macros::test]
async fn a_page_from_before_the_instance_knew_refreshes() {
    let app = TestApp::boot(build, run_migrations).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "8")], None);
    // Older than the boot: unknown, and with r=back the refresh goes out at once.
    let mut stream = app.stream(&[&token]).since(1_000).back().open().await;
    stream.wait_for("rwfw-open").await;
    stream.assert_refresh().await;
}

#[rwfw_macros::test]
async fn what_is_wrong_stops_the_stream() {
    let app = TestApp::boot(build, run_migrations).await;
    let mut garbage = app.stream(&["1.x.-.live.orders.1.AAAA"]).open().await;
    assert_eq!(garbage.status(), 200);
    let stop = garbage.assert_stopped("invalid").await;
    assert_eq!(stop.json().get("key"), None);
    assert_eq!(garbage.next_within(Duration::from_secs(1)).await, None);

    // A token of another key: the page reloads once for new tokens.
    let token = app.channel_token("live.orders.{id}", &[("id", "1")], None);
    let (signed, _) = token.rsplit_once('.').unwrap();
    let forged = format!("{signed}.AAAAAAAAAAAAAAAAAAAAAA");
    let mut stream = app.stream(&[&forged]).open().await;
    assert_eq!(stream.assert_stopped("invalid").await.json()["key"], true);

    // A channel no page may listen to.
    let token = app.channel_token("live.devices.{id}", &[("id", "1")], None);
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("invalid")
        .await;

    // A rule that says no: only a stop on the first opening, a refresh first on a reopening.
    let token = app.channel_token("live.orders.{id}", &[("id", "0")], None);
    let mut first = app.stream(&[&token]).open().await;
    let event = first.next_event().await.unwrap();
    assert_eq!(event.name.as_deref(), Some("rwfw-stop"), "{event:?}");
    assert_eq!(event.json()["reason"], "denied");
    let mut again = app.stream(&[&token]).retry().open().await;
    assert_eq!(
        again.next_event().await.unwrap().name.as_deref(),
        Some("rwfw-refresh")
    );
    again.assert_stopped("denied").await;

    // A rule that fails: the page tries again later.
    let token = app.channel_token("live.orders.{id}", &[("id", "13")], None);
    let stop = app
        .stream(&[&token])
        .open()
        .await
        .assert_stopped("renew")
        .await;
    assert!(stop.json()["retry"].as_u64().unwrap() >= 1_000);

    // A user's tag without that session.
    let token = app.channel_token(
        "live.orders.{id}",
        &[("id", "1")],
        Some(uuid::Uuid::now_v7()),
    );
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("signed_out")
        .await;
}

#[rwfw_macros::test]
async fn the_origin_must_be_the_apps() {
    let app = TestApp::boot(build, run_migrations).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "2")], None);
    for (name, value) in [
        ("sec-fetch-site", "cross-site"),
        ("origin", "https://evil.example"),
        ("origin", "null"),
    ] {
        let mut stream = app.stream(&[&token]).header(name, value).open().await;
        stream.assert_stopped("invalid").await;
    }
    let navigate = app
        .stream(&[&token])
        .header("sec-fetch-mode", "navigate")
        .open()
        .await;
    assert_eq!(navigate.status(), 403);
    let mut fetch_headers = app
        .stream(&[&token])
        .header("sec-fetch-site", "same-origin")
        .open()
        .await;
    fetch_headers.wait_for("rwfw-open").await;
    let mut same = app.stream(&[&token]).same_origin().open().await;
    same.wait_for("rwfw-open").await;
    // Another port of the same host is another origin.
    let other = app.serve().await;
    let mut stream = app.stream(&[&token]).header("origin", &other).open().await;
    stream.assert_stopped("invalid").await;
}

#[rwfw_macros::test]
async fn a_full_bucket_stops_its_oldest_stream() {
    let app = TestApp::builder()
        .config("streams.max_per_ip", 1)
        .boot(build, run_migrations)
        .await;
    let token = app.channel_token("live.orders.{id}", &[("id", "3")], None);
    let mut older = opened(&app, &[&token]).await;
    let _newer = opened(&app, &[&token]).await;
    let stop = older.assert_stopped("full").await;
    let retry = stop.json()["retry"].as_u64().unwrap();
    assert!((60_000..=300_000).contains(&retry), "{retry}");
}

#[rwfw_macros::test]
async fn too_many_opens_are_refused() {
    let app = TestApp::boot(build, run_migrations).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "4")], None);
    // A burst of 20, then one a second: open until the rate refuses, and count against the clock,
    // since a slow machine gets a token back each second it spends opening.
    let started = std::time::Instant::now();
    let mut open = Vec::new();
    loop {
        let mut stream = app.stream(&[&token]).open().await;
        let first = stream.next_event().await.expect("an event");
        match first.name.as_deref() {
            Some("rwfw-open") => open.push(stream),
            Some("rwfw-stop") => {
                assert_eq!(first.json()["reason"], "full", "{first:?}");
                break;
            }
            _ => panic!("neither open nor stop: {first:?}"),
        }
        assert!(open.len() <= 80, "the rate never refused");
    }
    let allowed = 20 + started.elapsed().as_secs() as usize + 1;
    assert!(
        (20..=allowed).contains(&open.len()),
        "{} opened, {allowed} at most",
        open.len()
    );
    let health = app.get("/health").send().await.assert_ok().json_value();
    assert_eq!(health["streams"]["open"], open.len());
    assert!(health["streams"]["known_since"].as_u64().unwrap() > 0);
}

#[rwfw_macros::test]
async fn a_stream_ticks_and_ends_at_its_lifetime() {
    let app = TestApp::builder()
        .config("streams.tick_secs", 1)
        .config("streams.max_lifetime_secs", 3)
        .boot(build, run_migrations)
        .await;
    let token = app.channel_token("live.orders.{id}", &[("id", "5")], None);
    let mut stream = opened(&app, &[&token]).await;
    let tick = stream.wait_for("rwfw-tick").await;
    assert_eq!(tick.data, "0");
    assert!(tick.id.is_some(), "in sync: {tick:?}");
    let stop = stream.assert_stopped("renew").await;
    assert!(stop.json()["retry"].as_u64().unwrap() <= 2_000);
    assert_eq!(stream.next_within(Duration::from_secs(1)).await, None);
}

#[rwfw_macros::test]
async fn a_gap_refreshes_and_the_end_of_the_bus_stops() {
    let app = TestApp::boot(build, run_migrations).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "6")], None);
    let mut stream = opened(&app, &[&token]).await;
    app.bus().await.gap().await;
    assert_eq!(stream.assert_refresh().await.data, "1");

    app.state().bus.close();
    let stop = stream.assert_stopped("renew").await;
    let retry = stop.json()["retry"].as_u64().unwrap();
    assert!((1_000..=10_000).contains(&retry), "{retry}");
}

#[rwfw_macros::test]
async fn a_notice_checks_the_rules_again() {
    let app = TestApp::boot(build, run_migrations).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "21")], None);
    let mut stream = opened(&app, &[&token]).await;
    CLOSED.lock().unwrap().push(21);
    rwfw_core::streams::recheck_all(&app.state().bus, app.db())
        .await
        .unwrap();
    // The refresh first: the page's GET shows what the person may see now.
    stream.assert_refresh().await;
    stream.assert_stopped("denied").await;
}

#[rwfw_macros::test]
async fn the_window_joins_the_next_messages() {
    let app = TestApp::builder()
        .config("streams.refresh_min_ms", 1_000)
        .boot(build, run_migrations)
        .await;
    let token = app.channel_token("live.orders.{id}", &[("id", "30")], None);
    let mut stream = opened(&app, &[&token]).await;
    let bus = &app.state().bus;
    bus.publish(Message::new("live.orders.30", "1"))
        .await
        .unwrap();
    let first = stream.assert_refresh().await;
    for n in 2..6 {
        bus.publish(Message::new("live.orders.30", n))
            .await
            .unwrap();
    }
    // One refresh at the end of the window, for the four.
    let second = stream.assert_refresh().await;
    assert_eq!(second.channels(), Some(vec!["live.orders.30".to_string()]));
    let gap =
        second.id.unwrap().parse::<u64>().unwrap() - first.id.unwrap().parse::<u64>().unwrap();
    assert!(gap >= 900, "{gap}");
    stream.assert_quiet(Duration::from_millis(1_300)).await;
}

#[rwfw_macros::test]
async fn a_publish_between_the_page_and_the_stream_refreshes() {
    let app = TestApp::boot(build, run_migrations).await;
    let _listening = app.bus().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    let page = app.get("/live/orders/31").send().await.assert_ok();
    let token = token_of(&page.text());
    let (t, _, _) = fields(&token);
    app.state()
        .bus
        .publish(Message::new("live.orders.31", "x"))
        .await
        .unwrap();
    let mut stream = app.stream(&[&token]).since(t).open().await;
    stream.wait_for("rwfw-open").await;
    stream.assert_refresh().await;
}

#[rwfw_macros::test]
async fn after_a_gap_the_tick_has_no_id_until_the_refresh() {
    let app = TestApp::builder()
        .config("streams.tick_secs", 1)
        .config("bus.refresh_jitter_ms", 4_000)
        .boot(build, run_migrations)
        .await;
    let token = app.channel_token("live.orders.{id}", &[("id", "32")], None);
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;
    app.bus().await.gap().await;
    // The refresh waits up to 4 s; a tick before it is not in sync.
    loop {
        let event = stream.next_within(Duration::from_secs(6)).await.unwrap();
        match event.name.as_deref() {
            Some("rwfw-tick") => assert_eq!(event.id, None, "{event:?}"),
            Some("rwfw-refresh") => break,
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[rwfw_macros::test]
async fn the_lifetime_sends_the_owed_refresh_first() {
    let app = TestApp::builder()
        .config("streams.refresh_min_ms", 10_000)
        .config("streams.max_lifetime_secs", 3)
        .boot(build, run_migrations)
        .await;
    let token = app.channel_token("live.orders.{id}", &[("id", "33")], None);
    let mut stream = opened(&app, &[&token]).await;
    let bus = &app.state().bus;
    bus.publish(Message::new("live.orders.33", "1"))
        .await
        .unwrap();
    stream.assert_refresh().await;
    // The next one is owed past the end of the stream's life.
    bus.publish(Message::new("live.orders.33", "2"))
        .await
        .unwrap();
    let event = stream.next_within(Duration::from_secs(5)).await.unwrap();
    assert_eq!(event.name.as_deref(), Some("rwfw-refresh"), "{event:?}");
    // The last refresh before a stop is of everything.
    assert_eq!(event.data, "1");
    stream.assert_stopped("renew").await;
}

#[rwfw_macros::test]
async fn a_refresh_names_the_channels_of_the_messages_it_waited_for() {
    let app = TestApp::builder()
        .config("streams.refresh_min_ms", 1_000)
        .boot(build, run_migrations)
        .await;
    let forty = app.channel_token("live.orders.{id}", &[("id", "40")], None);
    let forty_one = app.channel_token("live.orders.{id}", &[("id", "41")], None);
    let mut stream = opened(&app, &[&forty, &forty_one]).await;
    let bus = &app.state().bus;
    bus.publish(Message::new("live.orders.40", "1"))
        .await
        .unwrap();
    let first = stream.assert_refresh().await;
    assert_eq!(first.channels(), Some(vec!["live.orders.40".to_string()]));
    // Inside the window: both channels, once each, in one refresh.
    bus.publish(Message::new("live.orders.41", "2"))
        .await
        .unwrap();
    bus.publish(Message::new("live.orders.40", "3"))
        .await
        .unwrap();
    bus.publish(Message::new("live.orders.41", "4"))
        .await
        .unwrap();
    let second = stream.assert_refresh().await;
    assert_eq!(
        second.channels(),
        Some(vec![
            "live.orders.40".to_string(),
            "live.orders.41".to_string()
        ])
    );
    // A gap in the window makes the next one a refresh of everything.
    bus.publish(Message::new("live.orders.40", "5"))
        .await
        .unwrap();
    app.bus().await.gap().await;
    let third = stream.assert_refresh().await;
    assert_eq!(third.data, "1");
    stream.assert_quiet(Duration::from_millis(1_300)).await;
}

#[rwfw_macros::test]
async fn a_rule_that_fails_at_a_check_keeps_the_stream() {
    let app = TestApp::boot(build, run_migrations).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "34")], None);
    let mut stream = opened(&app, &[&token]).await;
    FAILING.lock().unwrap().push(34);
    rwfw_core::streams::recheck_all(&app.state().bus, app.db())
        .await
        .unwrap();
    stream.assert_quiet(Duration::from_secs(3)).await;
}

#[rwfw_macros::test]
async fn notices_in_a_burst_make_one_check() {
    let app = TestApp::boot(build, run_migrations).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "35")], None);
    let mut stream = opened(&app, &[&token]).await;
    assert_eq!(checks(35), 1);
    // The first check after a notice waits from 0 to 2 s, drawn: it may run in the middle of a burst, and the rest then
    // asks for another. The one after a check waits 2 s at least, so from here the draw does not count.
    for _ in 0..100 {
        if checks(35) == 2 {
            break;
        }
        rwfw_core::streams::recheck_all(&app.state().bus, app.db())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(checks(35), 2);
    for _ in 0..5 {
        rwfw_core::streams::recheck_all(&app.state().bus, app.db())
            .await
            .unwrap();
    }
    // A notice whose id is no user's is ignored.
    app.state()
        .bus
        .publish(Message::new(rwfw_core::streams::RECHECK, "nobody"))
        .await
        .unwrap();
    stream.assert_quiet(Duration::from_secs(3)).await;
    assert_eq!(checks(35), 3);
}

#[rwfw_macros::test]
async fn past_max_channels_the_first_ones_count() {
    let app = TestApp::builder()
        .config("streams.max_channels", 1)
        .boot(build, run_migrations)
        .await;
    let first = app.channel_token("live.orders.{id}", &[("id", "36")], None);
    let second = app.channel_token("live.orders.{id}", &[("id", "37")], None);
    let mut stream = opened(&app, &[&first, &second]).await;
    let bus = &app.state().bus;
    bus.publish(Message::new("live.orders.37", "1"))
        .await
        .unwrap();
    stream.assert_quiet(Duration::from_millis(500)).await;
    bus.publish(Message::new("live.orders.36", "1"))
        .await
        .unwrap();
    stream.assert_refresh().await;
}

#[rwfw_macros::test]
async fn the_instance_has_a_ceiling() {
    let app = TestApp::builder()
        .config("streams.max_total", 1)
        .boot(build, run_migrations)
        .await;
    let token = app.channel_token("live.orders.{id}", &[("id", "38")], None);
    let _one = opened(&app, &[&token]).await;
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("full")
        .await;
}

#[rwfw_macros::test]
async fn a_refused_origin_runs_no_rule() {
    let app = TestApp::boot(build, run_migrations).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "39")], None);
    app.stream(&[&token])
        .header("origin", "https://evil.example")
        .open()
        .await
        .assert_stopped("invalid")
        .await;
    assert_eq!(checks(39), 0);
}

#[rwfw_macros::test]
async fn a_trusted_proxy_and_app_url_name_the_origin() {
    let app = TestApp::builder()
        .config("server.trusted_proxies", vec!["127.0.0.1/32"])
        .config("app.url", "https://app.example")
        .boot(build, run_migrations)
        .await;
    let token = app.channel_token("live.orders.{id}", &[("id", "40")], None);
    let open = |origin: &'static str, forwarded: Option<&'static str>| {
        let mut request = app
            .stream(&[&token])
            .header("origin", origin)
            .header("x-forwarded-for", "203.0.113.9");
        if let Some(host) = forwarded {
            request = request.header("x-forwarded-host", host);
        }
        request.open()
    };
    open("https://public.example", Some("public.example"))
        .await
        .wait_for("rwfw-open")
        .await;
    open("https://app.example", None)
        .await
        .wait_for("rwfw-open")
        .await;
    open("https://public.example", None)
        .await
        .assert_stopped("invalid")
        .await;

    // Without trusted proxies, the forwarded host does not count.
    let direct = TestApp::boot(build, run_migrations).await;
    let token = direct.channel_token("live.orders.{id}", &[("id", "40")], None);
    direct
        .stream(&[&token])
        .header("origin", "https://public.example")
        .header("x-forwarded-host", "public.example")
        .open()
        .await
        .assert_stopped("invalid")
        .await;
}

#[rwfw_macros::test]
async fn on_postgres_another_instance_publishes() {
    let app = TestApp::boot(build, run_migrations).await;
    if !app.database_url().starts_with("postgres") {
        return;
    }
    let other = app.another_instance(build).await;
    let token = app.channel_token("live.orders.{id}", &[("id", "41")], None);
    let mut stream = opened(&app, &[&token]).await;
    other
        .state()
        .bus
        .publish(Message::new("live.orders.41", "1"))
        .await
        .unwrap();
    stream.assert_refresh().await;
}

#[rwfw_macros::test]
async fn the_frameworks_upload_script_is_served_as_javascript() {
    let app = TestApp::boot(build, run_migrations).await;
    let script = app.get("/__rwfw/assets/upload.js").send().await.assert_ok();
    assert_eq!(
        script.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert!(script.text().contains("rwfw-upload"));
}

#[rwfw_macros::test]
async fn x_stream_renders_the_element_and_the_frameworks_script() {
    let app = TestApp::boot(build, run_migrations).await;
    let page = app.get("/live/boards/7").send().await.assert_ok();
    let html = page.text();
    let start = html.find("<rwfw-stream channel=\"").unwrap() + "<rwfw-stream channel=\"".len();
    let token = &html[start..start + html[start..].find('"').unwrap()];
    let (_, u, channel) = fields(token);
    assert_eq!((u.as_str(), channel.as_str()), ("-", "live.orders.7"));
    let element = &html[start..start + html[start..].find('>').unwrap()];
    assert!(element.contains(" hidden"), "{element}");
    assert!(element.contains("class=\"dot\""), "{element}");

    // The module's URL carries the hash of what the framework serves.
    let marker = "<script type=\"module\" src=\"";
    let at = html.find(marker).unwrap() + marker.len();
    let src = html[at..at + html[at..].find('"').unwrap()].replace("&#x2f;", "/");
    assert!(src.starts_with("/__rwfw/assets/stream.js?v="), "{src}");
    let script = app.get(&src).send().await.assert_ok();
    assert_eq!(
        script.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        script.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert!(
        script
            .text()
            .contains("customElements.define(\"rwfw-stream\"")
    );
    let etag = script.header("etag").unwrap().to_string();

    // Without the version, or an old one, it revalidates; the same ETag gets a 304.
    let unversioned = app.get("/__rwfw/assets/stream.js").send().await.assert_ok();
    assert_eq!(unversioned.header("cache-control"), Some("no-cache"));
    let again = app
        .get("/__rwfw/assets/stream.js")
        .header("if-none-match", &etag)
        .send()
        .await;
    assert_eq!(again.status(), 304);
    app.get("/__rwfw/assets/nope.js")
        .send()
        .await
        .assert_status(404);
    app.get("/__rwfw/assets/..%2Fstream.js")
        .send()
        .await
        .assert_status(404);
}

#[rwfw_macros::test]
async fn a_page_without_x_stream_has_no_script() {
    let app = TestApp::boot(build, run_migrations).await;
    let page = app.get("/live/plain").send().await.assert_ok();
    assert!(!page.text().contains("stream.js"));
}

/// A data stream of device `id` that opened, after its `rwfw-open`.
async fn device_stream(app: &TestApp, id: i64) -> TestStream {
    let mut stream = app
        .data_stream(&format!("/live/sync/{id}"))
        .header("x-device", &id.to_string())
        .open()
        .await;
    assert_eq!(stream.status(), 200);
    let open = stream.wait_for("rwfw-open").await;
    assert_eq!(open.json(), json!({ "v": 1 }));
    stream
}

#[rwfw_macros::test]
async fn a_data_stream_sends_each_message_at_once() {
    let app = TestApp::builder()
        .config("streams.refresh_min_ms", 10_000)
        .boot(build, run_migrations)
        .await;
    let _listening = app.bus().await;
    let mut stream = device_stream(&app, 5).await;
    for id in ["9001", "9002"] {
        app.state()
            .bus
            .publish(Message::new("live.devices.5", id))
            .await
            .unwrap();
    }
    // No window and no wait: one event a message, with the instant it arrived as its id.
    for id in ["9001", "9002"] {
        let message = stream.next_message().await;
        assert_eq!(
            message.json(),
            json!({ "channel": "live.devices.5", "id": id })
        );
        let at: u64 = message.id.as_deref().unwrap().parse().unwrap();
        assert!(at <= rwfw_core::streams::now_ms());
    }
}

#[rwfw_macros::test]
async fn a_data_stream_resyncs_when_the_client_is_behind() {
    let app = TestApp::boot(build, run_migrations).await;
    let _listening = app.bus().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    let before = rwfw_core::streams::now_ms();
    app.state()
        .bus
        .publish(Message::new("live.devices.8", "1"))
        .await
        .unwrap();

    // The client knew up to before the publish: fetch again.
    let mut behind = app
        .data_stream("/live/sync/8")
        .header("x-device", "8")
        .header("last-event-id", &(before - 3_000).to_string())
        .open()
        .await;
    let open = behind.wait_for("rwfw-open").await;
    assert_eq!(open.id, None);
    let resync = behind.next_event().await.unwrap();
    assert_eq!(resync.name.as_deref(), Some("rwfw-resync"));
    assert!(resync.id.is_some());

    // A client that did not say owes nothing: it fetches after the `rwfw-open`. (One that knows
    // up to a second ago still owes it: "changed since" has a slack of 2 s.)
    let mut current = device_stream(&app, 8).await;
    current.assert_quiet(Duration::from_millis(500)).await;

    // A gap: the instance may have missed messages.
    app.bus().await.gap().await;
    behind.wait_for("rwfw-resync").await;
    current.wait_for("rwfw-resync").await;
}

#[rwfw_macros::test]
async fn the_routes_check_stops_a_data_stream_at_its_notices() {
    let app = TestApp::boot(build, run_migrations).await;
    let mut by_key = device_stream(&app, 11).await;
    let mut by_user = device_stream(&app, 12).await;
    let mut kept = device_stream(&app, 14).await;
    REVOKED.lock().unwrap().extend([11, 12]);
    rwfw_core::streams::recheck_key(&app.state().bus, app.db(), "device:11")
        .await
        .unwrap();
    by_key.assert_stopped("denied").await;
    rwfw_core::streams::recheck_user(&app.state().bus, app.db(), uuid::Uuid::from_u128(12))
        .await
        .unwrap();
    by_user.assert_stopped("denied").await;
    kept.assert_quiet(Duration::from_millis(500)).await;

    // The route's own authentication is the route's: no device, no stream.
    let refused = app.data_stream("/live/sync/15").open().await;
    assert_eq!(refused.status(), 401);
}

#[rwfw_macros::test]
async fn a_data_stream_is_refused_as_a_page_is() {
    let app = TestApp::boot(build, run_migrations).await;
    // Another site's page.
    let mut stream = app
        .data_stream("/live/sync/16")
        .header("x-device", "16")
        .header("origin", "https://elsewhere.test")
        .open()
        .await;
    assert_eq!(stream.status(), 200);
    stream.assert_stopped("invalid").await;
    // A name no pattern matches.
    app.data_stream("/live/loose")
        .open()
        .await
        .assert_stopped("invalid")
        .await;
}

#[tokio::test]
async fn the_livereload_says_its_generation_first() {
    use tokio_stream::StreamExt;
    use tower::ServiceExt;
    // The test harness is `env: test`, which has no livereload: an app of its own, in
    // development, on a database of its own.
    let path = std::env::temp_dir().join(format!("rwfw-livereload-{}.db", uuid::Uuid::new_v4()));
    let config = AppConfig::for_test_sqlite(path.to_str().unwrap())
        .unwrap()
        .with_override("env", "development")
        .unwrap();
    let db = rwfw_core::db::connect(&config).await.unwrap();
    run_pending_migrations(&db, &[]).await.unwrap();
    let router = build(config).await.unwrap();
    let request = axum::http::Request::builder()
        .uri("/__rwfw/livereload")
        .body(axum::body::Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let mut body = response.into_body().into_data_stream();
    let first = String::from_utf8(body.next().await.unwrap().unwrap().to_vec()).unwrap();
    let generation = first
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    assert!(first.contains("event: generation\n"), "{first:?}");
    assert!(first.contains(&format!("id: {generation}\n")), "{first:?}");
    let (started, changes) = generation.split_once('-').unwrap();
    assert!(started.parse::<u64>().unwrap() <= rwfw_core::streams::now_ms());
    changes.parse::<u64>().unwrap();
    drop(db);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[rwfw_macros::test]
async fn without_a_notification_in_the_bell_there_is_no_bell() {
    let app = TestApp::boot(build, run_migrations).await;
    // The channel is not declared: the app serves no live page for a bell it does not have.
    let declared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        app.channel_token("rwfw.notifications.{user}", &[("user", "x")], None)
    }));
    assert!(declared.is_err());
    // The route answers an empty frame, private.
    let response = app
        .get("/__rwfw/notifications/bell")
        .turbo_frame("rwfw-bell-abc")
        .send()
        .await
        .assert_ok()
        .assert_header("cache-control", "private, no-store");
    assert_eq!(
        response.text(),
        "<turbo-frame id=\"rwfw-bell-abc\"></turbo-frame>"
    );
    // Nor a key in `/health`.
    let health = app.get("/health").send().await.json_value();
    assert!(health.get("notifications").is_none(), "{health}");
}
