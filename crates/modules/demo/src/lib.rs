use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::extract::Query;
use axum::response::{Redirect, Response};
use rwfw_core::app::AppState;
use rwfw_core::module::{Module, ModuleRegistration, NavItem};
use rwfw_core::reactive::Ctx;
use rwfw_core::routes::declare;
use rwfw_core::view::View;
use rwfw_macros::{ReactiveComponent, reactive_actions, route};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, ReactiveComponent)]
#[reactive(name = "counter", template = "demo/reactive/counter")]
pub struct Counter {
    pub count: i64,
}

#[reactive_actions]
impl Counter {
    #[action]
    pub fn increment(&mut self, _ctx: &Ctx<'_>) {
        self.count += 1;
    }

    #[action]
    pub fn decrement(&mut self, _ctx: &Ctx<'_>) {
        self.count -= 1;
    }

    #[action]
    pub fn set(&mut self, _ctx: &Ctx<'_>, value: i64) {
        self.count = value;
    }
}

pub struct DemoModule;

impl DemoModule {
    pub fn new() -> Self {
        Self
    }
}

impl Default for DemoModule {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl Module for DemoModule {
    fn name(&self) -> &str {
        "demo"
    }

    /// Routes written by hand: `declare` puts each path in the route table, so templates can
    /// link to them with `route()`.
    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route(declare("/counter"), axum::routing::get(counter))
            .route(declare("/frames"), axum::routing::get(frames))
            .route(
                declare("/refresh"),
                axum::routing::get(refresh).post(add_one),
            )
            .route(
                declare("/report"),
                axum::routing::get(report)
                    .layer(axum::middleware::from_fn(rwfw_core::view::no_prefetch)),
            )
    }

    fn nav_items(&self) -> Vec<NavItem> {
        vec![
            NavItem {
                label: "Counter".to_string(),
                href: route!("/demo/counter"),
                icon: Some("plus".to_string()),
            },
            NavItem {
                label: "Frames".to_string(),
                href: route!("/demo/frames"),
                icon: None,
            },
            NavItem {
                label: "Morph".to_string(),
                href: route!("/demo/refresh"),
                icon: None,
            },
        ]
    }

    fn web_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web"))
    }
}

async fn counter(v: View) -> Response {
    let counter = v.reactive(&Counter { count: 0 });
    v.render("demo/counter", serde_json::json!({ "counter": counter }))
}

const FRAME_ITEMS: u32 = 12;
const FRAME_PAGE_SIZE: u32 = 4;

/// Counts renders of `/demo/frames`. The page shows it outside the frame, so a
/// frame navigation that keeps it unchanged did not reload the page.
static FRAME_PAGE_RENDERS: AtomicU64 = AtomicU64::new(0);

#[derive(Deserialize)]
struct FramesQuery {
    page: Option<u32>,
}

/// A list paged inside `<turbo-frame id="results">`. Paging sends
/// `Turbo-Frame: results`, and the view answers with the `results` block only.
async fn frames(v: View, Query(query): Query<FramesQuery>) -> Response {
    let pages = FRAME_ITEMS.div_ceil(FRAME_PAGE_SIZE);
    let page = query.page.unwrap_or(1).clamp(1, pages);
    let first = (page - 1) * FRAME_PAGE_SIZE + 1;
    let items: Vec<String> = (first..first + FRAME_PAGE_SIZE)
        .map(|n| format!("Item {n}"))
        .collect();
    let render = FRAME_PAGE_RENDERS.fetch_add(1, Ordering::Relaxed) + 1;
    v.render(
        "demo/frames",
        serde_json::json!({
            "items": items,
            "page": page,
            "pages": pages,
            "prev_page": (page > 1).then(|| page - 1),
            "next_page": (page < pages).then(|| page + 1),
            "render": render,
        }),
    )
}

/// The `/demo/refresh` counter, shared by every visitor.
static REFRESH_COUNT: AtomicU64 = AtomicU64::new(0);

/// A tall page with a form at the bottom. The form redirects back here, which
/// Turbo treats as a refresh: with the layout's `turbo-refresh-method=morph` it
/// morphs the page and keeps the scroll.
async fn refresh(v: View) -> Response {
    v.render(
        "demo/refresh",
        serde_json::json!({ "count": REFRESH_COUNT.load(Ordering::Relaxed) }),
    )
}

async fn add_one() -> Redirect {
    REFRESH_COUNT.fetch_add(1, Ordering::Relaxed);
    Redirect::to(&route!("/demo/refresh"))
}

/// Counts runs of the `/demo/report` handler.
static REPORT_RUNS: AtomicU64 = AtomicU64::new(0);

/// An "expensive" page behind `no_prefetch`: a hover over a link to it gets 204
/// and does not run this handler, so the count shows only real visits.
async fn report(v: View) -> Response {
    let runs = REPORT_RUNS.fetch_add(1, Ordering::Relaxed) + 1;
    v.render("demo/report", serde_json::json!({ "runs": runs }))
}

inventory::submit! {
    ModuleRegistration::new("demo", || Box::new(DemoModule::new()))
}
