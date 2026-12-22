//! Tauri glue (feature `desktop`): boot the in-process server and point a
//! webview window at it.
//!
//! `tauri::generate_context!()` is intentionally NOT here — it must live in the
//! final app crate, which owns `tauri.conf.json`. A generated desktop `main.rs`
//! does:
//!
//! ```ignore
//! fn main() -> anyhow::Result<()> {
//!     let config = rwfw_core::config::AppConfig::load()?;
//!     tauri::async_runtime::block_on(my_app::run_migrations(&config))?;
//!     tauri::Builder::default()
//!         .setup(move |app| {
//!             rwfw_tauri::desktop::attach(app, config, my_app::build_router)
//!                 .map_err(|e| e.to_string())?;
//!             Ok(())
//!         })
//!         .run(tauri::generate_context!())
//!         .map_err(|e| anyhow::anyhow!("tauri: {e}"))?;
//!     Ok(())
//! }
//! ```

use std::future::Future;

use axum::Router;
use rwfw_core::config::AppConfig;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use crate::ServerHandle;

/// Boot the app with `build_app` in-process on a loopback port, with its job worker (role
/// `all`), open a webview window pointed at it, and stop it when that window closes: the
/// running jobs get [`SHUTDOWN`](crate::SHUTDOWN), and the rest go back to the queue for the
/// next start. Call from a Tauri `setup` hook. Migrations are the caller's responsibility (run
/// them before building the window). A binary with a Mailable that is on in `config` is refused:
/// mail does not run on the desktop yet. A Mailable whose `when` is false in `config` does not
/// count.
pub fn attach_app<F, Fut>(app: &tauri::App, config: AppConfig, build_app: F) -> anyhow::Result<()>
where
    F: FnOnce(AppConfig) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<rwfw_core::app::App>> + Send + 'static,
{
    let mailables = rwfw_core::mail::__registered_mailables(&config);
    if !mailables.is_empty() && !config.is_test_harness() {
        anyhow::bail!(
            "mail is not supported on desktop yet: the binary registers {}",
            mailables.join(", ")
        );
    }
    let handle: ServerHandle =
        tauri::async_runtime::block_on(crate::serve_app_in_background_with(config, build_app))?;
    open_window(app, handle)
}

/// Boot `router_factory` in-process on a loopback port, open a webview window
/// pointed at it, and cancel the server when that window closes. Call from a
/// Tauri `setup` hook. Migrations are the caller's responsibility (run them
/// before building the window). It runs no job: with jobs on in `config`, or a `storage:`
/// section, it refuses, and the app calls [`attach_app`].
pub fn attach<F, Fut>(app: &tauri::App, config: AppConfig, router_factory: F) -> anyhow::Result<()>
where
    F: FnOnce(AppConfig) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<Router>> + Send + 'static,
{
    if !rwfw_core::jobs::__registered_jobs(&config).is_empty() && !config.is_test_harness() {
        anyhow::bail!(
            "jobs are registered, but rwfw_tauri::desktop::attach cannot run them: call \
             attach_app(app, config, build_app)"
        );
    }
    if matches!(config.storage(), Ok(Some(_))) && !config.is_test_harness() {
        anyhow::bail!(
            "the config has a storage: section, whose maintenance runs in the worker, but \
             rwfw_tauri::desktop::attach runs none: call attach_app(app, config, build_app)"
        );
    }
    // Tauri's async runtime is Tokio; block the setup hook on async boot.
    let handle: ServerHandle =
        tauri::async_runtime::block_on(crate::serve_in_background_with(config, router_factory))?;
    open_window(app, handle)
}

fn open_window(app: &tauri::App, handle: ServerHandle) -> anyhow::Result<()> {
    let url = format!("{}/", handle.base_url());
    let handle = std::sync::Arc::new(handle);
    let closing = handle.clone();

    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse()?))
        .title("RWFW")
        .inner_size(1200.0, 800.0)
        .build()?;

    window.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        ) {
            // The jobs that run get a short while, the rest go back to the queue; then the
            // server stops. A second event finds nothing left to stop.
            tauri::async_runtime::block_on(closing.stop_jobs(crate::SHUTDOWN));
        }
    });

    // Park the handle in Tauri state so its `Drop` (which cancels the server)
    // does not fire at the end of `setup`; the server lives until app exit.
    app.manage(handle);
    Ok(())
}
