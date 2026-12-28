//! The process of an app: [`run`] reads the argument (a role, `__rwfw <command>` or a command
//! of the app), builds the app, serves HTTP and runs the worker as the role says, and shuts
//! everything down on SIGTERM or Ctrl-C. A `main` of its own uses [`serve`]. The guide is
//! `docs/JOBS.md` (`rwfw docs jobs`).
//!
//! ```ignore
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     rwfw_core::process::run(
//!         rwfw_core::process::Entry::new(my_app::build_app)
//!             .migrations(my_app::run_migrations)
//!             .modules(my_app::registered_modules),
//!     )
//!     .await
//! }
//! ```

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

use tokio::sync::watch;

use crate::app::{App, AppState};
use crate::config::{AppConfig, Role};
use crate::jobs::Worker;
use crate::migration::MigrationReport;
use crate::module::Module;

type LocalFuture<T> = Pin<Box<dyn Future<Output = T>>>;
type BuildFn = Box<dyn FnOnce(AppConfig) -> LocalFuture<anyhow::Result<App>>>;
type MigrateFn = Rc<dyn Fn(AppConfig) -> LocalFuture<anyhow::Result<MigrationReport>>>;
type CommandFn = Box<dyn FnOnce(AppConfig, Vec<String>) -> LocalFuture<anyhow::Result<bool>>>;

/// How long the pools get to close at the end.
const CLOSE_POOLS: Duration = Duration::from_secs(1);

/// How long the shutdown waits for the traces that did not go out yet.
const FLUSH_TRACES: Duration = Duration::from_secs(5);
/// How long the shutdown waits for the statement that closes the presence rows.
const CLOSE_PRESENCE: Duration = Duration::from_secs(5);

/// What [`run`] needs of the app: its `build_app`, and optionally its migrations, its modules
/// and its own commands.
#[must_use]
pub struct Entry {
    build: BuildFn,
    migrations: Option<MigrateFn>,
    modules: fn() -> Vec<Box<dyn Module>>,
    commands: Option<CommandFn>,
}

impl Entry {
    /// `build` is the app's `build_app`: `async fn(AppConfig) -> anyhow::Result<App>`.
    pub fn new<B, Fut>(build: B) -> Self
    where
        B: FnOnce(AppConfig) -> Fut + 'static,
        Fut: Future<Output = anyhow::Result<App>> + 'static,
    {
        Entry {
            build: Box::new(move |config| Box::pin(build(config))),
            migrations: None,
            modules: Vec::new,
            commands: None,
        }
    }

    /// The app's `run_migrations`, for `__rwfw migrate` and the others.
    pub fn migrations<M>(mut self, migrations: M) -> Self
    where
        M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport> + 'static,
    {
        let migrations = Rc::new(migrations);
        self.migrations = Some(Rc::new(move |config: AppConfig| {
            let migrations = migrations.clone();
            Box::pin(async move { migrations(&config).await })
        }));
        self
    }

    /// The app's `registered_modules`, for `__rwfw migrate:status` and the others.
    pub fn modules(mut self, modules: fn() -> Vec<Box<dyn Module>>) -> Self {
        self.modules = modules;
        self
    }

    /// The app's own commands: `async fn(AppConfig, Vec<String>) -> anyhow::Result<bool>`, with
    /// every argument that is not a role nor `__rwfw`, `--help` included. `Ok(false)` means "not
    /// mine", and `run` then stops with "unknown command".
    pub fn commands<C, Fut>(mut self, commands: C) -> Self
    where
        C: FnOnce(AppConfig, Vec<String>) -> Fut + 'static,
        Fut: Future<Output = anyhow::Result<bool>> + 'static,
    {
        self.commands = Some(Box::new(move |config, args| {
            Box::pin(commands(config, args))
        }));
        self
    }
}

/// The whole process: the config, the log, the argument, the build, and [`serve`]. It comes
/// back only with an error of the boot; after the shutdown it ends the process with
/// `std::process::exit(0)`, without running what follows it.
///
/// | Argument | What it does |
/// |---|---|
/// | none | the role of the config (`role`, `all` by default) |
/// | `web` | HTTP only; enqueues work |
/// | `worker` | the worker only, no HTTP listener |
/// | `all` | both |
/// | `__rwfw <command>` | `rwfw_core::command::run`; `authz:*` and `api-tokens:*` build the app first |
/// | anything else | the app's [`commands`](Entry::commands) |
pub async fn run(entry: Entry) -> anyhow::Result<()> {
    let config = AppConfig::load()?;
    match config.logging() {
        Ok(logging) => crate::logging::init(&logging),
        Err(_) => crate::logging::init_default(),
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let role = match Argument::read(&args)? {
        Argument::None => config.role()?,
        Argument::Role(role) => role,
        Argument::Rwfw(command) => {
            // The `authz:*` commands read the resource types, which only `build_app` declares.
            if let Some((name, args)) = command.split_first()
                && crate::authz::admin::COMMANDS.contains(&name.as_str())
            {
                let app = (entry.build)(config).await?;
                let state = app.state();
                let result =
                    crate::authz::admin::run(name, args, state, &mut std::io::stdout()).await;
                state.bus.close();
                return result;
            }
            // The `api-tokens:*` commands read the types of the tokens, the same way.
            if let Some((name, args)) = command.split_first()
                && crate::api_tokens::admin::COMMANDS.contains(&name.as_str())
            {
                let app = (entry.build)(config).await?;
                let state = app.state();
                let result =
                    crate::api_tokens::admin::run(name, args, state, &mut std::io::stdout()).await;
                state.bus.close();
                return result;
            }
            let migrations = entry.migrations.clone();
            let migrate = async |config: &AppConfig| match &migrations {
                Some(migrations) => migrations(config.clone()).await,
                None => anyhow::bail!(
                    "this app gives process::run no migrations: add \
                     `.migrations(my_app::run_migrations)` to its Entry"
                ),
            };
            return crate::command::run(command, &config, migrate, entry.modules).await;
        }
        Argument::Other(first) => {
            if let Some(commands) = entry.commands
                && commands(config, args.clone()).await?
            {
                return Ok(());
            }
            anyhow::bail!("unknown command `{first}`; use web, worker, all or __rwfw <command>");
        }
    };
    let config = config.with_override("role", role.as_str())?;
    let app = (entry.build)(config).await?;
    serve(app, role).await
}

/// What the first argument of the process asks for.
#[derive(Debug, PartialEq, Eq)]
enum Argument<'a> {
    /// No argument: the config's role.
    None,
    Role(Role),
    /// `__rwfw` and what follows it.
    Rwfw(&'a [String]),
    /// Anything else, for the app's commands.
    Other(&'a str),
}

impl<'a> Argument<'a> {
    fn read(args: &'a [String]) -> anyhow::Result<Self> {
        let Some(first) = args.first() else {
            return Ok(Argument::None);
        };
        if first == "__rwfw" {
            return Ok(Argument::Rwfw(&args[1..]));
        }
        match Role::parse(first) {
            Some(_) if args.len() > 1 => anyhow::bail!(
                "the role `{first}` takes no more arguments (got `{}`)",
                args[1..].join(" ")
            ),
            Some(role) => Ok(Argument::Role(role)),
            None => Ok(Argument::Other(first)),
        }
    }
}

/// An `api-tokens:*` command of the app of `state`, with what it printed: for a test, which has
/// no process to run it in.
#[doc(hidden)]
pub async fn run_api_tokens_for_test(state: &AppState, line: &[&str]) -> anyhow::Result<String> {
    let (command, args) = line.split_first().expect("a command");
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let mut out = Vec::new();
    crate::api_tokens::admin::run(command, &args, state, &mut out).await?;
    Ok(String::from_utf8(out)?)
}

/// Serve a built app as `role`: HTTP with `ConnectInfo<SocketAddr>` and a graceful shutdown,
/// the worker, and on SIGTERM or Ctrl-C the shutdown of `docs/JOBS.md`: no more accepts nor
/// claims, the bus closed, the jobs told to stop and waited for up to `jobs.shutdown_secs`,
/// what is left given back to the queue, the pools closed, and `std::process::exit(0)`. A
/// second signal gives back what still runs and exits. It comes back only with an error of
/// the boot. The role is the one the app was built for.
pub async fn serve(app: App, role: Role) -> anyhow::Result<()> {
    let built = app.state().role();
    if built != role {
        anyhow::bail!(
            "the app was built for role {built}, but serve got {role}: set role in the config \
             before build_app"
        );
    }
    let (router, state) = app.into_parts();
    let mut signals = Signals::new()?;
    let worker = if role.runs_jobs() {
        Some(Worker::start(state.clone()).await?)
    } else {
        None
    };

    let (stop, stopped) = watch::channel(false);
    let mut server = if role.serves_http() {
        let server = state
            .config
            .server()
            .unwrap_or_else(|_| crate::config::ServerConfig {
                host: "0.0.0.0".to_string(),
                port: 3000,
            });
        let addr = format!("{}:{}", server.host, server.port);
        let listener = tokio::net::TcpListener::bind(&addr).await?;
        tracing::info!(addr = %addr, role = %role, "Server listening");
        // The presence rows an instance left behind (it fell, and was the only one): swept now,
        // with their notices. Nothing when the app has no `rwfw_presence` table.
        let boot = state.clone();
        tokio::spawn(state.clock.clone().scope(async move {
            boot.streams
                .presence()
                .sweep_expired(&boot.db, &boot.bus)
                .await;
        }));
        let stopped = stopped.clone();
        Some(tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(until_set(stopped))
            .await
        }))
    } else {
        drop(router);
        tracing::info!(role = %role, "Worker started");
        None
    };

    // Until the first signal, or until the server stops by itself.
    match &mut server {
        Some(task) => {
            tokio::select! {
                _ = signals.next() => {}
                result = task => {
                    match result {
                        Ok(Ok(())) => tracing::error!("the HTTP server stopped"),
                        Ok(Err(error)) => tracing::error!("the HTTP server stopped: {error}"),
                        Err(error) => tracing::error!("the HTTP server stopped: {error}"),
                    }
                    server = None;
                }
            }
        }
        None => signals.next().await,
    }
    let deadline = Duration::from_secs(state.jobs.config().shutdown_secs);
    tracing::info!(
        "shutting down: requests and jobs get {}s to finish",
        deadline.as_secs()
    );

    // 1. No more accepts nor claims. 2. The bus. 3, 4, 5. The jobs, in the worker's shutdown.
    stop.send_replace(true);
    let hurry = worker.as_ref().map(|worker| worker.hurry());
    let worker = worker.map(|worker| tokio::spawn(worker.shutdown(deadline)));
    state.bus.close();

    // The sockets see the bus closed: each sends `stop renew`, lets its call in flight answer
    // and goes. axum's graceful shutdown does not wait for a connection that upgraded. Then the
    // presence rows of this instance close: they live the grace more, so the connections come
    // back on another instance before the pages see them go.
    let streams = state.streams.clone();
    let db = state.db.clone();
    let sockets = async move {
        let wait = Duration::from_secs(streams.config().socket_drain_secs + 2);
        if !streams.registry().sockets_drained(wait).await {
            tracing::warn!(
                target: "rwfw::streams",
                left = streams.registry().sockets(),
                "sockets still open at the shutdown's deadline"
            );
        }
        let closing = streams.presence().close_instance(&db);
        if tokio::time::timeout(CLOSE_PRESENCE, closing).await.is_err() {
            tracing::warn!(target: "rwfw::presence", "presence: closing the instance's rows took too long");
        }
    };
    let drain = async {
        let http = async {
            if let Some(server) = &mut server {
                let _ = tokio::time::timeout(deadline, server).await;
            }
        };
        tokio::join!(http, sockets);
        if let Some(worker) = worker {
            let _ = worker.await;
        }
    };
    tokio::select! {
        _ = drain => {}
        _ = signals.next() => {
            tracing::warn!("a second signal: giving back what still runs");
            if let Some(hurry) = &hurry {
                hurry.now();
                let _ = tokio::time::timeout(Duration::from_secs(5), hurry.idle()).await;
            }
        }
    }
    if let Some(server) = &server {
        server.abort();
    }

    // 6. The last traces; the pools; then out, without the runtime's drop.
    tokio::select! {
        _ = state.tracer.flush(FLUSH_TRACES) => {}
        _ = signals.next() => tracing::warn!("another signal: the last traces are not sent"),
    }
    let _ = tokio::time::timeout(CLOSE_POOLS, state.db.clone().close()).await;
    std::process::exit(0)
}

/// The executable's file name: what an app is called when its config does not say.
pub(crate) fn name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "app".to_string())
}

/// Resolves once `stopped` is set. (The `Ref` of `wait_for` is not `Send`, so it stays
/// inside.)
async fn until_set(mut stopped: watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stopped| *stopped).await;
}

/// SIGTERM and SIGINT on unix; Ctrl-C elsewhere.
struct Signals {
    #[cfg(unix)]
    term: tokio::signal::unix::Signal,
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
}

impl Signals {
    fn new() -> anyhow::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Signals {
                term: signal(SignalKind::terminate())?,
                interrupt: signal(SignalKind::interrupt())?,
            })
        }
        #[cfg(not(unix))]
        {
            Ok(Signals {})
        }
    }

    async fn next(&mut self) {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = self.term.recv() => {}
                _ = self.interrupt.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn the_first_argument_picks_what_the_process_does() {
        assert_eq!(Argument::read(&args(&[])).unwrap(), Argument::None);
        assert_eq!(
            Argument::read(&args(&["web"])).unwrap(),
            Argument::Role(Role::Web)
        );
        assert_eq!(
            Argument::read(&args(&["worker"])).unwrap(),
            Argument::Role(Role::Worker)
        );
        assert_eq!(
            Argument::read(&args(&["all"])).unwrap(),
            Argument::Role(Role::All)
        );
        let rwfw = args(&["__rwfw", "jobs:status", "--x"]);
        assert_eq!(Argument::read(&rwfw).unwrap(), Argument::Rwfw(&rwfw[1..]));
        assert_eq!(
            Argument::read(&args(&["wroker"])).unwrap(),
            Argument::Other("wroker")
        );
        assert_eq!(
            Argument::read(&args(&["admin", "web"])).unwrap(),
            Argument::Other("admin")
        );
        assert_eq!(
            Argument::read(&args(&["--help"])).unwrap(),
            Argument::Other("--help")
        );
        let error = Argument::read(&args(&["worker", "now"])).unwrap_err();
        assert_eq!(
            error.to_string(),
            "the role `worker` takes no more arguments (got `now`)"
        );
    }
}
