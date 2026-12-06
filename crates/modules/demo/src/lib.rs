use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::extract::Query;
use axum::response::Response;
use rwfw_core::app::AppState;
use rwfw_core::module::{Module, ModuleRegistration, NavItem};
use rwfw_core::reactive::Ctx;
use rwfw_core::view::View;
use rwfw_macros::{ReactiveComponent, reactive_actions};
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

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/counter", axum::routing::get(counter))
            .route("/frames", axum::routing::get(frames))
    }

    fn nav_items(&self) -> Vec<NavItem> {
        vec![
            NavItem {
                label: "Counter".to_string(),
                href: "/demo/counter".to_string(),
                icon: Some("plus".to_string()),
            },
            NavItem {
                label: "Frames".to_string(),
                href: "/demo/frames".to_string(),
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

inventory::submit! {
    ModuleRegistration::new("demo", || Box::new(DemoModule::new()))
}
