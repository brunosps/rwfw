pub mod batch;
pub mod channels;
pub mod companies;
pub mod devices;
pub mod events;
pub mod export;
pub mod files;
pub mod keys;
pub mod mail;
pub mod migrations;
pub mod notifications;
pub mod preferences;
pub mod projects;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::AppState;
use rwfw_core::module::{Module, ModuleRegistration, NavItem};
use rwfw_core::reactive::Ctx;
use rwfw_core::routes::declare;
use rwfw_core::streams::Channels;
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
            .route(declare("/lazy"), axum::routing::get(lazy).post(lazy_save))
            .route(declare("/lazy/stats"), axum::routing::get(lazy_stats))
            .route(declare("/lazy/below"), axum::routing::get(lazy_below))
            .route(declare("/lazy/broken"), axum::routing::get(broken))
            .route(declare("/poll"), axum::routing::get(poll).post(start_job))
            .route(declare("/poll/broken"), axum::routing::get(broken))
            .route(declare("/export"), axum::routing::post(export::start))
            .route(declare("/exports/{id}"), axum::routing::get(export::show))
            .route(declare("/batch"), axum::routing::get(batch::show))
            .route(declare("/batch/chain"), axum::routing::post(batch::chain))
            .route(declare("/batch/run"), axum::routing::post(batch::run))
            .route(declare("/batch/steps"), axum::routing::post(batch::steps))
            .route(
                declare("/notifications"),
                axum::routing::get(preferences::show).post(preferences::set),
            )
            .route(
                declare("/files"),
                axum::routing::get(files::show).post(files::save),
            )
            .route(
                declare("/files/uploads"),
                axum::routing::post(files::ticket),
            )
            .route(
                declare("/files/form"),
                axum::routing::post(files::save_form),
            )
            .route(
                declare("/files/{id}/delete"),
                axum::routing::post(files::delete),
            )
            .merge(devices::page_routes())
            .merge(projects::page_routes())
            .merge(companies::page_routes())
            .merge(keys::routes())
    }

    /// The fake device's socket: `GET /api/demo/devices/socket`.
    fn api_routes(&self) -> Option<Router<AppState>> {
        Some(devices::api_routes())
    }

    fn channels(&self, c: &mut Channels) {
        channels::declare(c);
    }

    fn migrations(&self) -> Vec<rwfw_core::migration::Migration> {
        migrations::migrations()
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
            NavItem {
                label: "Lazy".to_string(),
                href: route!("/demo/lazy"),
                icon: None,
            },
            NavItem {
                label: "Polling".to_string(),
                href: route!("/demo/poll"),
                icon: None,
            },
            NavItem {
                label: "Batch".to_string(),
                href: route!("/demo/batch"),
                icon: None,
            },
            NavItem {
                label: "Devices".to_string(),
                href: route!("/demo/devices"),
                icon: None,
            },
            NavItem {
                label: "Notifications".to_string(),
                href: route!("/demo/notifications"),
                icon: None,
            },
            NavItem {
                label: "Files".to_string(),
                href: route!("/demo/files"),
                icon: None,
            },
            NavItem {
                label: "Projects".to_string(),
                href: route!("/demo/projects"),
                icon: None,
            },
        ]
    }

    /// The catalogs in the binary (`web/locales`): an app overrides any `demo.*` key in its
    /// `web/locales/<locale>.yaml`.
    fn locales(&self) -> &'static [(&'static str, &'static str)] {
        rwfw_macros::embed_locales!("web/locales")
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

/// Counts posts of the `/demo/lazy` form.
static LAZY_SAVES: AtomicU64 = AtomicU64::new(0);
/// Counts loads of each lazy panel, shown in the panel: a reload changes the number.
static STATS_LOADS: AtomicU64 = AtomicU64::new(0);
static BELOW_LOADS: AtomicU64 = AtomicU64::new(0);

/// A fast page whose panels are `<x-lazy>` frames, each loading its own route.
async fn lazy(v: View) -> Response {
    v.render(
        "demo/lazy",
        serde_json::json!({ "saves": LAZY_SAVES.load(Ordering::Relaxed) }),
    )
}

/// Posts and comes back to the same page, which Turbo morphs: the panels reload
/// instead of going back to their skeleton.
async fn lazy_save() -> Redirect {
    LAZY_SAVES.fetch_add(1, Ordering::Relaxed);
    Redirect::to(&route!("/demo/lazy"))
}

/// The slow part. Its template extends the layout and holds the `stats` block, so the
/// frame gets the block alone and a direct visit gets a page.
async fn lazy_stats(v: View) -> Response {
    tokio::time::sleep(Duration::from_millis(400)).await;
    let load = STATS_LOADS.fetch_add(1, Ordering::Relaxed) + 1;
    v.render("demo/lazy/stats", serde_json::json!({ "load": load }))
}

/// The panel below the fold: requested only when it scrolls into view.
async fn lazy_below(v: View) -> Response {
    let load = BELOW_LOADS.fetch_add(1, Ordering::Relaxed) + 1;
    v.render("demo/lazy/below", serde_json::json!({ "load": load }))
}

/// A route that always fails with JSON, as `AppError` does.
async fn broken() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(serde_json::json!({ "error": "the report service is down" })),
    )
        .into_response()
}

/// How long a simulated export takes.
const JOB_DURATION: Duration = Duration::from_secs(6);
/// Exports older than this are forgotten when a new one starts.
const JOB_TTL: Duration = Duration::from_secs(600);

struct Job {
    started: Instant,
    polls: u64,
}

static JOBS: LazyLock<Mutex<HashMap<u64, Job>>> = LazyLock::new(Default::default);
static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

#[derive(Deserialize)]
struct PollQuery {
    job: Option<u64>,
}

/// The export's progress in the `job` block, which holds an `<x-poll>` pointing at
/// this same URL: a poll sends `Turbo-Frame: job` and gets the block alone.
async fn poll(v: View, Query(query): Query<PollQuery>) -> Response {
    let job = query.job.and_then(|id| {
        let mut jobs = JOBS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let job = jobs.get_mut(&id)?;
        if v.turbo_frame() == Some("job") {
            job.polls += 1;
        }
        let elapsed = job.started.elapsed().as_millis();
        let progress = (elapsed * 100 / JOB_DURATION.as_millis()).min(100);
        Some(serde_json::json!({
            "id": id,
            "progress": progress,
            "done": progress >= 100,
            "polls": job.polls,
        }))
    });
    v.render("demo/poll", serde_json::json!({ "job": job }))
}

async fn start_job() -> Redirect {
    let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed) + 1;
    let mut jobs = JOBS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    jobs.retain(|_, job| job.started.elapsed() < JOB_TTL);
    jobs.insert(
        id,
        Job {
            started: Instant::now(),
            polls: 0,
        },
    );
    Redirect::to(&route!("/demo/poll", job = id))
}

inventory::submit! {
    ModuleRegistration::new("demo", || Box::new(DemoModule::new()))
}
