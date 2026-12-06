//! Server-side HTML view engine (MiniJinja) with Hotwire (Turbo + Stimulus), no npm.
//!
//! - [`ViewRenderer`] owns a MiniJinja environment with a layered loader: a disk
//!   overlay (`<exe>/web`), the source roots (one per module, namespaced, plus
//!   an app-level root), and an embedded baseline compiled into the binary.
//! - [`View`] is the Axum extractor handlers use: `v.render("blog/index", props)`.
//! - [`turbo`] builds Turbo Stream fragments for partial / real-time updates.
//! - [`shared`] holds the props every template gets (`auth`, `flash`, `errors`, ...).
//! - [`RedirectExt`] adds flash messages to axum's `Redirect`.

mod extractor;
mod overlay;
pub mod redirect;
mod renderer;
pub mod shared;
pub mod tags;
pub mod turbo;

pub use extractor::{TURBO_FRAME, View};
pub use overlay::exe_overlay_root;
pub use redirect::RedirectExt;
pub use renderer::{
    AssetEmbed, Layers, TemplateEmbed, TemplateRoot, ViewRenderer, safe_join, sanitize,
};
