//! Boot the rwfw axum app in-process on an ephemeral loopback port with graceful
//! shutdown, for embedding in a Tauri desktop window (or any host).
//!
//! The default build is GUI-free: it exposes [`serve_app_in_background_with`],
//! [`serve_in_background_with`] and [`ServerHandle`] and is fully testable headless (see
//! `tests/headless.rs`). The `desktop` feature adds the Tauri window glue in [`desktop`].

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Duration;

use axum::Router;
use rwfw_core::app::{App, AppState};
use rwfw_core::config::AppConfig;
use rwfw_core::jobs::{Released, Worker, WorkerHandle};
use tokio_util::sync::CancellationToken;

/// How long the running jobs get when the window closes.
pub const SHUTDOWN: Duration = Duration::from_secs(2);

/// How long [`ServerHandle::shutdown`] waits for the server's open connections, such as a live
/// page's stream, which only the bus's end closes (`jobs.shutdown_secs`'s default).
pub const JOIN_DEADLINE: Duration = Duration::from_secs(8);

#[cfg(feature = "desktop")]
pub mod desktop;

/// Handle to a running in-process server. Triggers graceful shutdown on an
/// explicit [`ServerHandle::shutdown`] or on `Drop`, so a closing window (which
/// drops the handle out of Tauri state) tears the server down.
pub struct ServerHandle {
    addr: SocketAddr,
    token: CancellationToken,
    join: tokio::task::JoinHandle<()>,
    /// The app's state and its worker, when it came from [`serve_app_in_background_with`].
    state: Option<AppState>,
    worker: Mutex<Option<WorkerHandle>>,
}

impl ServerHandle {
    /// The bound loopback address (port is non-zero after binding).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Base URL, e.g. `http://127.0.0.1:54321`.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// A clone of the cancellation token (e.g. to cancel from a window event).
    pub fn cancellation_token(&self) -> CancellationToken {
        self.token.clone()
    }

    /// The app's state, when it came from [`serve_app_in_background_with`].
    pub fn state(&self) -> Option<&AppState> {
        self.state.as_ref()
    }

    /// Stop the jobs: no more claims, the stop signal to every running job, up to `deadline`
    /// for them to finish, and the rest given back to the queue, for the next start. Then the
    /// bus closes and the server stops accepting. Safe to call twice.
    pub async fn stop_jobs(&self, deadline: Duration) -> Released {
        let worker = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        self.token.cancel();
        let released = match worker {
            Some(worker) => worker.shutdown(deadline).await,
            None => Released::default(),
        };
        if let Some(state) = &self.state {
            state.bus.close();
        }
        released
    }

    /// Trigger graceful shutdown and await the server task, up to [`JOIN_DEADLINE`]. The jobs
    /// get [`SHUTDOWN`].
    pub async fn shutdown(mut self) {
        self.stop_jobs(SHUTDOWN).await;
        // Await via `&mut` (not by-move) because `ServerHandle` is `Drop`. A server built by
        // `serve_in_background_with` has no bus to close, and its open streams would hold the
        // graceful shutdown for good.
        if tokio::time::timeout(JOIN_DEADLINE, &mut self.join)
            .await
            .is_err()
        {
            tracing::warn!("rwfw-tauri: open connections held the server past 8s; it stops");
            self.join.abort();
        }
        if let Some(state) = &self.state {
            rwfw_core::trace::flush(state, SHUTDOWN).await;
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        // Best-effort: signal shutdown even if `shutdown()` was never called.
        self.token.cancel();
    }
}

/// Build the app with `build_app` (the app crate's `build_app`) as role `all`, serve it on
/// `127.0.0.1:0` and start its job worker. [`ServerHandle::stop_jobs`] or
/// [`ServerHandle::shutdown`] gives the running jobs back to the queue.
pub async fn serve_app_in_background_with<F, Fut>(
    config: AppConfig,
    build_app: F,
) -> anyhow::Result<ServerHandle>
where
    F: FnOnce(AppConfig) -> Fut,
    Fut: Future<Output = anyhow::Result<App>>,
{
    let config = config
        .with_override("role", "all")?
        .with_random_streams_key();
    let (router, state) = build_app(config).await?.into_parts();
    let worker = Worker::start(state.clone()).await?;
    let mut handle = serve(router).await?;
    handle.state = Some(state);
    handle.worker = Mutex::new(Some(worker));
    Ok(handle)
}

/// Bind `127.0.0.1:0`, spawn `axum::serve` with graceful shutdown on a
/// [`CancellationToken`], and return the bound address + a shutdown handle.
///
/// `router_factory` builds the app's router, usually the app crate's
/// `build_router`. It runs no job: an app with jobs uses [`serve_app_in_background_with`].
pub async fn serve_in_background_with<F, Fut>(
    config: AppConfig,
    router_factory: F,
) -> anyhow::Result<ServerHandle>
where
    F: FnOnce(AppConfig) -> Fut,
    Fut: Future<Output = anyhow::Result<Router>>,
{
    let router = router_factory(config.with_random_streams_key()).await?;
    serve(router).await
}

async fn serve(router: Router) -> anyhow::Result<ServerHandle> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    tracing::info!(%addr, "rwfw-tauri server listening");

    let token = CancellationToken::new();
    let shutdown_token = token.clone();
    let join = tokio::spawn(async move {
        // The webview is the client: no proxy in front, the socket's address is it.
        let router = rwfw_core::client_ip::direct(router);
        let result = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move { shutdown_token.cancelled().await })
        .await;
        if let Err(error) = result {
            tracing::error!(%error, "rwfw-tauri server exited with error");
        }
    });

    Ok(ServerHandle {
        addr,
        token,
        join,
        state: None,
        worker: Mutex::new(None),
    })
}
