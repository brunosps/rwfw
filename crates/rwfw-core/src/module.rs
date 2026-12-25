use crate::app::AppState;
use crate::auth::Permission;
use crate::config::AppConfig;
use crate::migration::Migration;
use axum::Router;
use serde::Serialize;
use std::any::Any;
use std::future::Future;
use std::pin::Pin;

/// Check a module's [`Module::api_prefix`]: `/api/` plus at least one static
/// segment, no trailing slash, no route parameters.
pub fn validate_api_prefix(module: &str, prefix: &str) -> anyhow::Result<()> {
    let rest = prefix.strip_prefix("/api/").ok_or_else(|| {
        anyhow::anyhow!(
            "module `{module}`: api_prefix `{prefix}` must start with `/api/` \
             (that prefix is what exempts API routes from CSRF)"
        )
    })?;
    let valid = !rest.is_empty()
        && !rest.ends_with('/')
        && rest
            .split('/')
            .all(|segment| !segment.is_empty() && !segment.contains(['{', '}', '*', ':']));
    if !valid {
        anyhow::bail!(
            "module `{module}`: api_prefix `{prefix}` must look like `/api/<segment>[/<segment>...]` \
             with no trailing slash or route parameters"
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct NavItem {
    pub label: String,
    pub href: String,
    pub icon: Option<String>,
}

#[async_trait::async_trait]
pub trait Module: Send + Sync {
    fn name(&self) -> &str;
    fn routes(&self) -> Router<AppState>;
    fn api_routes(&self) -> Option<Router<AppState>> {
        None
    }
    /// Where [`Module::api_routes`] is mounted. Defaults to `/api/<name>`.
    ///
    /// Override it to version an API (`/api/v1`) without renaming the module:
    /// the name also sets the HTML prefix, the template namespace, and the
    /// migration and permission keys. It must start with `/api/`, because that
    /// prefix is what exempts API calls from the CSRF check.
    fn api_prefix(&self) -> String {
        format!("/api/{}", self.name())
    }
    fn migrations(&self) -> Vec<Migration> {
        vec![]
    }
    fn permissions(&self) -> Vec<Permission> {
        vec![]
    }
    async fn migrate(&self, db: &sea_orm::DatabaseConnection) -> anyhow::Result<()> {
        crate::migration::run_module_migrations(db, self.name(), self.migrations()).await?;
        Ok(())
    }
    fn services(&self) -> Vec<Box<dyn Any + Send + Sync>> {
        vec![]
    }
    fn nav_items(&self) -> Vec<NavItem> {
        vec![]
    }
    /// Filesystem root for this module's web assets (`web/templates`,
    /// `web/components`). Implemented per-module via `CARGO_MANIFEST_DIR` so the
    /// path is absolute and independent of the process working directory.
    fn web_root(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// The module's schedules, which the worker fires: by convention the module's
    /// `schedule.rs` (docs/SCHEDULE.md). None by default.
    fn schedule(&self, schedule: &mut crate::schedule::Schedule) {
        let _ = schedule;
    }
    /// The module's rate limits and outbound budgets: by convention the module's `limits.rs`
    /// (docs/LIMITS.md). None by default.
    fn limits(&self, limits: &mut crate::limits::Limits) {
        let _ = limits;
    }
    /// The channels the module's pages may listen to, and who may: by convention the module's
    /// `channels.rs` (docs/STREAMS.md). None by default.
    fn channels(&self, channels: &mut crate::streams::Channels) {
        let _ = channels;
    }
    /// Check the module's section of the config: at the start of `build_app`, before anything
    /// connects and before the `when` of the module's mails and jobs read the section, and
    /// before the module's commands. An error stops the boot, with the module's name.
    fn check(&self, config: &AppConfig) -> anyhow::Result<()> {
        let _ = config;
        Ok(())
    }
    /// What the module's handlers, jobs and commands get with `state.get::<T>()`, `ctx.get::<T>()`
    /// and a command's `ctx.get::<T>()`, built once from the config after [`check`](Self::check):
    /// `services.insert(AuthConfig::read(config)?)`. A service of the same type the app gave
    /// with `RwfwApp::provide` wins.
    fn provide(&self, config: &AppConfig, services: &mut ModuleServices) -> anyhow::Result<()> {
        let _ = (config, services);
        Ok(())
    }
    /// Runs in every process that builds the app, once the state is ready: the module looks at
    /// `state.role()` to choose what it does. An error stops the boot.
    async fn boot(&self, state: &AppState) -> anyhow::Result<()> {
        let _ = state;
        Ok(())
    }
    /// The module's commands, run as `<app> __rwfw <module>:<command>` (the CLI's `rwfw
    /// <module> <command>`). A command gets the config, the database and the queue, never an
    /// `AppState`: it starts no listener, watcher or worker.
    fn commands(&self) -> Vec<ModuleCommand> {
        vec![]
    }
    /// The module's templates compiled into the binary, as `("<path under web/templates>",
    /// source)`: `rwfw_macros::embed_templates!("web/templates")`. They answer under the
    /// module's namespace (`auth/login.html.j2`) below every file on disk and the app's embed,
    /// so the app overrides one with a file of the same name.
    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    /// The module's catalogs compiled into the binary, as `("<locale>.yaml", source)`:
    /// `rwfw_macros::embed_locales!("web/locales")`. Their keys start with the module's name
    /// (`auth.login.title`); the app's `web/locales` overrides any of them (`docs/I18N.md`).
    fn locales(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
}

/// The future of a [`ModuleCommand`].
pub type CommandFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;

/// A command of a module: `<app> __rwfw <module>:<name> <args>`.
///
/// ```ignore
/// fn commands(&self) -> Vec<ModuleCommand> {
///     vec![ModuleCommand {
///         name: "send-reset",
///         usage: "<email>",
///         about: "Send a password reset link",
///         run: |ctx| Box::pin(send_reset(ctx)),
///     }]
/// }
///
/// async fn send_reset(ctx: &mut CommandContext) -> anyhow::Result<()> {
///     let [email] = ctx.args() else { anyhow::bail!("usage: auth:send-reset <email>") };
///     writeln!(ctx.out(), "Sent to {email}.")?;
///     Ok(())
/// }
/// ```
#[derive(Clone)]
pub struct ModuleCommand {
    /// `[a-z0-9-]`, after the module's name and a colon.
    pub name: &'static str,
    /// The arguments, for the usage line: `<email> [--force]`.
    pub usage: &'static str,
    /// One line on what it does.
    pub about: &'static str,
    pub run: for<'a> fn(&'a mut CommandContext) -> CommandFuture<'a>,
}

impl std::fmt::Debug for ModuleCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleCommand")
            .field("name", &self.name)
            .field("usage", &self.usage)
            .finish_non_exhaustive()
    }
}

/// What a module gives in [`Module::provide`], by exact type.
#[derive(Default)]
pub struct ModuleServices {
    pub(crate) map: std::collections::HashMap<
        std::any::TypeId,
        std::sync::Arc<dyn std::any::Any + Send + Sync>,
    >,
}

impl ModuleServices {
    /// Give a value: the last `insert` of a type wins.
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.map
            .insert(std::any::TypeId::of::<T>(), std::sync::Arc::new(value));
    }

    /// Every module's services, after every module's `check`.
    pub(crate) fn of(
        modules: &[Box<dyn Module>],
        config: &AppConfig,
    ) -> anyhow::Result<ModuleServices> {
        let mut services = ModuleServices::default();
        for module in modules {
            module
                .provide(config, &mut services)
                .map_err(|error| anyhow::anyhow!("module `{}`: {error:#}", module.name()))?;
        }
        Ok(services)
    }
}

/// What a [`ModuleCommand`] gets: the app's config, a connection to its database, the queue to
/// enqueue in, its arguments and where it writes.
pub struct CommandContext {
    pub(crate) services: ModuleServices,
    pub(crate) config: AppConfig,
    pub(crate) db: sea_orm::DatabaseConnection,
    pub(crate) jobs: crate::jobs::Jobs,
    pub(crate) args: Vec<String>,
    pub(crate) out: Vec<u8>,
}

impl CommandContext {
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// The app's pool, as the role of the migrations (`rwfw jobs` uses the same).
    pub fn db(&self) -> &sea_orm::DatabaseConnection {
        &self.db
    }

    /// The queue: `ctx.jobs().enqueue_in(ctx.db(), job)`. Nothing runs here; the app's
    /// workers take the job.
    pub fn jobs(&self) -> &crate::jobs::Jobs {
        &self.jobs
    }

    /// A service a module gave in [`Module::provide`].
    pub fn get<T: Send + Sync + 'static>(
        &self,
    ) -> Result<std::sync::Arc<T>, crate::jobs::MissingService> {
        self.services
            .map
            .get(&std::any::TypeId::of::<T>())
            .and_then(|service| service.clone().downcast::<T>().ok())
            .ok_or(crate::jobs::MissingService {
                type_name: std::any::type_name::<T>(),
            })
    }

    /// The arguments after the command's name.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// Where the command writes what it tells the user.
    pub fn out(&mut self) -> &mut impl std::io::Write {
        &mut self.out
    }
}

/// A command name: `[a-z0-9-]`, 1 to 64 bytes.
pub(crate) fn valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub struct ModuleRegistration {
    pub name: &'static str,
    pub factory: fn() -> Box<dyn Module>,
}

impl ModuleRegistration {
    pub const fn new(name: &'static str, factory: fn() -> Box<dyn Module>) -> Self {
        Self { name, factory }
    }

    pub fn create(&self) -> Box<dyn Module> {
        (self.factory)()
    }
}

inventory::collect!(ModuleRegistration);

#[cfg(test)]
mod tests {
    use super::validate_api_prefix;

    #[test]
    fn accepts_api_prefixes() {
        for prefix in ["/api/blog", "/api/v1", "/api/v1/sync"] {
            validate_api_prefix("m", prefix).unwrap();
        }
    }

    #[test]
    fn rejects_prefixes_outside_api_or_malformed() {
        for prefix in [
            "/v1",
            "/apiv1",
            "/api",
            "/api/",
            "/api/v1/",
            "/api//v1",
            "/api/{tenant}",
            "/api/*rest",
        ] {
            assert!(
                validate_api_prefix("m", prefix).is_err(),
                "{prefix} should be rejected"
            );
        }
    }
}
