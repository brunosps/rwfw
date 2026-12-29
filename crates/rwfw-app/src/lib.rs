use axum::Router;
use axum::response::Redirect;
use rwfw_core::config::AppConfig;
use rwfw_core::module::{Module, ModuleRegistration};
use rwfw_core::schedule::Units;

// Force linker to include module crates so inventory can discover them.
extern crate mod_auth;
extern crate mod_blog;
extern crate mod_demo;
extern crate mod_home;

/// The templates and static files compiled into the binary.
pub mod embed;
/// The app's own jobs.
pub mod jobs;

pub fn registered_modules() -> Vec<Box<dyn Module>> {
    inventory::iter::<ModuleRegistration>
        .into_iter()
        .map(|reg| {
            tracing::info!(module = %reg.name, "Discovered module");
            reg.create()
        })
        .collect()
}

/// The app: its router and its state. `main.rs` hands it to `rwfw_core::process::run`, which
/// serves it and runs the worker as the role says.
pub async fn build_app(config: AppConfig) -> anyhow::Result<rwfw_core::app::App> {
    let mut app_builder = rwfw_core::app::RwfwApp::new(config)
        .web_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web"))
        .template_embed(embed::template_embed())
        .locale_embed(embed::locale_embed())
        .asset_embed(embed::asset_embed());

    for module in registered_modules() {
        app_builder = app_builder.module(module);
    }

    // Who has a role on a project of the demo (`/demo/projects`, `docs/AUTH.md`). The boot
    // checks the declaration against the tables, so `migrate` comes first.
    app_builder = mod_demo::projects::resources(app_builder);

    // `auth.org_sso`: whoever comes from an organization's provider is a member there
    // (`/demo/orgs`, `docs/SSO.md`).
    app_builder = mod_demo::companies::sign_in(app_builder);

    // Run by the worker (the `worker` and `all` roles), once an hour across every instance.
    app_builder = app_builder.schedule(|s| {
        s.job(jobs::PruneSessions).every(1.hours());
    });

    // `/vendor` and `/assets` are registered by `RwfwApp::build` itself, so
    // generated apps get them too.
    Ok(app_builder
        .build_app()
        .await?
        .map_router(|router| router.route("/", axum::routing::get(root_redirect))))
}

/// The router alone, for the tests (`TestApp`) and `rwfw_tauri::desktop::attach`.
pub async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    build_app(config).await?.into_router()
}

async fn root_redirect() -> Redirect {
    Redirect::to("/home")
}

pub async fn run_migrations(
    config: &AppConfig,
) -> anyhow::Result<rwfw_core::migration::MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules = registered_modules();
    rwfw_core::migration::run_pending_migrations(&db, &modules).await
}
