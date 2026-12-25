//! Server-side HTML view engine (MiniJinja) with Hotwire (Turbo + Stimulus), no npm.
//!
//! - [`ViewRenderer`] owns a MiniJinja environment with a layered loader: a disk
//!   overlay (`<exe>/web`), the source roots (one per module, namespaced, plus
//!   an app-level root), and an embedded baseline compiled into the binary.
//! - [`View`] is the Axum extractor handlers use: `v.render("blog/index", props)`.
//! - [`turbo`] builds Turbo Stream fragments for partial / real-time updates.
//! - [`shared`] holds the props every template gets (`auth`, `flash`, `errors`, ...).
//! - [`RedirectExt`] adds flash messages to axum's `Redirect`.
//! - [`no_prefetch`] and [`sensitive`] set the navigation policy of a route.

pub(crate) mod absolute;
pub(crate) mod error_pages;
mod extractor;
pub mod filters;
pub(crate) mod framework;
mod navigation;
mod overlay;
pub mod redirect;
mod renderer;
pub mod shared;
pub mod tags;
pub mod turbo;

/// A request that gets JSON back: a path under `/api/`, a JSON body, or an `Accept` that asks
/// for JSON and not for HTML (Turbo's names HTML).
pub use crate::flash::wants_json;
pub(crate) use extractor::describe_error;
pub use extractor::{TURBO_FRAME, View};
pub use navigation::{SEC_PURPOSE, Sensitive, X_SEC_PURPOSE, is_prefetch, no_prefetch, sensitive};
pub use overlay::exe_overlay_root;
pub use redirect::RedirectExt;
pub use renderer::{
    AssetEmbed, Layers, ModuleTemplates, TemplateEmbed, TemplateRoot, ViewRenderer, safe_join,
    sanitize,
};
pub(crate) use renderer::{display_path, template_sources};
