//! R23: the channels of a module, `channel()` in a page and `channel!`, and what the boot
//! refuses. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.
//!
//! This binary is its own `[[test]]`: every `channel!` linked into a binary must name a channel
//! every app of that binary declares.

use axum::Router;
use axum::extract::Path;
use axum::response::Response;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::streams::{Channels, Listen, rules};
use rwfw_core::testing::TestApp;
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
        ]
    }

    fn channels(&self, c: &mut Channels) {
        c.channel("live.orders.{id}", order_rule);
        c.channel("live.domains.{name}", rules::anyone);
        c.channel("live.devices.{id}", rules::nobody);
    }
}

async fn order_rule(l: Listen) -> Result<bool, AppError> {
    let id: i64 = l.param("id")?;
    Ok(id > 0)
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
