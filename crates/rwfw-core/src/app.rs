use crate::config::AppConfig;
use crate::module::{Module, NavItem};
use crate::view::shared::SharedData;
use crate::view::{TemplateRoot, ViewRenderer};
use axum::Router;
use axum::middleware;
use sea_orm::{ConnectionTrait, DatabaseConnection};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub db: DatabaseConnection,
    pub shared_data: Arc<SharedData>,
    pub view: ViewRenderer,
    /// The app's bus: its instances tell each other that something changed (see
    /// [`crate::bus`] and `docs/BUS.md`).
    pub bus: crate::bus::Bus,
    /// The app's queue: enqueue in the request's transaction with
    /// `state.jobs.enqueue_in(&db, job)` (see [`crate::jobs`] and `docs/JOBS.md`).
    pub jobs: crate::jobs::Jobs,
    /// Dev-only channel that pushes live-reload tokens (`"css"` / `"reload"`) to
    /// the browser via the `/__rwfw/livereload` SSE endpoint.
    pub dev_reload: tokio::sync::broadcast::Sender<String>,
    /// Disk-overlay root (`<exe>/web`) for runtime asset/template overrides.
    pub overlay_root: Option<PathBuf>,
    /// App web root (`CARGO_MANIFEST_DIR/web`) for disk asset serving in dev.
    pub app_web_root: Option<PathBuf>,
    /// Embedded static assets (vendor + assets); packaged fallback.
    pub asset_embed: Option<crate::view::AssetEmbed>,
    /// The files of `/assets` and `/vendor`, found in the layers above, with their version.
    pub assets: Arc<crate::assets::AssetStore>,
    /// HMAC key for stateless reactive component tokens.
    pub reactive_secret_key: Option<Vec<u8>>,
    /// The app's clock: the system clock, or a test's (see [`crate::clock`]). Every request
    /// runs inside it. A task the app spawns carries it with `state.clock.clone().scope(..)`.
    pub clock: crate::clock::Clock,
    modules_nav: Arc<Vec<ModuleNav>>,
    /// The scope resolver and the pool of the requests' transactions (see [`crate::scope`]).
    scoping: Arc<crate::scope::Scoping>,
    /// What the app gave with [`RwfwApp::provide`], by type.
    services: Services,
    /// What this process does: serve HTTP, run jobs, or both.
    role: crate::config::Role,
    /// `auth.email_confirmation`, read at the boot.
    email_confirmation: crate::auth::EmailConfirmation,
    /// `auth.second_factor` and `auth.confirm_ttl`, read at the boot.
    second_factor: crate::auth::SecondFactorRules,
    /// What runs once when the worker starts ([`RwfwApp::on_worker`]).
    on_worker: Arc<Vec<WorkerHook>>,
    /// The cache (`docs/CACHE.md`).
    pub cache: crate::cache::Cache,
    /// The rate limits (`docs/LIMITS.md`).
    pub limits: crate::limits::Limiter,
    /// The outbound budgets (`docs/LIMITS.md`).
    pub budgets: crate::budget::Budgets,
    /// The app's mail: `state.mail.send_in(&db, mail)` (see [`crate::mail`] and `docs/MAIL.md`).
    pub mail: crate::mail::Mail,
    /// The trusted proxies, for the client's address.
    pub(crate) client_ip: Arc<crate::client_ip::ClientIpSettings>,
    /// The live pages: the channels, their key and the `streams:` section (`docs/STREAMS.md`).
    pub streams: crate::streams::Streams,
    /// The app's notifications: `state.notify.send_in(&db, to, notification)` (see
    /// [`crate::notifications`] and `docs/NOTIFICATIONS.md`).
    pub notify: crate::notifications::Notifications,
    /// The app's files: `state.storage.put(Put::new("exports", bytes))` (see
    /// [`crate::storage`] and `docs/STORAGE.md`). Without the `storage:` section every call is
    /// `StorageError::NotConfigured`.
    pub storage: crate::storage::Storage,
    /// Each dispatch, for `app.events()`: on only when the test harness builds the app.
    pub(crate) events: crate::events::Recorder,
    /// The resource types of `RwfwApp::resource` (`docs/AUTH.md`).
    pub(crate) authz: Arc<crate::authz::Registry>,
    /// The `api_tokens:` section and the types of `RwfwApp::api_tokens` (`docs/API_TOKENS.md`).
    pub(crate) api_tokens: Arc<crate::api_tokens::ApiTokens>,
    /// The catalogs, `app.locale` and the app's resolver (`docs/I18N.md`).
    pub(crate) i18n: Arc<crate::i18n::I18n>,
    /// The app's features, turned on and off by command: `state.features.on(NEW_CHECKOUT)` (see
    /// [`crate::features`] and `docs/FEATURES.md`).
    pub features: crate::features::Features,
    /// The records of the requests and the jobs, and where they go (`docs/TRACING.md`).
    pub(crate) tracer: Arc<crate::trace::Tracer>,
}

/// A hook of [`RwfwApp::on_worker`].
pub(crate) type WorkerHook = Arc<
    dyn Fn(AppState) -> std::pin::Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>
        + Send
        + Sync,
>;

/// The app's services, by exact type. Immutable once the app is built.
pub(crate) type Services =
    Arc<std::collections::HashMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>>;

#[derive(Clone, serde::Serialize)]
pub struct ModuleNav {
    pub name: String,
    pub nav_items: Vec<NavItem>,
}

impl AppState {
    /// The locale of `app.locale`: what a request gets when the app chooses none, and what a
    /// job, a command or a mail without a locale of its own translates with.
    pub fn default_locale(&self) -> crate::i18n::Locale {
        self.i18n.default.clone()
    }

    /// The locale of `tag` (`pt-br` is `pt-BR`), for a job that kept the language of who asked:
    /// `app.locale` for a tag that is not one or that no catalog has.
    pub fn locale_for(&self, tag: &str) -> crate::i18n::Locale {
        self.i18n
            .locale_for(crate::i18n::locale_tag(tag).as_deref())
    }

    /// The app's catalogs: the framework's, the modules' and the app's.
    pub fn catalog(&self) -> &crate::i18n::Catalog {
        &self.i18n.catalog
    }

    pub fn modules_nav(&self) -> &[ModuleNav] {
        &self.modules_nav
    }

    pub(crate) fn scoping(&self) -> &crate::scope::Scoping {
        &self.scoping
    }

    /// A service the app gave with [`RwfwApp::provide`]: `state.get::<Mailer>()?`. The map is
    /// by exact type, so a service a test swaps goes in through its trait,
    /// `provide::<Arc<dyn MailBackend>>(..)`, and comes out as `get::<Arc<dyn MailBackend>>()`.
    pub fn get<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, crate::jobs::MissingService> {
        self.services
            .get(&std::any::TypeId::of::<T>())
            .and_then(|service| service.clone().downcast::<T>().ok())
            .ok_or(crate::jobs::MissingService {
                type_name: std::any::type_name::<T>(),
            })
    }

    /// What this process does: `web`, `worker` or `all` (`RWFW__ROLE`).
    pub fn role(&self) -> crate::config::Role {
        self.role
    }

    /// `auth.email_confirmation`: what a user without a confirmed email may do.
    pub fn email_confirmation(&self) -> crate::auth::EmailConfirmation {
        self.email_confirmation
    }

    /// `auth.second_factor`: who has to have a second factor, and how long a confirmation is
    /// worth.
    pub fn second_factor(&self) -> &crate::auth::SecondFactorRules {
        &self.second_factor
    }

    pub(crate) fn worker_hooks(&self) -> &[WorkerHook] {
        &self.on_worker
    }
}

#[derive(Clone)]
pub struct AppContext {
    pub state: AppState,
}

type FallbackFn = Box<dyn FnOnce(Router<AppState>) -> Router<AppState> + Send>;

pub struct RwfwApp {
    modules: Vec<Box<dyn Module>>,
    config: AppConfig,
    app_web_root: Option<PathBuf>,
    template_embed: Option<crate::view::TemplateEmbed>,
    asset_embed: Option<crate::view::AssetEmbed>,
    fallback: Option<FallbackFn>,
    declared_routes: Vec<String>,
    resolver: Option<Arc<dyn crate::scope::resolver::ErasedResolver>>,
    services: std::collections::HashMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>,
    on_worker: Vec<WorkerHook>,
    schedules: Vec<ScheduleHook>,
    limits: Vec<LimitsHook>,
    channels: Vec<ChannelsHook>,
    mail_transports: std::collections::HashMap<String, Arc<dyn crate::mail::Transport>>,
    notification_channels: Vec<crate::notifications::channel::Registered>,
    hosts: Vec<(String, Router<AppState>)>,
    app_hosts: Vec<String>,
    resources: Vec<crate::authz::Registration>,
    token_kinds: Vec<crate::api_tokens::Kind>,
    locale_resolver: crate::i18n::LocaleResolver,
    locale_embed: Option<crate::view::TemplateEmbed>,
}

type ScheduleHook = Box<dyn FnOnce(&mut crate::schedule::Schedule) + Send>;
type LimitsHook = Box<dyn FnOnce(&mut crate::limits::Limits) + Send>;
type ChannelsHook = Box<dyn FnOnce(&mut crate::streams::Channels) + Send>;

impl RwfwApp {
    pub fn new(config: AppConfig) -> Self {
        Self {
            modules: Vec::new(),
            config,
            app_web_root: None,
            template_embed: None,
            asset_embed: None,
            fallback: None,
            declared_routes: Vec::new(),
            resolver: None,
            services: std::collections::HashMap::new(),
            on_worker: Vec::new(),
            schedules: Vec::new(),
            limits: Vec::new(),
            channels: Vec::new(),
            mail_transports: std::collections::HashMap::new(),
            notification_channels: Vec::new(),
            hosts: Vec::new(),
            app_hosts: Vec::new(),
            resources: Vec::new(),
            token_kinds: Vec::new(),
            locale_resolver: crate::i18n::LocaleResolver::default(),
            locale_embed: None,
        }
    }

    /// A resource type and where its memberships are (`docs/AUTH.md`): the app's table, the
    /// root's for a child type, or the framework's. The boot checks the declaration against the
    /// database.
    pub fn resource<P: crate::authz::Policy>(
        mut self,
        memberships: impl Into<crate::authz::Memberships>,
    ) -> Self {
        self.resources
            .push(crate::authz::Registration::of::<P>(memberships.into()));
        self
    }

    /// A type that takes API tokens in an app with rules of its own (`docs/API_TOKENS.md`). A type
    /// of [`resource`](Self::resource) needs none: its
    /// [`Policy::token_passes`](crate::authz::Policy::token_passes) says what a token does.
    pub fn api_tokens(mut self, kind: crate::api_tokens::Kind) -> Self {
        self.token_kinds.push(kind);
        self
    }

    /// How a request chooses its locale (`docs/I18N.md`). Without it, every request has
    /// `app.locale`.
    pub fn locale(mut self, resolver: crate::i18n::LocaleResolver) -> Self {
        self.locale_resolver = resolver;
        self
    }

    /// The app's catalogs compiled into the binary (`web/locales/<locale>.yaml`), keyed by the
    /// file name: the packaged fallback when `web/locales` is not on disk, as
    /// [`template_embed`](Self::template_embed) is for the templates.
    pub fn locale_embed(mut self, embed: crate::view::TemplateEmbed) -> Self {
        self.locale_embed = Some(embed);
        self
    }

    /// A channel of the app for its notifications (`docs/NOTIFICATIONS.md`): push, the team's
    /// Slack. A notification goes to it with `Via::to::<C>()` and `impl To<C>`. Outside
    /// production and the tests, the boot asks for `notifications.deliver: true`.
    pub fn notification_channel<C: crate::notifications::Channel>(mut self, channel: C) -> Self {
        self.notification_channels
            .push(crate::notifications::channel::Registered::of(channel));
        self
    }

    /// Declare channels that belong to no module, or depend on the config (docs/STREAMS.md).
    /// May be called more than once.
    ///
    /// ```ignore
    /// RwfwApp::new(config).channels(|c| {
    ///     c.channel("admin.dashboard", rules::can("admin.view"));
    /// })
    /// ```
    pub fn channels(
        mut self,
        declare: impl FnOnce(&mut crate::streams::Channels) + Send + 'static,
    ) -> Self {
        self.channels.push(Box::new(declare));
        self
    }

    /// A mail transport of the app's own, named in `mail.transports` with `driver: app`
    /// (docs/MAIL.md): `.mail_transport("stalwart", Arc::new(StalwartJmap::new(..)))`.
    pub fn mail_transport(
        mut self,
        name: impl Into<String>,
        transport: Arc<dyn crate::mail::Transport>,
    ) -> Self {
        self.mail_transports.insert(name.into(), transport);
        self
    }

    /// Declare rate limits and outbound budgets that depend on the config or belong to no
    /// module (docs/LIMITS.md). May be called more than once.
    ///
    /// ```ignore
    /// RwfwApp::new(config).limits(|l| {
    ///     l.rate("api.search.ip", 60, 1.minutes());
    /// })
    /// ```
    pub fn limits(
        mut self,
        declare: impl FnOnce(&mut crate::limits::Limits) + Send + 'static,
    ) -> Self {
        self.limits.push(Box::new(declare));
        self
    }

    /// Declare schedules that depend on the config or belong to no module: the worker fires
    /// them (docs/SCHEDULE.md). May be called more than once.
    ///
    /// ```ignore
    /// RwfwApp::new(config).schedule(|s| {
    ///     s.job(PruneSessions).every(1.hours());
    /// })
    /// ```
    pub fn schedule(
        mut self,
        declare: impl FnOnce(&mut crate::schedule::Schedule) + Send + 'static,
    ) -> Self {
        self.schedules.push(Box::new(declare));
        self
    }

    /// Run `hook` once when this process's worker starts (roles `worker` and `all`, and the
    /// harness's `start_worker()`), in a task of its own: the claim does not wait for it, and an
    /// error goes to the log. Periodic work goes in a schedule (`RwfwApp::schedule`).
    pub fn on_worker<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(AppState) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        self.on_worker
            .push(Arc::new(move |state: AppState| Box::pin(hook(state))));
        self
    }

    /// Serve another host from this process with a router of its own, without the app's
    /// layers: no session, CSRF, flash, security headers, `/health` or framework routes. The
    /// router gets the app's state and the infrastructure every request of the app runs in:
    /// `app.locale` as the current locale, the `ClientIp` and the app's clock (the `TestApp`'s,
    /// with `travel`, in a test). It shares the server and its graceful shutdown; the app adds
    /// its own tower layers to it.
    ///
    /// `pattern` is a host (`files.example.com`) or `*.` and a domain (`*.example.com`), which
    /// matches any subdomain at any depth, not the apex. The `Host` header decides (the URI's
    /// host on HTTP/2), lower-cased and without the port; `X-Forwarded-Host` is not read. The
    /// first pattern that matches wins; a request that matches none goes to the app, unless the
    /// app declares its hosts with [`app_host`](Self::app_host). A bad or repeated pattern fails
    /// `build_app`. See `docs/ARCHITECTURE.md`.
    pub fn host(mut self, pattern: &str, router: Router<AppState>) -> Self {
        self.hosts.push((pattern.to_string(), router));
        self
    }

    /// Declare a host of the app itself, with the format of [`host`](Self::host)'s pattern; it
    /// can be called many times. With at least one `app_host`, a request whose host matches
    /// neither an `app_host` nor a `host(..)` is answered `421 Misdirected Request` with a short
    /// text body and none of the app's layers, so a bare domain that points at the server does
    /// not serve the app. Three kinds of request still go to the app: an IP literal (the
    /// platform's health checks use the pod's IP), `localhost`, and a request with no host.
    /// Without any `app_host`, a request that matches no `host(..)` goes to the app. A pattern
    /// given twice, here or with `host(..)`, fails `build_app`.
    pub fn app_host(mut self, pattern: &str) -> Self {
        self.app_hosts.push(pattern.to_string());
        self
    }

    /// Give the app a service its handlers and jobs get with `state.get::<T>()` and
    /// `ctx.get::<T>()`: a mail backend, a payments client. The last `provide` of a type wins.
    /// A test swaps it before the boot with `TestApp::builder().provide(..)`.
    pub fn provide<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.services
            .insert(std::any::TypeId::of::<T>(), Arc::new(value));
        self
    }

    /// Where the tenant of a request comes from: `scope::from_path::<Uuid>("vault_id")
    /// .check(is_member)`, `scope::from_header(..)`, `scope::from_user(..)` or a
    /// [`ScopeResolver`](crate::scope::ScopeResolver) of the app's own. Without one, a request's
    /// scope has the signed-in user alone. See [`crate::scope`] and `docs/TENANCY.md`.
    pub fn scope(mut self, resolver: impl crate::scope::ScopeResolver) -> Self {
        self.resolver = Some(crate::scope::Scoping::resolver_of(resolver));
        self
    }

    /// Put a route the app mounts itself, after [`build`](Self::build), in the route table, so
    /// `route()` and `route!` can link to it: `.declare_route("/install.sh")`. It mounts nothing.
    /// Routes inside the app (modules, `.route(declare(..), ..)` in a module, the framework's own)
    /// are in the table already.
    pub fn declare_route(mut self, path: impl Into<String>) -> Self {
        self.declared_routes.push(path.into());
        self
    }

    /// The handler for a path no route matches: the app's 404 page. It runs
    /// inside the app, so it gets the CSRF token, the shared props and the
    /// security headers like any page. Use this rather than `.fallback(..)` on
    /// the router [`build`](Self::build) returns: that router already has the app
    /// as its fallback, and a `.fallback(..)` on it replaces the whole app.
    pub fn fallback<H, T>(mut self, handler: H) -> Self
    where
        H: axum::handler::Handler<T, AppState>,
        T: 'static,
    {
        self.fallback = Some(Box::new(move |router: Router<AppState>| {
            router.fallback(handler)
        }));
        self
    }

    /// Provide the embedded, canonical-keyed template baseline (from the app
    /// crate's `rust-embed`). Used as the fallback source in a packaged binary.
    pub fn template_embed(mut self, embed: crate::view::TemplateEmbed) -> Self {
        self.template_embed = Some(embed);
        self
    }

    /// Provide embedded static assets (vendor + assets); packaged fallback when
    /// the on-disk web root is absent.
    pub fn asset_embed(mut self, embed: crate::view::AssetEmbed) -> Self {
        self.asset_embed = Some(embed);
        self
    }

    /// Set the app-level web root (containing `templates/`, `vendor/`, `assets/`).
    /// Callers pass an absolute path (e.g. via `CARGO_MANIFEST_DIR`) so template
    /// resolution is independent of the process working directory.
    pub fn web_root(mut self, path: impl Into<PathBuf>) -> Self {
        self.app_web_root = Some(path.into());
        self
    }

    pub fn module(mut self, module: Box<dyn Module>) -> Self {
        self.modules.push(module);
        self
    }

    /// Build the app's router. With jobs registered and a role other than `web`, it refuses
    /// outside the test harness: nothing could run the jobs once the state is gone. A `main`
    /// uses [`build_app`](Self::build_app) and `rwfw_core::process`.
    pub async fn build(self) -> anyhow::Result<Router> {
        self.build_app().await?.into_router()
    }

    /// Build the app: its router and its state, for `rwfw_core::process::serve` or for a
    /// `main` that starts the worker itself (`jobs::Worker::start(state)`).
    pub async fn build_app(mut self) -> anyhow::Result<App> {
        let hosts = std::mem::take(&mut self.hosts)
            .into_iter()
            .map(|(pattern, router)| Ok((HostPattern::parse(&pattern)?, router)))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let app_hosts = std::mem::take(&mut self.app_hosts)
            .iter()
            .map(|pattern| HostPattern::parse(pattern))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut seen = std::collections::BTreeSet::new();
        let sources = hosts
            .iter()
            .map(|(pattern, _)| pattern)
            .chain(app_hosts.iter());
        for pattern in sources {
            if !seen.insert(pattern.source.clone()) {
                anyhow::bail!("host pattern `{}` is given twice", pattern.source);
            }
        }
        // Each module checks its section first: the `when` of its mails and jobs reads it.
        for module in &self.modules {
            let name = module.name();
            module
                .check(&self.config)
                .map_err(|error| anyhow::anyhow!("module `{name}`: {error:#}"))?;
            let mut seen = std::collections::BTreeSet::new();
            for command in module.commands() {
                if !crate::module::valid_command_name(command.name) {
                    anyhow::bail!(
                        "module `{name}`: command name `{}` is not valid: use lower-case letters, \
                         digits and `-`, 1 to 64 bytes",
                        command.name
                    );
                }
                if !seen.insert(command.name) {
                    anyhow::bail!(
                        "module `{name}`: command `{}` is declared twice",
                        command.name
                    );
                }
            }
        }
        // What the modules built from the config; the app's own `provide` wins.
        for (type_id, value) in crate::module::ModuleServices::of(&self.modules, &self.config)?.map
        {
            self.services.entry(type_id).or_insert(value);
        }
        // The mode of the email confirmation changes the `CurrentUser`; mod-auth makes the pages.
        let email_confirmation = self.config.email_confirmation()?;
        if email_confirmation != crate::auth::EmailConfirmation::Off
            && !self.modules.iter().any(|module| module.name() == "auth")
        {
            anyhow::bail!(
                "auth.email_confirmation is {}, and the app has no module `auth` to confirm the \
                 emails: register mod-auth or set it to off",
                email_confirmation.as_str()
            );
        }
        let second_factor = self.config.second_factor()?;
        if second_factor.enabled() && !self.modules.iter().any(|module| module.name() == "auth") {
            anyhow::bail!(
                "auth.second_factor.enabled is true, and the app has no module `auth` to ask for \
                 the codes: register mod-auth or set it to false"
            );
        }
        // As the login: the runtime role and its grants. Then the app's pools act as the role,
        // and the boot refuses what would switch the policies off for them.
        crate::scope::role::prepare(&self.config).await?;
        let role = self.config.role()?;
        // The locale: `app.locale` is a tag, checked before anything connects.
        let app_locale = self.config.locale()?;
        let i18n_strict = self.config.i18n_strict();
        // Mail: the transports and the app's URL, checked before anything connects.
        let mailables = crate::mail::job::registered(&self.config);
        let mail_config = crate::mail::boot::setup(&self.config, &mailables, role)?;
        let app_url = crate::mail::boot::app_url(&self.config, !mailables.is_empty())?;
        let db = crate::db::connect_runtime(&self.config).await?;
        crate::scope::check::check(&db).await?;
        crate::auth::check_columns(&db).await?;
        // The resource types of `resource`, checked against the database (`docs/AUTH.md`).
        let mut authz = crate::authz::Registry::new(std::mem::take(&mut self.resources));
        crate::authz::boot::check(&db, &mut authz).await?;
        // The API tokens, and what they are of.
        let api_tokens = crate::api_tokens::boot::check(
            &db,
            self.config.api_tokens()?,
            std::mem::take(&mut self.token_kinds),
            &authz,
        )
        .await?;
        // The panel of the queues asks who is looking.
        let queues_panel = self.config.jobs()?.panel;
        if queues_panel {
            crate::jobs::panel::check(&db, &self.modules).await?;
        }
        // A worker answers no request, so it has no pool for the requests' transactions.
        let scope_pool = match db.get_database_backend() {
            sea_orm::DatabaseBackend::Postgres if role.serves_http() => {
                let database = self.config.database()?;
                let size = database.scope_connections.or(database.max_connections);
                Some(crate::db::connect_runtime_with(&self.config, size).await?)
            }
            _ => None,
        };
        let scoping = Arc::new(crate::scope::Scoping::new(
            self.resolver.clone(),
            scope_pool,
        ));
        let tracer = crate::trace::Tracer::start(&self.config, db.get_database_backend())?;
        // The bus, on the app's pool: the boot refuses a `bus:` section that would not work.
        let bus = crate::bus::Bus::start(&self.config, &db).await?;
        // The app's features, read before anything asks for one.
        let features = crate::features::Features::start(db.clone(), bus.clone()).await?;
        let jobs_config = self.config.jobs()?;
        let registry = Arc::new(crate::jobs::registry::Registry::load(&self.config)?);
        // The schedules of the modules and of the app, checked before anything runs.
        let schedule_config = self.config.schedule()?;
        let mut schedule = crate::schedule::Schedule::new();
        for module in &self.modules {
            module.schedule(&mut schedule);
        }
        for declare in std::mem::take(&mut self.schedules) {
            declare(&mut schedule);
        }
        // From the config, on every backend: an app that tests on SQLite and runs on Postgres
        // with row-level security sees the refusal in its tests.
        let row_security = self
            .config
            .database()?
            .runtime_role
            .is_some_and(|role| !role.trim().is_empty());
        let declarations = crate::schedule::check(
            schedule,
            &registry,
            &jobs_config,
            &schedule_config,
            row_security,
            chrono::Utc::now(),
        )?;
        let jobs = crate::jobs::Jobs::new(
            db.clone(),
            bus.clone(),
            crate::clock::Clock::current(),
            jobs_config,
            registry,
        );
        jobs.set_schedules(declarations);

        // The rate limits of the modules and of the app, checked like the schedules.
        let limits_config = self.config.limits()?;
        let client_ip = Arc::new(crate::client_ip::ClientIpSettings::new(
            self.config.trusted_proxies()?.as_deref(),
            limits_config.ipv6_prefix,
        )?);
        let mut limits = crate::limits::Limits::new();
        for module in &self.modules {
            limits.module = module.name().to_string();
            module.limits(&mut limits);
        }
        limits.module = "app".to_string();
        for declare in std::mem::take(&mut self.limits) {
            declare(&mut limits);
        }
        if let Some(mail) = &mail_config {
            crate::mail::boot::declare_budgets(&mut limits, mail);
        }
        api_tokens.declare_limits(&mut limits);
        // `security.rate_limit` left in 0.1.0-alpha.23: on, it would stop protecting
        // `/auth/*` without a word, so the boot stops; off, a warning.
        match self.config.removed_rate_limit() {
            Some(true) => anyhow::bail!(
                "security.rate_limit was removed in 0.1.0-alpha.23: mod-auth limits sign-in by \
                 itself (auth.login.*), and other routes declare a limit (rwfw docs limits); \
                 remove the section"
            ),
            Some(false) => tracing::warn!(
                "security.rate_limit was removed in 0.1.0-alpha.23 and does nothing: remove the \
                 section"
            ),
            None => {}
        }
        crate::limits::check_all(&limits, &limits_config)?;

        // The channels of the modules and of the app (docs/STREAMS.md), checked with every
        // problem in one message, and the key their tokens are signed with.
        let streams_config = self.config.streams()?;
        let mut channels = crate::streams::Channels::new();
        for module in &self.modules {
            channels.module = module.name().to_string();
            module.channels(&mut channels);
        }
        channels.module = "app".to_string();
        for declare in std::mem::take(&mut self.channels) {
            declare(&mut channels);
        }
        // The bell's channel, only with a notification in the bell (docs/NOTIFICATIONS.md).
        if crate::notifications::any_database(&self.config) {
            channels.framework_channel(
                crate::notifications::BELL_CHANNEL,
                crate::notifications::bell::owner,
            );
        }
        let channel_table = crate::streams::channels::ChannelTable::build(channels)?;
        let streams_key = crate::streams::resolve_key(&self.config, &channel_table, role)?;
        if !channel_table.is_empty()
            && role != crate::config::Role::All
            && db.get_database_backend() == sea_orm::DatabaseBackend::Sqlite
        {
            tracing::warn!(
                target: "rwfw::streams",
                "the app declares channels on SQLite with role {role}: the bus lives in one \
                 process, so what a worker in another process publishes never reaches the \
                 pages; run the worker in the same process (role all)"
            );
        }
        let streams = crate::streams::Streams::new(
            channel_table,
            streams_key,
            streams_config,
            crate::clock::Clock::current(),
            self.config.is_test_harness(),
        );
        let rates = crate::limits::check(std::mem::take(&mut limits.rates), &limits_config, false)?;
        let budgets = crate::budget::check(
            std::mem::take(&mut limits.budgets),
            &limits_config,
            schedule_config.timezone.as_deref(),
        )?;
        let secret_key = self.config.secret_key();
        if secret_key.is_none()
            && !self.config.is_development()
            && !self.config.is_test()
            && let Some(rate) = rates.iter().find(|rate| rate.sensitive && rate.enabled)
        {
            tracing::warn!(
                target: "rwfw::limits",
                "rate limit `{}` is sensitive but secret_key is not set: its keys are plain \
                 SHA-256, which a list of emails reverses; set RWFW_SECRET_KEY",
                rate.name
            );
        }
        let database = self.config.database()?;
        let service_db = crate::services::service_pool(
            &db,
            database.service_connections,
            database.statement_timeout_ms,
        );
        let cache = crate::cache::Cache::new(
            &self.config.cache()?,
            &service_db,
            crate::clock::Clock::current(),
        );
        let limiter = crate::limits::Limiter::new(
            rates,
            &limits_config,
            &service_db,
            crate::clock::Clock::current(),
            secret_key.as_deref(),
        );
        let budgets =
            crate::budget::Budgets::new(budgets, &service_db, crate::clock::Clock::current());
        // The disks of `storage:`, with the checks of the local folders and their identity.
        let storage =
            crate::storage::boot::setup(&self.config, &service_db, crate::clock::Clock::current())
                .await?;

        // A binary served before its `migrate` says so, with what is missing; the tables of each
        // feature then answer as their guides say (the flash is lost, a form's errors answer
        // 422 JSON, the limits and the cache fall back, a job cannot wait).
        match crate::migration::pending_core(&db).await {
            Ok(pending) if !pending.is_empty() => tracing::error!(
                "core migrations pending ({}): run `migrate` before serving this version",
                pending.join(", ")
            ),
            Ok(_) => {}
            Err(error) => tracing::warn!("could not read the migrations' ledger: {error}"),
        }
        // `.presence` answers 500 while the table is missing.
        streams.presence().probe(&db).await;
        // The notifications: `send_in` refuses while their tables are missing.
        let notifications_config = self.config.notifications()?;
        let notification_channels = crate::notifications::channel::Channels::build(
            std::mem::take(&mut self.notification_channels),
            &self.config,
            &notifications_config,
        )?;
        let notify = crate::notifications::Notifications::new(
            notifications_config,
            &self.config,
            notification_channels,
            jobs.clone(),
            bus.clone(),
            db.clone(),
            under_test(),
        );
        if notify.is_used() {
            notify.probe().await;
            if notify.is_missing() {
                tracing::error!(
                    "the rwfw_notifications table is missing: run the app's migrate command"
                );
            } else {
                crate::notifications::maintain::warn_orphans(&notify).await;
            }
        }
        let mut security = self.config.security()?;
        // The direct upload's buckets join the CSP's `connect-src`, read from the config the
        // harness does not swap (`storage::csp`).
        if let Some(csp) = &security.content_security_policy
            && let Ok(Some(storage)) = self.config.storage()
        {
            let origins = crate::storage::csp::upload_origins(&storage);
            security.content_security_policy =
                Some(crate::storage::csp::with_connect_origins(csp, &origins));
        }
        let reactive_secret_key = self
            .config
            .reactive_secret_key(crate::reactive::has_registered_components())?;

        let mut modules_nav = Vec::new();
        let mut template_roots: Vec<TemplateRoot> = Vec::new();
        let mut module_templates: Vec<crate::view::ModuleTemplates> = Vec::new();
        let mut module_catalogs: Vec<crate::i18n::ModuleSource> = Vec::new();
        let mut watch_roots: Vec<PathBuf> = Vec::new();
        let mut api_prefixes: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut router = Router::new();
        let mut routes = crate::routes::RouteTable::new();

        // App-level templates are registered before module templates so a product
        // can override framework/module defaults while still using their routes.
        if let Some(app_web) = &self.app_web_root {
            template_roots.push(TemplateRoot::app(app_web.join("templates")));
            watch_roots.push(app_web.clone());
        }

        for module in &self.modules {
            let name = module.name().to_string();
            let prefix = format!("/{}", name);

            // Register this module's template root (namespaced by module name).
            if let Some(web) = module.web_root() {
                template_roots.push(TemplateRoot::module(&name, web.join("templates")));
                watch_roots.push(web);
            }
            let locales = module.locales();
            let locales_dir = module
                .web_root()
                .map(|web| web.join("locales"))
                .filter(|dir| dir.is_dir());
            if !locales.is_empty() || locales_dir.is_some() {
                module_catalogs.push(crate::i18n::ModuleSource {
                    name: name.clone(),
                    disk: locales_dir,
                    embedded: locales,
                });
            }
            let embedded = module.templates();
            if !embedded.is_empty() {
                module_templates.push(crate::view::ModuleTemplates::new(&name, embedded));
            }

            tracing::info!(module = %name, prefix = %prefix, "Mounting module");

            // Mount module routes under prefix. What they `declare` (every file route, and
            // the hand-written ones that opt in) goes in the route table.
            let (module_routes, declared) = crate::routes::collect(|| module.routes());
            for path in &declared {
                routes
                    .insert_under(&prefix, path)
                    .map_err(|error| anyhow::anyhow!("module `{name}`: route {error}"))?;
            }
            router = router.nest(&prefix, module_routes);

            // Mount API routes if any (default `/api/<name>`).
            let (api_routes, api_declared) = crate::routes::collect(|| module.api_routes());
            if let Some(api_routes) = api_routes {
                let api_prefix = module.api_prefix();
                crate::module::validate_api_prefix(&name, &api_prefix)?;
                if let Some(other) = api_prefixes.insert(api_prefix.clone(), name.clone()) {
                    anyhow::bail!(
                        "modules `{other}` and `{name}` both mount their API at `{api_prefix}`"
                    );
                }
                for path in &api_declared {
                    routes
                        .insert_under(&api_prefix, path)
                        .map_err(|error| anyhow::anyhow!("module `{name}`: API route {error}"))?;
                }
                router = router.nest(&api_prefix, api_routes);
            }

            // Collect nav items
            let nav = module.nav_items();
            if !nav.is_empty() {
                modules_nav.push(ModuleNav {
                    name: name.clone(),
                    nav_items: nav,
                });
            }
        }

        // The framework's own routes (health, assets, dev tools).
        let (framework_routes, framework_paths) = crate::routes::collect(framework_routes);
        for path in &framework_paths {
            routes.insert(path).map_err(anyhow::Error::msg)?;
        }
        router = router.merge(framework_routes);
        // The route of the local disks, only with the `storage:` section.
        if storage.is_configured() {
            let (storage_routes, storage_paths) =
                crate::routes::collect(crate::storage::serve::routes);
            for path in &storage_paths {
                routes.insert(path).map_err(anyhow::Error::msg)?;
            }
            router = router.merge(storage_routes);
        }

        // The panel of the queues, only with `jobs.panel`.
        if queues_panel {
            let (panel_routes, panel_paths) = crate::routes::collect(crate::jobs::panel::routes);
            for path in &panel_paths {
                if routes.contains(path) {
                    anyhow::bail!(
                        "jobs.panel is on and the app has a route `{path}`: turn the panel off, or \
                         move the route"
                    );
                }
                routes.insert(path).map_err(anyhow::Error::msg)?;
            }
            router = router.merge(panel_routes);
        }

        for path in &self.declared_routes {
            routes
                .insert(path)
                .map_err(|error| anyhow::anyhow!("RwfwApp::declare_route: {error}"))?;
        }

        let overlay_root = crate::view::exe_overlay_root();
        let layers = crate::view::Layers::new(
            overlay_root.clone(),
            template_roots,
            self.template_embed.clone(),
        )
        .with_modules(module_templates);

        let assets = Arc::new(crate::assets::AssetStore::new(
            overlay_root.clone(),
            self.app_web_root.clone(),
            self.asset_embed.clone(),
        ));

        // The message catalogs, before the checks that read them: the framework's, the modules'
        // and the app's, of the disk, the overlay and the embed (`docs/I18N.md`). A file that
        // does not parse, or a module's key outside its own prefix, stops the boot.
        let catalog = crate::i18n::Catalog::load(
            crate::i18n::Sources {
                overlay: overlay_root.as_ref().map(|root| root.join("locales")),
                app: self.app_web_root.as_ref().map(|web| web.join("locales")),
                app_embed: self.locale_embed.clone(),
                modules: module_catalogs,
                framework: crate::i18n::framework_files(),
            },
            crate::i18n::Policy {
                mode: crate::i18n::mode_of(&self.config),
                strict: i18n_strict,
                default: app_locale.clone(),
            },
        )?;
        if !catalog.has_catalog(&app_locale) && app_locale != "en" {
            tracing::warn!(
                target: "rwfw::i18n",
                locale = %app_locale,
                "app.locale has no catalog in any layer: the texts come in English"
            );
        }

        // Every `route!` in the binary and every `route('…')` with a literal path in the
        // templates must name a route, and every `asset('…')` with a literal path a file: a
        // broken link stops the boot, not the user.
        let templates = crate::view::template_sources(&layers);
        crate::routes::check(&routes, &templates, crate::routes::route_uses())?;
        // The same for every `t('…')` with a literal key and every `i18n::key!`: in a catalog of
        // `app.locale`'s chain, with the arguments its text asks for.
        crate::i18n::check(&catalog, &app_locale, &templates, crate::i18n::key_uses())?;
        tracing::debug!(routes = routes.len(), "Route table checked");
        crate::assets::check(&assets, &templates)?;
        crate::streams::template::check(
            streams.table(),
            &templates,
            crate::streams::channel_uses(),
        )?;
        crate::events::check()?;
        // A layout with `importmap()` needs the lock to read and every JS file it names.
        let uses_import_map = templates
            .iter()
            .any(|template| crate::routes::calls_function(&template.source, "importmap"));
        if uses_import_map {
            crate::assets::importmap::check(&assets)?;
        }
        let view = ViewRenderer::layered_for_app(layers, Arc::new(routes), assets.clone());
        view.set_app_url(app_url.clone());
        view.set_streams(streams.clone());
        view.set_catalog(catalog.clone());
        view.set_features(features.clone());
        let i18n = Arc::new(crate::i18n::I18n::new(
            catalog,
            &app_locale,
            std::mem::take(&mut self.locale_resolver),
        ));
        notify.set_i18n(i18n.clone());
        crate::mail::boot::check_templates(&view, &mailables)?;
        let mail = match mail_config {
            Some(config) => {
                let transports = crate::mail::transport::Transports::build(
                    &config,
                    &self.mail_transports,
                    self.config.is_development_declared(),
                )?;
                let table_seen = crate::mail::boot::check_table(&db, &mailables).await;
                crate::mail::Mail::new(crate::mail::send::Inner {
                    config,
                    transports,
                    jobs: jobs.clone(),
                    db: db.clone(),
                    app_title: self.config.app_title(),
                    app_url,
                    table_seen: std::sync::atomic::AtomicBool::new(table_seen),
                    i18n: i18n.clone(),
                })
            }
            None => crate::mail::Mail::default(),
        }
        .with_off(crate::mail::job::off_names(&self.config));

        let shared_data = Arc::new(SharedData::default());
        let (dev_reload, _dev_rx) = tokio::sync::broadcast::channel::<String>(16);

        // The harness's fakes replace the app's services, before the router copies the state.
        for fake in test_fakes() {
            if !self.services.contains_key(&fake.type_id) {
                anyhow::bail!(
                    "the app never provided `{}`; provide the type the app gets, such as \
                     Arc<dyn MailBackend>",
                    fake.type_name
                );
            }
            self.services.insert(fake.type_id, fake.value);
        }
        let state = AppState {
            config: Arc::new(self.config),
            db,
            shared_data,
            view,
            bus,
            jobs,
            dev_reload,
            overlay_root,
            app_web_root: self.app_web_root.clone(),
            asset_embed: self.asset_embed.clone(),
            assets,
            reactive_secret_key,
            clock: crate::clock::Clock::current(),
            modules_nav: Arc::new(modules_nav),
            scoping,
            services: Arc::new(self.services),
            role,
            email_confirmation,
            second_factor,
            on_worker: Arc::new(self.on_worker),
            cache,
            limits: limiter,
            budgets,
            client_ip,
            mail,
            streams,
            notify,
            storage,
            events: crate::events::Recorder::new(under_test()),
            authz: Arc::new(authz),
            api_tokens: Arc::new(api_tokens),
            i18n,
            features,
            tracer: Arc::new(tracer),
        };

        // Dev-only: watch the app + module `web/` dirs and push reload signals to
        // connected browsers over the `/__rwfw/livereload` SSE stream.
        if state.config.is_development() {
            crate::dev_reload::spawn_watcher(watch_roots, state.dev_reload.clone());
        }

        if let Some(fallback) = self.fallback {
            router = fallback(router);
        }

        // Innermost: the request's transaction ends when the handler is done, before shared
        // props store the flash and the errors of the next page.
        router = router.layer(middleware::from_fn(crate::scope::scope_middleware));
        // The locale's second phase: the user is known by now, so `for_user` can choose, and the
        // `locale` prop comes from the extension (`docs/I18N.md`).
        router = router.layer(middleware::from_fn_with_state(
            state.clone(),
            crate::i18n::second_phase,
        ));
        router = router.layer(middleware::from_fn_with_state(
            state.clone(),
            crate::view::shared::shared_props_middleware,
        ));
        // Live validation: the body of a precognitive request goes to `#[input]` alone. Inside
        // CSRF, which reads the `_csrf` field of the real body first; outside shared props,
        // which then see the request as it reaches the routes.
        router = router.layer(middleware::from_fn(
            crate::precognition::precognition_middleware,
        ));
        // CSRF runs outermost: it issues the token (cookie + request extension)
        // before shared props read it, and verifies double-submit on form posts. The reader
        // of a multipart body's `_csrf` waits `storage.read_idle_secs` for each piece.
        let idle = state
            .storage
            .config()
            .map_or(30, |config| config.read_idle_secs);
        router = router.layer(middleware::from_fn_with_state(
            crate::csrf::CsrfIdle(std::time::Duration::from_secs(idle.max(1))),
            crate::csrf::csrf_with_config,
        ));
        // The locale's first phase, outside the CSRF check, so even its 403 knows the locale.
        router = router.layer(middleware::from_fn_with_state(
            state.clone(),
            crate::i18n::first_phase,
        ));

        // Security response headers (opt-out via `security.headers_enabled`).
        // Outermost, so every response gets them, including early rejections.
        if security.headers_enabled && security.csp_allows_inline_scripts() {
            tracing::warn!(
                "security.content_security_policy lets inline <script> run, so it does not \
                 stop injected scripts. Layouts generated since rwfw 0.1.0-alpha.7 load \
                 every script from a file; once yours does, set content_security_policy \
                 to a script-src without 'unsafe-inline' (see \
                 rwfw_core::config::STRICT_CONTENT_SECURITY_POLICY). A later release \
                 makes that the default."
            );
        }
        // The import map is an inline script: an HTML page with it gets the map's hash in its
        // `script-src`, inside the security headers, which then leave that header alone.
        if security.headers_enabled
            && let Some(csp) = &security.content_security_policy
            && axum::http::HeaderValue::from_str(csp).is_ok()
            && crate::assets::csp_with_source(csp, "'sha256-'").is_some()
        {
            router = crate::assets::importmap::csp_layer(
                router,
                state.assets.clone(),
                csp.clone(),
                uses_import_map,
            );
        }
        router = crate::security::apply_security_headers(router, &security);
        // Outermost: every layer above and the handler read the app's clock.
        router = router.layer(middleware::from_fn_with_state(
            state.clock.clone(),
            crate::clock::clock_middleware,
        ));
        // How `verify_authorized` answers a route that forgot to check, for the module's own
        // router, which has no state (R33).
        router = router.layer(axum::Extension(crate::authz::VerifyMode::of(&state.config)));
        // The app, for the layer of the guests' routes, whose router has no state either (R34).
        let guests = state.config.guests()?;
        if guests {
            router = router.layer(axum::Extension(crate::authz::guests::Door(state.clone())));
        }
        // The app, for the layer of the tokens' routes, and what a program gets of the login page.
        // The door itself goes around everything when the router leaves the `App`.
        if state.api_tokens.is_on() {
            router = router.layer(middleware::from_fn_with_state(
                (state.clone(), Arc::default()),
                crate::api_tokens::door::inside,
            ));
        }
        // The client's address and the limits, for the extractors and `limits::layer`, in a
        // module's `route_layer` too, whose router has no state.
        router = router.layer(axum::Extension(state.limits.clone())).layer(
            middleware::from_fn_with_state(state.client_ip.clone(), crate::client_ip::middleware),
        );
        // The route's pattern, for the record of the request (R32): outside every layer that may
        // answer by itself, such as CSRF's 403.
        router = router.layer(middleware::from_fn(crate::trace::note_route));

        // The modules' own start, with the state ready.
        for module in &self.modules {
            module
                .boot(&state)
                .await
                .map_err(|error| anyhow::anyhow!("module `{}`: boot: {error:#}", module.name()))?;
        }

        let router = router.with_state(state.clone());
        crate::jobs::watch::spawn(&state);
        offer_to_test(&state);

        // `_method` picks the handler, so it runs before routing, outside the
        // layers above: the returned router has the app as its fallback.
        let router = crate::method_override::around(router);
        // The routers of other hosts go in front of the app's when the router leaves the `App`,
        // so what `map_router` adds stays on the app's hosts.
        let hosts = if hosts.is_empty() && app_hosts.is_empty() {
            None
        } else {
            let hosts = hosts
                .into_iter()
                .map(|(pattern, router)| {
                    // The infrastructure of every request, as the app's router has it: how
                    // `verify_authorized` answers, the locale (`app.locale`), the client's address,
                    // and outermost the app's clock.
                    let mut router = router.with_state(state.clone());
                    if guests {
                        router = router
                            .layer(axum::Extension(crate::authz::guests::Door(state.clone())));
                    }
                    if state.api_tokens.is_on() {
                        router = router.layer(axum::Extension(
                            crate::api_tokens::door::TokenDoor::OtherHost,
                        ));
                    }
                    let router = router
                        .layer(axum::Extension(crate::authz::VerifyMode::of(&state.config)))
                        .layer(middleware::from_fn_with_state(
                            state.clone(),
                            crate::i18n::host_phase,
                        ))
                        .layer(middleware::from_fn_with_state(
                            state.client_ip.clone(),
                            crate::client_ip::middleware,
                        ))
                        .layer(middleware::from_fn_with_state(
                            state.clock.clone(),
                            crate::clock::clock_middleware,
                        ))
                        .layer(middleware::from_fn(crate::trace::note_route));
                    (pattern, router)
                })
                .collect::<Vec<_>>();
            Some(Hosts {
                hosts: Arc::new(hosts),
                app_hosts: Arc::new(app_hosts),
            })
        };
        let error_pages = state
            .config
            .error_pages()
            .then(|| crate::view::error_pages::ErrorPages::new(&state, &security, uses_import_map));
        Ok(App {
            router,
            state,
            hosts,
            error_pages,
        })
    }
}

/// A host pattern of [`RwfwApp::host`]: an exact host, or `*.` and a domain.
struct HostPattern {
    source: String,
    /// The domain after `*.`, with the dot kept (`.example.com`), for a wildcard.
    suffix: Option<String>,
}

impl HostPattern {
    fn parse(pattern: &str) -> anyhow::Result<Self> {
        let (domain, wildcard) = match pattern.strip_prefix("*.") {
            Some(domain) => (domain, true),
            None => (pattern, false),
        };
        let valid = !domain.is_empty()
            && domain
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
            && domain.split('.').all(|label| !label.is_empty());
        if !valid {
            anyhow::bail!(
                "host pattern `{pattern}` is not a host name: use lower-case letters, digits, \
                 `-` and `.`, with an optional leading `*.`, and no scheme or port"
            );
        }
        Ok(Self {
            source: pattern.to_string(),
            suffix: wildcard.then(|| format!(".{domain}")),
        })
    }

    fn matches(&self, host: &str) -> bool {
        match &self.suffix {
            Some(suffix) => host.len() > suffix.len() && host.ends_with(suffix.as_str()),
            None => host == self.source,
        }
    }
}

/// The host of a request: the `Host` header, or the URI's authority (HTTP/2), lower-cased and
/// without the port. `X-Forwarded-Host` is not read: a client could set it.
fn request_host(request: &axum::extract::Request) -> Option<String> {
    // The authority of an absolute-form target wins over `Host` (RFC 9112, 3.2.2), and it is
    // where HTTP/2 puts `:authority`; an origin-form request names its host in `Host`.
    let raw = match request.uri().host() {
        Some(host) => host,
        None => request
            .headers()
            .get(axum::http::header::HOST)?
            .to_str()
            .ok()?,
    };
    let host = match raw.strip_prefix('[') {
        // An IPv6 literal: `[::1]:8080`.
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => raw.split(':').next().unwrap_or(raw),
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Whether the app serves a request whose host it did not declare: an IP literal, `localhost`.
fn always_the_app(host: &str) -> bool {
    host == "localhost" || host.parse::<std::net::IpAddr>().is_ok()
}

/// `app` with the host routers in front of it: the first pattern that matches the request's
/// host serves it, and none of the app's layers run. With `app_hosts`, a DNS host that matches
/// none of the two lists gets a 421.
fn by_host(app: Router, split: &Hosts) -> Router {
    use axum::response::IntoResponse as _;
    use tower::Layer as _;
    use tower::ServiceExt as _;
    let hosts = split.hosts.clone();
    let app_hosts = split.app_hosts.clone();
    let dispatch = middleware::from_fn(
        move |request: axum::extract::Request, next: middleware::Next| {
            let hosts = hosts.clone();
            let app_hosts = app_hosts.clone();
            async move {
                let host = request_host(&request);
                let chosen = host.as_deref().and_then(|host| {
                    hosts
                        .iter()
                        .find(|(pattern, _)| pattern.matches(host))
                        .map(|(_, router)| router.clone())
                });
                if chosen.is_none()
                    && !app_hosts.is_empty()
                    && let Some(host) = &host
                    && !always_the_app(host)
                    && !app_hosts.iter().any(|pattern| pattern.matches(host))
                {
                    return (
                        axum::http::StatusCode::MISDIRECTED_REQUEST,
                        "421 Misdirected Request: this host is not served here\n",
                    )
                        .into_response();
                }
                match chosen {
                    Some(router) => match router.oneshot(request).await {
                        Ok(response) => response,
                        Err(never) => match never {},
                    },
                    None => next.run(request).await,
                }
            }
        },
    );
    Router::new().fallback_service(dispatch.layer(app))
}

/// A built app: its router and its state. `rwfw_core::process::serve` takes it whole; a
/// `main` of its own takes it apart with [`into_parts`](Self::into_parts) and starts the
/// worker with the state.
pub struct App {
    /// The app's own router: what `map_router` changes.
    router: Router,
    state: AppState,
    /// The routers of [`RwfwApp::host`] and the patterns of [`RwfwApp::app_host`], put in front
    /// of `router` when it leaves the `App`.
    hosts: Option<Hosts>,
    /// The layer of the error pages, put around `router` when it leaves the `App`: none with
    /// `app.error_pages: false`.
    error_pages: Option<Arc<crate::view::error_pages::ErrorPages>>,
}

/// The host split of an [`App`], kept apart from its router until the router leaves it.
struct Hosts {
    hosts: Arc<Vec<(HostPattern, Router)>>,
    app_hosts: Arc<Vec<HostPattern>>,
}

impl App {
    /// Change the app's router, as `build_router` adds the `/` redirect. It changes only the
    /// app's hosts: the routers of [`RwfwApp::host`] stay in front of it, and get nothing of
    /// what this adds, routes or layers.
    pub fn map_router(mut self, map: impl FnOnce(Router) -> Router) -> Self {
        self.router = map(self.router);
        self
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// The router as it serves: the app's, with the routers of other hosts in front of it.
    pub fn router(&self) -> Router {
        self.assembled()
    }

    /// The router and the state. Whoever takes the state starts the worker
    /// (`jobs::Worker::start`) when the role runs jobs.
    pub fn into_parts(self) -> (Router, AppState) {
        (self.assembled(), self.state)
    }

    /// The router alone. With jobs registered and a role other than `web`, it refuses outside
    /// the test harness: without the state, no worker can start.
    pub fn into_router(self) -> anyhow::Result<Router> {
        refuse_without_worker(&self.state)?;
        Ok(self.assembled())
    }

    fn assembled(&self) -> Router {
        // The error pages go around what `map_router` left, inside the host split: the app's
        // own layers see the answers as they were, and the other hosts and the 421 get no page.
        let router = match &self.error_pages {
            Some(pages) => self.router.clone().layer(middleware::from_fn_with_state(
                pages.clone(),
                crate::view::error_pages::layer,
            )),
            None => self.router.clone(),
        };
        // The door of the API tokens is outside even what `map_router` added, which so never sees
        // a token's value, nor a cookie next to it.
        let router = if self.state.api_tokens.is_on() {
            router.layer(middleware::from_fn_with_state(
                self.state.clone(),
                crate::api_tokens::door::door,
            ))
        } else {
            router
        };
        let router = match &self.hosts {
            Some(split) => by_host(router, split),
            None => router,
        };
        // Outside everything: what the door and the error pages ask of the database counts too.
        router.layer(middleware::from_fn_with_state(
            self.state.tracer.clone(),
            crate::trace::layer,
        ))
    }
}

/// Jobs are registered, the role runs them, and the state is about to go: refuse.
pub(crate) fn refuse_without_worker(state: &AppState) -> anyhow::Result<()> {
    let registry = state.jobs.registry();
    let storage = state.storage.is_configured();
    if (registry.is_empty() && !storage)
        || !state.role().runs_jobs()
        || state.config.is_test_harness()
    {
        return Ok(());
    }
    if registry.is_empty() {
        anyhow::bail!(
            "the config has a storage: section, whose maintenance runs in the worker, but \
             nothing in this process starts it: main.rs starts the app without \
             rwfw_core::process::run (UPGRADING, 0.1.0-alpha.20). Set `role: web` if another \
             process runs the worker"
        );
    }
    anyhow::bail!(
        "jobs are registered ({}), but nothing in this process can run them: main.rs starts the \
         app without rwfw_core::process::run (UPGRADING, 0.1.0-alpha.20). Set `role: web` if \
         another process runs the jobs",
        registry.summary()
    )
}

/// A service the harness puts in place of the app's (`TestApp::builder().provide(..)`).
#[derive(Clone)]
pub(crate) struct Fake {
    pub(crate) type_id: std::any::TypeId,
    pub(crate) type_name: &'static str,
    pub(crate) value: Arc<dyn std::any::Any + Send + Sync>,
}

/// The harness's side of a build: the fakes it gives, and the state the build leaves.
#[derive(Default)]
pub(crate) struct TestSlot {
    fakes: Vec<Fake>,
    state: Option<AppState>,
}

tokio::task_local! {
    static TEST_SLOT: Arc<std::sync::Mutex<TestSlot>>;
}

/// The fakes of the harness building this app, if one is.
fn test_fakes() -> Vec<Fake> {
    TEST_SLOT
        .try_with(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).fakes.clone())
        .unwrap_or_default()
}

/// Whether a test harness is building this app.
pub(crate) fn under_test() -> bool {
    TEST_SLOT.try_with(|_| ()).is_ok()
}

/// Leave the state where the harness can take it, when a harness is building the app.
fn offer_to_test(state: &AppState) {
    let _ = TEST_SLOT.try_with(|slot| {
        slot.lock().unwrap_or_else(|e| e.into_inner()).state = Some(state.clone());
    });
}

/// Run `build` with a slot that gives it `fakes`, and return the state it left.
#[cfg(feature = "testing")]
pub(crate) async fn build_with_slot<F: Future>(
    fakes: Vec<Fake>,
    build: F,
) -> (F::Output, Option<AppState>) {
    let slot = Arc::new(std::sync::Mutex::new(TestSlot { fakes, state: None }));
    let output = TEST_SLOT.scope(slot.clone(), build).await;
    let state = slot.lock().unwrap_or_else(|e| e.into_inner()).state.take();
    (output, state)
}

/// The routes every app built with `RwfwApp` gets.
fn framework_routes() -> Router<AppState> {
    use crate::routes::declare;
    use axum::routing::{get, post};
    Router::new()
        .route(declare("/health"), get(health_handler))
        .route(declare("/favicon.ico"), get(favicon_handler))
        .route(declare("/components"), get(components_catalog))
        .route(declare("/__rwfw/livereload"), get(livereload_handler))
        .route(
            declare("/__rwfw/stream"),
            get(crate::streams::endpoint::endpoint),
        )
        .route(declare("/__rwfw/assets/{file}"), get(framework_asset))
        .merge(crate::mail::dev::routes())
        .merge(crate::notifications::bell::routes())
        .route(
            declare("/__rwfw/reactive/actions"),
            post(crate::reactive::endpoint::actions),
        )
        // Static assets. `/assets` resolves disk overlay -> app web root -> embed; `/vendor` is
        // disk-or-embed only (locked).
        .route(declare("/vendor/{*path}"), get(vendor_handler))
        .route(declare("/assets/{*path}"), get(asset_handler))
}

/// A file of the framework (`rwfw_asset('stream.js')`), compiled into rwfw-core.
async fn framework_asset(
    axum::extract::Path(file): axum::extract::Path<String>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    match crate::view::framework::file(&file) {
        Some(found) => crate::assets::respond_static(
            found.source.as_bytes(),
            &found.version,
            found.mime,
            uri.query(),
            &headers,
        ),
        None => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

/// Dev-only component catalog: lists discovered `<x-...>` components + props.
async fn components_catalog(
    state: axum::extract::State<AppState>,
    v: crate::view::View,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !state.config.is_development() {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    let components = state.view.components();
    v.render(
        "components_catalog",
        serde_json::json!({ "components": components }),
    )
}

/// No query to the database: the process is up, its role, and its worker.
async fn health_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> axum::Json<serde_json::Value> {
    let health = state.jobs.health();
    // Each count has its own deadline of 2 s; together they take the longest one.
    let (notifications, mail, storage) = tokio::join!(
        crate::notifications::maintain::health(&state),
        crate::mail::maintain::health(&state),
        crate::storage::maintain::health(&state.storage),
    );
    let mut body = serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "role": state.role().as_str(),
        "jobs": {
            "worker": health.state(),
            "running": health.running(),
            "scheduler": health.scheduler(),
        },
        "client_ip": state.client_ip.counts(),
        "cache": state.cache.health(),
        "limits": state.limits.health(),
        "budgets": state.budgets.health(),
        "mail": mail,
        "streams": state.streams.health(&state.bus),
    });
    // Without a notification, no key.
    if let (Some(notifications), Some(body)) = (notifications, body.as_object_mut()) {
        body.insert("notifications".to_string(), notifications);
    }
    // Without the storage: section, no key.
    if let (Some(storage), Some(body)) = (storage, body.as_object_mut()) {
        body.insert("storage".to_string(), storage);
    }
    axum::Json(body)
}

/// Dev-only live-reload stream. Pushes `"css"` / `"reload"` tokens (produced by
/// the file watcher) to the browser over SSE; the `dev-livereload.js` client
/// hot-swaps the stylesheet or reloads the page. 404 outside development.
async fn livereload_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    use axum::response::sse::{Event, KeepAlive, Sse};
    use tokio_stream::StreamExt;
    use tokio_stream::wrappers::BroadcastStream;

    if !state.config.is_development() {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }

    // The generation first, then each change with the generation it makes: a tab that comes
    // back (the script closes it while hidden) reloads only if the generation moved.
    let generation = crate::dev_reload::generation();
    let opening = tokio_stream::once(Ok::<_, std::convert::Infallible>(
        Event::default()
            .event("generation")
            .id(generation.clone())
            .data(generation),
    ));
    let changes = BroadcastStream::new(state.dev_reload.subscribe()).filter_map(|msg| match msg {
        Ok(token) => Some(Ok::<_, std::convert::Infallible>(
            Event::default()
                .id(crate::dev_reload::generation())
                .data(token),
        )),
        Err(_) => None,
    });
    Sse::new(opening.chain(changes))
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn favicon_handler() -> axum::http::StatusCode {
    axum::http::StatusCode::NO_CONTENT
}

/// `/vendor/*` — locked JS: the app web root, then the embed; never the disk overlay. With an
/// `ETag` and `no-cache` (see [`crate::assets`]).
async fn vendor_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(path): axum::extract::Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    state.assets.respond(
        crate::assets::AssetDir::Vendor,
        &path,
        query.as_deref(),
        &headers,
    )
}

/// `/assets/*` — disk overlay (`<exe>/web/assets`), app web root, embed. With an `ETag`, and an
/// immutable cache when `v` is the file's version (see [`crate::assets`]).
async fn asset_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(path): axum::extract::Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    state.assets.respond(
        crate::assets::AssetDir::Assets,
        &path,
        query.as_deref(),
        &headers,
    )
}

// Builds a real app on in-memory SQLite.
#[cfg(all(test, feature = "sqlite"))]
mod api_prefix_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    struct ApiModule {
        name: &'static str,
        api_prefix: Option<&'static str>,
    }

    #[async_trait::async_trait]
    impl Module for ApiModule {
        fn name(&self) -> &str {
            self.name
        }
        fn routes(&self) -> Router<AppState> {
            Router::new().route("/form", axum::routing::post(|| async { "posted" }))
        }
        fn api_routes(&self) -> Option<Router<AppState>> {
            Some(Router::new().route(
                "/ping",
                axum::routing::get(|| async { "pong" }).post(|| async { "posted" }),
            ))
        }
        fn api_prefix(&self) -> String {
            self.api_prefix
                .map(str::to_string)
                .unwrap_or_else(|| format!("/api/{}", self.name))
        }
    }

    fn module(name: &'static str, api_prefix: Option<&'static str>) -> Box<dyn Module> {
        Box::new(ApiModule { name, api_prefix })
    }

    async fn build(modules: Vec<Box<dyn Module>>) -> anyhow::Result<Router> {
        let config = AppConfig::for_test("sqlite::memory:").unwrap();
        let mut app = RwfwApp::new(config);
        for module in modules {
            app = app.module(module);
        }
        app.build().await
    }

    async fn status(router: &Router, method: &str, path: &str) -> StatusCode {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("a=1"))
            .unwrap();
        router.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn api_routes_default_to_api_slash_module_name() {
        let router = build(vec![module("sync", None)]).await.unwrap();
        assert_eq!(
            status(&router, "GET", "/api/sync/ping").await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn api_prefix_override_mounts_the_api_there_and_keeps_csrf_exemption() {
        let router = build(vec![module("sync", Some("/api/v1"))]).await.unwrap();
        assert_eq!(status(&router, "GET", "/api/v1/ping").await, StatusCode::OK);
        assert_eq!(
            status(&router, "GET", "/api/sync/ping").await,
            StatusCode::NOT_FOUND
        );
        // CSRF is active: the same form post to an HTML route is rejected...
        assert_eq!(
            status(&router, "POST", "/sync/form").await,
            StatusCode::FORBIDDEN
        );
        // ...and passes under the custom prefix because it is still /api/*.
        assert_eq!(
            status(&router, "POST", "/api/v1/ping").await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn api_prefix_outside_api_fails_the_build() {
        let error = build(vec![module("sync", Some("/v1"))]).await.unwrap_err();
        assert!(
            error.to_string().contains("must start with `/api/`"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn two_modules_with_the_same_api_prefix_fail_the_build() {
        let error = build(vec![
            module("a", Some("/api/v1")),
            module("b", Some("/api/v1")),
        ])
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("both mount their API"),
            "{error}"
        );
    }
}

// `_method` and the app's 404 page in an app built by `RwfwApp`, on in-memory SQLite.
#[cfg(all(test, feature = "sqlite"))]
mod method_override_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use axum::routing::get;
    use tower::ServiceExt;

    struct Things;

    #[async_trait::async_trait]
    impl Module for Things {
        fn name(&self) -> &str {
            "things"
        }
        fn routes(&self) -> Router<AppState> {
            Router::new()
                .route(
                    "/{id}",
                    get(|| async { "show" })
                        .put(|| async { "updated" })
                        .delete(|| async { "deleted" }),
                )
                .route(
                    "/{id}/files",
                    axum::routing::post(|body: String| async move { body }),
                )
        }
    }

    async fn app(fallback: bool) -> Router {
        let config = AppConfig::for_test("sqlite::memory:").unwrap();
        let mut app = RwfwApp::new(config).module(Box::new(Things));
        if fallback {
            app = app.fallback(|| async { (StatusCode::NOT_FOUND, "no such page") });
        }
        app.build().await.unwrap()
    }

    async fn send(router: &Router, request: Request<Body>) -> (StatusCode, String) {
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    fn form(body: &str, csrf_cookie: bool) -> Request<Body> {
        let mut request = Request::post("/things/1")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if csrf_cookie {
            request = request.header(header::COOKIE, "rwfw_csrf=tok");
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    #[tokio::test]
    async fn a_form_reaches_put_and_delete_through_the_csrf_check() {
        let router = app(false).await;
        assert_eq!(
            send(&router, form("_csrf=tok&_method=put", true)).await,
            (StatusCode::OK, "updated".to_string())
        );
        assert_eq!(
            send(&router, form("_method=DELETE&_csrf=tok", true)).await,
            (StatusCode::OK, "deleted".to_string())
        );
        // Without the token the changed request is refused like a POST.
        let (status, _) = send(&router, form("_method=delete", true)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // No `_method`: the route has no POST handler.
        let (status, _) = send(&router, form("_csrf=tok", true)).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    }

    fn multipart(path: &str, fields: &[(&str, &str)]) -> (Request<Body>, String) {
        let mut body = String::new();
        for (name, value) in fields {
            body.push_str(&format!(
                "--b0undary\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            ));
        }
        body.push_str("--b0undary--\r\n");
        let request = Request::post(path)
            .header(
                header::CONTENT_TYPE,
                "multipart/form-data; boundary=b0undary",
            )
            .header(header::COOKIE, "rwfw_csrf=tok")
            .body(Body::from(body.clone()))
            .unwrap();
        (request, body)
    }

    #[tokio::test]
    async fn a_multipart_form_without_turbo_reaches_the_handler_through_the_app() {
        let router = app(false).await;
        let file = "x".repeat(40_000);
        let (request, body) = multipart("/things/1/files", &[("_csrf", "tok"), ("file", &file)]);
        assert_eq!(send(&router, request).await, (StatusCode::OK, body));

        let (request, _) = multipart("/things/1/files", &[("file", &file), ("_csrf", "tok")]);
        assert_eq!(
            send(&router, request).await,
            (
                StatusCode::FORBIDDEN,
                "CSRF token missing: put the _csrf field first in a multipart form".to_string()
            )
        );

        // `_method` is read only from a form-encoded body: a multipart form stays a POST.
        let (request, _) = multipart("/things/1", &[("_csrf", "tok"), ("_method", "put")]);
        assert_eq!(
            send(&router, request).await.0,
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[tokio::test]
    async fn the_app_404_page_runs_inside_the_app() {
        let router = app(true).await;
        let response = router
            .clone()
            .oneshot(Request::get("/nowhere").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        // Inside the layers: security headers and the CSRF cookie.
        assert!(
            response
                .headers()
                .contains_key(header::X_CONTENT_TYPE_OPTIONS)
        );
        assert!(
            response.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .starts_with("rwfw_csrf=")
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"no such page");

        // The routes still answer.
        let (status, body) = send(
            &router,
            Request::get("/things/1").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "show"));
    }

    #[tokio::test]
    async fn without_a_fallback_an_unknown_path_is_a_404() {
        let router = app(false).await;
        let (status, _) = send(
            &router,
            Request::get("/nowhere").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
