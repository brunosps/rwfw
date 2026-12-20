//! R24: a live page's refresh for blocks (`X-Rwfw-Block`), through the app's layers: the
//! answer, the `<x-stream block>` that asks for it and the harness's `blocks`, `block` and
//! `assert_full_page`. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.
//!
//! This binary is its own `[[test]]`: every `channel()` of its pages names a channel its app
//! declares.

use axum::Router;
use axum::extract::Path;
use axum::response::Response;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::streams::{Channels, rules};
use rwfw_core::testing::TestApp;
use rwfw_core::view::View;
use serde_json::json;

struct Blocks;

#[async_trait::async_trait]
impl Module for Blocks {
    fn name(&self) -> &str {
        "blk"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new().route(declare("/lists/{id}"), get(list))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[(
            "list.html.j2",
            "<html><body><h1 id=\"title\">List {{ id }}</h1>\n\
             {% block items %}<div id=\"items\"><ul><li>one</li><li>two</li></ul>\
             <template><p>inside the block</p></template></div>{% endblock %}\n\
             {% block tally %}<div id=\"tally\">2 items</div>{% endblock %}\n\
             {% block note %}<p>no id</p>{% endblock %}\n\
             <x-stream :channel=\"channel('blk.items.{id}', id=id)\" block=\"items\" />\n\
             <x-stream :channel=\"channel('blk.whole.{id}', id=id)\" />\n\
             </body></html>",
        )]
    }

    fn channels(&self, c: &mut Channels) {
        c.channel("blk.items.{id}", rules::anyone);
        c.channel("blk.whole.{id}", rules::anyone);
    }
}

async fn list(v: View, Path(id): Path<i64>) -> Response {
    v.render("blk/list", json!({ "id": id }))
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Blocks)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Blocks)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

#[rwfw_macros::test]
async fn a_refresh_for_a_block_gets_the_block_alone() {
    let app = TestApp::boot(build, run_migrations).await;
    let answer = app
        .get("/blk/lists/7")
        .blocks(&["items"])
        .send()
        .await
        .assert_ok()
        .assert_header("x-rwfw-block", "items")
        .assert_header("cache-control", "private, no-store");
    let items = answer.block("items");
    assert!(
        items.starts_with("<div id=\"items\">") && items.ends_with("</div>"),
        "{items}"
    );
    // The `<template>` the block holds stays in the block.
    assert!(
        items.contains("<template><p>inside the block</p></template>"),
        "{items}"
    );
    assert!(!answer.text().contains("<h1"), "{}", answer.text());
}

#[rwfw_macros::test]
async fn two_blocks_in_one_answer_are_told_apart() {
    let app = TestApp::boot(build, run_migrations).await;
    let answer = app
        .get("/blk/lists/7")
        .blocks(&["tally", "items"])
        .send()
        .await
        .assert_ok()
        .assert_header("x-rwfw-block", "tally items");
    assert_eq!(answer.block("tally"), "<div id=\"tally\">2 items</div>");
    assert!(answer.block("items").contains("inside the block"));
    assert!(!answer.block("items").contains("tally"));
}

#[rwfw_macros::test]
async fn the_page_asks_for_its_block_with_x_stream() {
    let app = TestApp::boot(build, run_migrations).await;
    let page = app.get("/blk/lists/7").send().await.assert_ok();
    page.assert_full_page();
    // `<x-stream>` hands its attributes to the `<rwfw-stream>`.
    let streams = page.select("rwfw-stream");
    assert_eq!(streams.len(), 2, "{}", page.text());
    let blocks: Vec<Option<&str>> = streams.iter().map(|node| node.attr("block")).collect();
    assert_eq!(blocks, [Some("items"), None]);
    assert!(
        streams[0]
            .attr("channel")
            .is_some_and(|token| token.contains("blk.items.7")),
        "{}",
        page.text()
    );
}

#[rwfw_macros::test]
async fn a_name_that_is_not_a_qualifying_block_gets_the_whole_page() {
    let app = TestApp::boot(build, run_migrations).await;
    for names in [
        &["note"][..],
        &["missing"],
        &["items", "note"],
        &["not a name!"],
    ] {
        let answer = app
            .get("/blk/lists/7")
            .blocks(names)
            .send()
            .await
            .assert_ok();
        answer.assert_full_page();
        // Still a refresh's answer: no cache keeps it.
        assert_eq!(answer.header("cache-control"), Some("private, no-store"));
        answer.assert_select("h1#title");
    }
}

#[rwfw_macros::test]
async fn without_the_headers_the_page_is_the_page() {
    let app = TestApp::boot(build, run_migrations).await;
    let page = app.get("/blk/lists/7").send().await.assert_ok();
    page.assert_full_page();
    assert_ne!(page.header("cache-control"), Some("private, no-store"));
}

#[rwfw_macros::test]
#[should_panic(expected = "the answer is the whole page")]
async fn block_panics_on_a_whole_page() {
    let app = TestApp::boot(build, run_migrations).await;
    let page = app.get("/blk/lists/7").send().await.assert_ok();
    page.block("items");
}

#[rwfw_macros::test]
#[should_panic(expected = "the answer has the blocks \"items\"")]
async fn block_panics_on_a_block_that_is_not_there() {
    let app = TestApp::boot(build, run_migrations).await;
    let answer = app
        .get("/blk/lists/7")
        .blocks(&["items"])
        .send()
        .await
        .assert_ok();
    answer.block("tally");
}

#[rwfw_macros::test]
#[should_panic(expected = "expected the whole page, got the blocks")]
async fn assert_full_page_panics_on_blocks() {
    let app = TestApp::boot(build, run_migrations).await;
    let answer = app
        .get("/blk/lists/7")
        .blocks(&["items"])
        .send()
        .await
        .assert_ok();
    answer.assert_full_page();
}
