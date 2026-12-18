pub mod accounts;
pub mod config;
pub mod forms;
pub mod jobs;
pub mod limits;
pub mod links;
pub mod mail;
pub mod middleware;
pub mod migrations;
pub mod models;
pub mod pages;
pub mod repositories;
pub mod sso;
pub mod strategies;
pub mod tokens;
pub mod use_cases;

use axum::Router;
use rwfw_core::app::AppState;
use rwfw_core::auth::Permission;
use rwfw_core::module::{Module, ModuleRegistration};

#[rwfw_macros::rwfw_routes("src/routes")]
pub struct AuthRoutes;

pub struct AuthModule;

impl AuthModule {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl Module for AuthModule {
    fn name(&self) -> &str {
        "auth"
    }

    fn routes(&self) -> Router<AppState> {
        AuthRoutes::generated_routes()
    }

    fn migrations(&self) -> Vec<rwfw_core::migration::Migration> {
        migrations::migrations()
    }

    fn permissions(&self) -> Vec<Permission> {
        vec![
            Permission::new("auth.users.manage", "Manage users"),
            Permission::new("auth.roles.manage", "Manage roles"),
            Permission::new("auth.permissions.manage", "Manage permissions"),
            Permission::new("auth.sessions.manage", "Manage sessions"),
        ]
    }

    fn limits(&self, limits: &mut rwfw_core::limits::Limits) {
        crate::limits::declare(limits);
    }

    /// The `auth:` section reads, its times are in range and its links are valid; in
    /// production, a feature that mails asks for `RWFW_SECRET_KEY`.
    fn check(&self, config: &rwfw_core::config::AppConfig) -> anyhow::Result<()> {
        config::AuthConfig::check(config)
    }

    /// The section, read once: `AuthConfig::from_state`.
    fn provide(
        &self,
        config: &rwfw_core::config::AppConfig,
        services: &mut rwfw_core::module::ModuleServices,
    ) -> anyhow::Result<()> {
        services.insert(config::AuthConfig::read(config)?);
        Ok(())
    }

    fn web_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web"))
    }

    /// The pages and mails, in the binary: an app overrides one with a file of the same name
    /// under its `web/templates/auth/`.
    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        rwfw_macros::embed_templates!("web/templates")
    }
}

inventory::submit! {
    ModuleRegistration::new("auth", || Box::new(AuthModule::new()))
}
