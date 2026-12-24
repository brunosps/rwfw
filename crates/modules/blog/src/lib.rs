pub mod channels;
pub mod events;
#[cfg(feature = "testing")]
pub mod factories;
pub mod migrations;
pub mod models;
pub mod repositories;
pub mod use_cases;

use axum::Router;
use rwfw_core::app::AppState;
use rwfw_core::auth::Permission;
use rwfw_core::module::{Module, ModuleRegistration, NavItem};
use rwfw_core::streams::Channels;

#[rwfw_macros::rwfw_routes("src/routes")]
pub struct BlogRoutes;

pub struct BlogModule;

impl BlogModule {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl Module for BlogModule {
    fn name(&self) -> &str {
        "blog"
    }

    fn routes(&self) -> Router<AppState> {
        BlogRoutes::generated_routes()
    }

    fn channels(&self, c: &mut Channels) {
        channels::declare(c);
    }

    fn nav_items(&self) -> Vec<NavItem> {
        vec![NavItem {
            label: "Posts".to_string(),
            href: rwfw_macros::route!("/blog/posts"),
            icon: Some("file-text".to_string()),
        }]
    }

    fn migrations(&self) -> Vec<rwfw_core::migration::Migration> {
        migrations::migrations()
    }

    fn permissions(&self) -> Vec<Permission> {
        vec![
            Permission::new("blog.posts.view", "View blog posts"),
            Permission::new("blog.posts.create", "Create blog posts"),
            Permission::new("blog.posts.update", "Update blog posts"),
            Permission::new("blog.posts.delete", "Delete blog posts"),
        ]
    }

    /// The catalogs in the binary (`web/locales`): an app overrides any `blog.*` key in its
    /// `web/locales/<locale>.yaml`.
    fn locales(&self) -> &'static [(&'static str, &'static str)] {
        rwfw_macros::embed_locales!("web/locales")
    }

    fn web_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web"))
    }
}

inventory::submit! {
    ModuleRegistration::new("blog", || Box::new(BlogModule::new()))
}
