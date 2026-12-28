use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::assets::AssetStore;
use crate::routes::{RouteTable, TemplateSource};

use minijinja::{Environment, Error as MjError, ErrorKind};
use minijinja_autoreload::AutoReloader;

/// A directory of templates, optionally namespaced under a module name.
///
/// `namespace = None` is the app-level root (e.g. `layouts/app.html.j2`).
/// `namespace = Some("blog")` resolves logical names like `blog/index` to
/// `<dir>/index.html.j2`.
#[derive(Clone, Debug)]
pub struct TemplateRoot {
    pub namespace: Option<String>,
    pub dir: PathBuf,
}

impl TemplateRoot {
    pub fn app(dir: impl AsRef<Path>) -> Self {
        Self {
            namespace: None,
            dir: dir.as_ref().to_path_buf(),
        }
    }

    pub fn module(name: impl Into<String>, dir: impl AsRef<Path>) -> Self {
        Self {
            namespace: Some(name.into()),
            dir: dir.as_ref().to_path_buf(),
        }
    }
}

/// An embedded, canonical-keyed template baseline supplied by the app crate (via
/// `rust-embed`). It is the last-resort source: in a packaged binary the source
/// `templates/` directories don't exist on disk, so lookups fall through to here.
///
/// The canonical key is exactly the MiniJinja lookup name (module pages keep
/// their `<module>/` prefix, app pages do not), e.g. `blog/index.html.j2`,
/// `layouts/base.html.j2`.
#[derive(Clone)]
pub struct TemplateEmbed {
    get: Arc<dyn Fn(&str) -> Option<Cow<'static, [u8]>> + Send + Sync>,
    iter: Arc<dyn Fn() -> Vec<Cow<'static, str>> + Send + Sync>,
}

impl TemplateEmbed {
    pub fn new(
        get: impl Fn(&str) -> Option<Cow<'static, [u8]>> + Send + Sync + 'static,
        iter: impl Fn() -> Vec<Cow<'static, str>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            get: Arc::new(get),
            iter: Arc::new(iter),
        }
    }

    pub fn get(&self, name: &str) -> Option<Cow<'static, [u8]>> {
        (self.get)(name)
    }

    pub fn iter(&self) -> Vec<Cow<'static, str>> {
        (self.iter)()
    }
}

impl std::fmt::Debug for TemplateEmbed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TemplateEmbed")
    }
}

/// Embedded static assets (vendored JS + compiled CSS) supplied by the app
/// crate (via `rust-embed`). Packaged fallback when the on-disk web root is
/// absent. Keyed by the path under `vendor/` resp. `assets/`.
///
/// For `importmap()` to work from the embed alone, give it the `vendor.lock`
/// ([`with_vendor_lock`](Self::with_vendor_lock)) and the list of its assets
/// ([`with_asset_list`](Self::with_asset_list)).
#[derive(Clone)]
pub struct AssetEmbed {
    vendor: Arc<dyn Fn(&str) -> Option<Cow<'static, [u8]>> + Send + Sync>,
    asset: Arc<dyn Fn(&str) -> Option<Cow<'static, [u8]>> + Send + Sync>,
    vendor_lock: Option<Cow<'static, str>>,
    asset_list: Option<Arc<AssetList>>,
}

type AssetList = dyn Fn() -> Vec<Cow<'static, str>> + Send + Sync;

impl AssetEmbed {
    pub fn new(
        vendor: impl Fn(&str) -> Option<Cow<'static, [u8]>> + Send + Sync + 'static,
        asset: impl Fn(&str) -> Option<Cow<'static, [u8]>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            vendor: Arc::new(vendor),
            asset: Arc::new(asset),
            vendor_lock: None,
            asset_list: None,
        }
    }

    /// The `web/vendor.lock` the embedded `vendor/` files come with, as in
    /// `include_str!("../web/vendor.lock")`. The import map reads it when the web root has none.
    pub fn with_vendor_lock(mut self, lock: impl Into<Cow<'static, str>>) -> Self {
        self.vendor_lock = Some(lock.into());
        self
    }

    /// The paths under `assets/` the embed has, as in `|| Assets::iter().collect()`. The import
    /// map lists their `.js` and `.mjs` files.
    pub fn with_asset_list(
        mut self,
        list: impl Fn() -> Vec<Cow<'static, str>> + Send + Sync + 'static,
    ) -> Self {
        self.asset_list = Some(Arc::new(list));
        self
    }

    pub fn vendor(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        (self.vendor)(path)
    }

    pub fn asset(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        (self.asset)(path)
    }

    /// The embedded `vendor.lock`, when there is one.
    pub fn vendor_lock(&self) -> Option<&str> {
        self.vendor_lock.as_deref()
    }

    /// The paths under `assets/`, when the embed can list them.
    pub fn asset_paths(&self) -> Vec<String> {
        self.asset_list
            .as_ref()
            .map(|list| list().into_iter().map(Cow::into_owned).collect())
            .unwrap_or_default()
    }
}

impl std::fmt::Debug for AssetEmbed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AssetEmbed")
    }
}

/// The templates a module compiles into the binary ([`Module::templates`]), under its
/// namespace: `login.html.j2` of the module `auth` answers as `auth/login.html.j2`.
///
/// [`Module::templates`]: crate::module::Module::templates
#[derive(Clone, Debug)]
pub struct ModuleTemplates {
    namespace: String,
    files: &'static [(&'static str, &'static str)],
}

impl ModuleTemplates {
    pub fn new(
        namespace: impl Into<String>,
        files: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            namespace: namespace.into(),
            files,
        }
    }

    /// The source of `name`, a lookup name with the namespace.
    fn get(&self, name: &str) -> Option<&'static str> {
        let relative = name.strip_prefix(&self.namespace)?.strip_prefix('/')?;
        self.files
            .iter()
            .find(|(path, _)| *path == relative)
            .map(|(_, source)| *source)
    }

    /// The files, by their path inside the module (without the namespace).
    pub(super) fn files(&self) -> &'static [(&'static str, &'static str)] {
        self.files
    }

    /// Every lookup name, with the namespace.
    fn names(&self) -> impl Iterator<Item = String> + '_ {
        self.files
            .iter()
            .map(move |(path, _)| format!("{}/{path}", self.namespace))
    }
}

/// Layered template sources, resolved in order:
///   1. disk overlay (`<overlay_root>/templates/...`) — runtime override
///   2. the source roots (live disk: the app's, then the modules') — dev; misses fall through
///      when packaged
///   3. the app's embedded baseline
///   4. the modules' embedded templates, under their namespace
///   5. the framework's own (`rwfw/..`)
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Layers {
    pub overlay_root: Option<PathBuf>,
    pub roots: Vec<TemplateRoot>,
    pub embed: Option<TemplateEmbed>,
    pub modules: Vec<ModuleTemplates>,
}

impl Layers {
    pub fn new(
        overlay_root: Option<PathBuf>,
        roots: Vec<TemplateRoot>,
        embed: Option<TemplateEmbed>,
    ) -> Self {
        Self {
            overlay_root,
            roots,
            embed,
            modules: Vec::new(),
        }
    }

    /// The modules' embedded templates, below the app's embed.
    pub fn with_modules(mut self, modules: Vec<ModuleTemplates>) -> Self {
        self.modules = modules;
        self
    }

    /// The source of the component `name` (`components/<x>/index.html.j2`, as `<x-..>` includes
    /// it, with no namespace) in a module: the module's folder on disk first, then what it
    /// compiles in, the first module that has it. The app's own component wins before this.
    fn module_component(&self, name: &str) -> Option<Result<String, MjError>> {
        if !name.starts_with("components/") {
            return None;
        }
        for root in self.roots.iter().filter(|root| root.namespace.is_some()) {
            if let Some(path) = safe_join(&root.dir, name)
                && path.is_file()
            {
                return Some(
                    std::fs::read_to_string(&path)
                        .map_err(|e| MjError::new(ErrorKind::TemplateNotFound, e.to_string())),
                );
            }
        }
        self.modules.iter().find_map(|module| {
            module
                .files
                .iter()
                .find(|(path, _)| *path == name)
                .map(|(_, source)| Ok((*source).to_string()))
        })
    }

    /// The source of `name` in the modules' embedded templates.
    fn module_template(&self, name: &str) -> Option<&'static str> {
        self.modules.iter().find_map(|module| module.get(name))
    }
}

/// Renders MiniJinja templates with dev hot-reload (via `minijinja-autoreload`)
/// across a layered source set (overlay → disk roots → embed). Cheap to clone.
#[derive(Clone)]
pub struct ViewRenderer {
    reloader: Arc<AutoReloader>,
    layers: Arc<Layers>,
    routes: Option<Arc<RouteTable>>,
    assets: Option<Arc<AssetStore>>,
    /// `app.url`, for `absolute_url()` in a page: set at the boot.
    app_url: Arc<std::sync::RwLock<Option<String>>>,
    /// The channels and the key `channel()` signs with: set at the boot.
    streams: crate::streams::template::StreamsCell,
    /// The catalogs `t()` reads: set at the boot.
    catalog: crate::i18n::CatalogCell,
    /// The features `feature()` reads: set at the boot.
    features: crate::features::FeaturesCell,
}

impl ViewRenderer {
    /// Source-only renderer (no disk overlay, no embedded baseline). Used by
    /// tests and any pure-from-disk setup.
    pub fn new(roots: Vec<TemplateRoot>) -> Self {
        Self::layered(Layers::new(None, roots, None))
    }

    /// Layered renderer: disk overlay → source roots → embedded baseline.
    ///
    /// Its `route()` builds URLs without a route table, so it does not check that a route exists,
    /// its `asset()` gives the path without a version, and its `importmap()` writes nothing.
    /// `RwfwApp` uses
    /// [`layered_for_app`](Self::layered_for_app).
    pub fn layered(layers: Layers) -> Self {
        Self::build(layers, None, None)
    }

    /// Layered renderer whose `route()` only links to the routes in `routes`, whose `asset()`
    /// puts the version of the file `assets` serves in the URL, and whose `importmap()` writes the
    /// import map of those files.
    pub fn layered_for_app(
        layers: Layers,
        routes: Arc<RouteTable>,
        assets: Arc<AssetStore>,
    ) -> Self {
        Self::build(layers, Some(routes), Some(assets))
    }

    fn build(
        layers: Layers,
        routes: Option<Arc<RouteTable>>,
        assets: Option<Arc<AssetStore>>,
    ) -> Self {
        let stored = Arc::new(layers.clone());
        let table = routes.clone();
        let store = assets.clone();
        let app_url: Arc<std::sync::RwLock<Option<String>>> = Arc::default();
        let base = app_url.clone();
        let streams: crate::streams::template::StreamsCell = Arc::default();
        let channels = streams.clone();
        let catalog: crate::i18n::CatalogCell = Arc::default();
        let catalogs = catalog.clone();
        let features: crate::features::FeaturesCell = Arc::default();
        let feature_cell = features.clone();
        let reloader = AutoReloader::new(move |notifier| {
            let mut env = Environment::new();
            // Forgiving for HTML authors: `undefined.attr` yields undefined.
            env.set_undefined_behavior(minijinja::UndefinedBehavior::Chainable);

            // Watch live source dirs + the disk overlay for autoreload. The
            // embedded baseline has nothing to watch.
            for root in &layers.roots {
                if root.dir.exists() {
                    notifier.watch_path(&root.dir, true);
                }
            }
            if let Some(overlay) = &layers.overlay_root {
                let tdir = overlay.join("templates");
                if tdir.exists() {
                    notifier.watch_path(&tdir, true);
                }
            }

            // The catalogs of `t()` reload with the templates: the same watcher, and the files of
            // the app, the modules and the overlay that hold them.
            let loaded = catalogs.read().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(loaded) = loaded {
                for dir in loaded.watch_dirs() {
                    notifier.watch_path(&dir, true);
                }
                loaded.reload();
            }

            let registry = super::tags::ComponentRegistry::scan_layered(&layers);
            env.add_filter("attrs", super::tags::attrs_filter);
            env.add_filter("striptags", super::filters::striptags);
            env.add_filter("truncate", super::filters::truncate);
            env.add_filter("duration_ms", super::filters::duration_ms);
            env.add_function("route", crate::routes::route_function(table.clone()));
            env.add_function("asset", crate::assets::asset_function(store.clone()));
            env.add_function(
                "importmap",
                crate::assets::importmap::importmap_function(store.clone()),
            );
            env.add_function(
                "absolute_url",
                super::absolute::absolute_url_function(base.clone()),
            );
            env.add_function(
                "channel",
                crate::streams::template::channel_function(channels.clone()),
            );
            env.add_function("t", crate::i18n::t_function(catalogs.clone()));
            env.add_function(
                "feature",
                crate::features::feature_function(feature_cell.clone()),
            );
            env.add_function("rwfw_asset", crate::streams::template::rwfw_asset);
            env.add_function(
                "rwfw_bell",
                crate::streams::template::bell_function(channels.clone()),
            );
            env.add_filter("local_path", super::filters::local_path);

            let layers = layers.clone();
            env.set_loader(move |name| match load_template_layered(&layers, name) {
                Ok(Some(source)) => Ok(Some(super::tags::compile(&source, &registry))),
                other => other,
            });
            Ok(env)
        });
        Self {
            reloader: Arc::new(reloader),
            layers: stored,
            routes,
            assets,
            app_url,
            streams,
            catalog,
            features,
        }
    }

    /// The features `feature()` reads (`docs/FEATURES.md`): set at the boot, before the first
    /// render.
    pub(crate) fn set_features(&self, features: crate::features::Features) {
        *self.features.write().unwrap_or_else(|e| e.into_inner()) = Some(features);
    }

    /// The catalogs `t()` translates with (`docs/I18N.md`): set at the boot, before the first
    /// render. In `rwfw dev` they reload with the templates.
    pub(crate) fn set_catalog(&self, catalog: crate::i18n::Catalog) {
        *self.catalog.write().unwrap_or_else(|e| e.into_inner()) = Some(catalog);
    }

    /// The channels and the key `channel()` signs with.
    pub(crate) fn set_streams(&self, streams: crate::streams::Streams) {
        *self.streams.write().unwrap_or_else(|e| e.into_inner()) = Some(streams);
    }

    /// The URL `absolute_url()` puts before a path in a page (`app.url`).
    pub(crate) fn set_app_url(&self, url: Option<String>) {
        *self.app_url.write().unwrap_or_else(|e| e.into_inner()) = url;
    }

    /// Whether some layer has the template file `name` (with its extension).
    pub(crate) fn has_template(&self, name: &str) -> bool {
        matches!(load_template_layered(&self.layers, name), Ok(Some(_)))
    }

    /// The names of every template, the framework's included: `/__rwfw/mail` finds the
    /// languages of a mail with it.
    pub(crate) fn template_names(&self) -> BTreeSet<String> {
        template_names(&self.layers)
    }

    /// The source of the template file `name`, from the layer that wins.
    pub(crate) fn template_source(&self, name: &str) -> Option<String> {
        load_template_layered(&self.layers, name).ok().flatten()
    }

    /// The route table `route()` checks against, when there is one.
    pub fn routes(&self) -> Option<&RouteTable> {
        self.routes.as_deref()
    }

    /// The files `asset()` versions, when there is a store.
    pub fn assets(&self) -> Option<&AssetStore> {
        self.assets.as_deref()
    }

    /// List discovered `<x-...>` components and their declared props (for the
    /// `/components` catalog). Re-scans all layers on demand.
    pub fn components(&self) -> serde_json::Value {
        let registry = super::tags::ComponentRegistry::scan_layered(&self.layers);
        let list: Vec<serde_json::Value> = registry
            .list()
            .into_iter()
            .map(|(name, props)| {
                let props: Vec<serde_json::Value> = props
                    .into_iter()
                    .map(
                        |(pname, default)| serde_json::json!({ "name": pname, "default": default }),
                    )
                    .collect();
                serde_json::json!({ "name": name, "props": props })
            })
            .collect();
        serde_json::Value::Array(list)
    }

    /// Render the logical template `name` (e.g. `"blog/index"`) with `ctx`.
    pub fn render_to_string(&self, name: &str, ctx: minijinja::Value) -> Result<String, MjError> {
        let env = self.env()?;
        let template = env.get_template(&template_name(name))?;
        template.render(ctx)
    }

    /// Render only `block` of the logical template `name`, exactly as it
    /// appears in the full page rendered with the same `ctx`.
    ///
    /// MiniJinja renders a block from the evaluated page, so the whole page runs
    /// first and needs the page's data. A block whose HTML is not part of that
    /// page is an error: rendered on its own, a block ignores the `if` or `for`
    /// around it, so a block inside a false `if` would leak and one inside a loop
    /// would render without the loop variable.
    pub fn render_block(
        &self,
        name: &str,
        block: &str,
        ctx: minijinja::Value,
    ) -> Result<String, MjError> {
        let env = self.env()?;
        let template = env.get_template(&template_name(name))?;
        let mut captured = template.render_captured(ctx)?;
        let html = captured.with_state_mut(|state| state.render_block(block))?;
        if !captured.output().contains(&html) {
            return Err(MjError::new(
                ErrorKind::InvalidOperation,
                format!(
                    "block `{block}` is not part of the rendered page; \
                     is it inside a false `if` or a `for` loop?"
                ),
            ));
        }
        Ok(html)
    }

    /// Render the logical template `name` for a Turbo Frame request whose
    /// `Turbo-Frame` header is `frame`.
    ///
    /// Returns only the block named like the frame when it qualifies (see
    /// [`frame_fragment`]); otherwise the full page, which Turbo trims in the
    /// browser as before.
    pub fn render_for_frame(
        &self,
        name: &str,
        frame: &str,
        ctx: minijinja::Value,
    ) -> Result<String, MjError> {
        let env = self.env()?;
        let template = env.get_template(&template_name(name))?;
        if !is_block_name(frame) {
            return template.render(ctx);
        }
        let mut captured = template.render_captured(ctx)?;
        let block = captured.with_state_mut(|state| state.render_block(frame));
        let page = captured.into_output();
        match block {
            Ok(html) => match frame_fragment(&page, &html, frame) {
                Ok(()) => Ok(html),
                Err(reason) => {
                    tracing::debug!(template = %name, frame = %frame, reason, "full page for Turbo Frame request");
                    Ok(page)
                }
            },
            Err(error) => {
                tracing::debug!(template = %name, frame = %frame, error = %error, "full page for Turbo Frame request");
                Ok(page)
            }
        }
    }

    /// Render the logical template `name` for a stream's refresh that asks for `blocks`
    /// (`X-Rwfw-Block`): each block when every one qualifies (see [`block_fragment`]), the whole
    /// page otherwise. The page renders once, and each block from it.
    pub(crate) fn render_for_blocks(
        &self,
        name: &str,
        blocks: &[String],
        ctx: minijinja::Value,
    ) -> Result<BlockAnswer, MjError> {
        let env = self.env()?;
        let template = env.get_template(&template_name(name))?;
        let mut captured = template.render_captured(ctx)?;
        let mut rendered = Vec::with_capacity(blocks.len());
        let mut refused: Option<(&str, String)> = None;
        for block in blocks {
            match captured.with_state_mut(|state| state.render_block(block)) {
                Ok(html) => rendered.push((block.clone(), html)),
                Err(error) => {
                    refused = Some((block, error.to_string()));
                    break;
                }
            }
        }
        let page = captured.into_output();
        if refused.is_none() {
            refused = rendered.iter().find_map(|(block, html)| {
                block_fragment(&page, html, block)
                    .err()
                    .map(|reason| (block.as_str(), reason.to_string()))
            });
        }
        match refused {
            None => Ok(BlockAnswer::Blocks(rendered)),
            Some((block, reason)) => {
                refused_block(name, block, &reason);
                Ok(BlockAnswer::Page(page))
            }
        }
    }

    fn env(&self) -> Result<minijinja_autoreload::EnvironmentGuard<'_>, MjError> {
        self.reloader
            .acquire_env()
            .map_err(|e| MjError::new(ErrorKind::InvalidOperation, e.to_string()))
    }
}

/// What a stream's refresh that asks for blocks gets.
pub(crate) enum BlockAnswer {
    /// Each block, by name, in the order asked.
    Blocks(Vec<(String, String)>),
    /// The whole page: a block did not qualify.
    Page(String),
}

/// Say why a block answered with the whole page: at `info` the first time for a template and a
/// block, at `debug` after.
fn refused_block(template: &str, block: &str, reason: &str) {
    static SEEN: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashSet<(String, String)>>,
    > = std::sync::OnceLock::new();
    let first = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert((template.to_string(), block.to_string()));
    if first {
        tracing::info!(
            target: "rwfw::streams",
            template, block, reason,
            "a live page's block answers with the whole page (docs/STREAMS.md, \"Blocks\")"
        );
    } else {
        tracing::debug!(target: "rwfw::streams", template, block, reason, "block refresh: the whole page");
    }
}

/// Whether `name` can be a MiniJinja block name, the only `Turbo-Frame` ids that
/// can match a block.
pub(crate) fn is_block_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Decide whether the rendered `block` can answer a Turbo Frame request for
/// `frame` in place of the full `page`; `Err` carries the reason it cannot.
///
/// - The block must contain `<turbo-frame id="frame">`: Turbo looks for exactly
///   that element in the response.
/// - The block must appear verbatim in the page: the header comes from the
///   client, and a block inside a false `if` or a `for` loop renders on its own
///   as it never would in the page.
/// - The page must not ask for a reload with `turbo-visit-control`: Turbo reads
///   that meta from the response's `<head>`, which a fragment does not have.
fn frame_fragment(page: &str, block: &str, frame: &str) -> Result<(), &'static str> {
    let has_frame = start_tags(block, "turbo-frame")
        .iter()
        .any(|attrs| attr(attrs, "id") == Some(frame));
    if !has_frame {
        return Err("block has no <turbo-frame> with the frame id");
    }
    if !page.contains(block) {
        return Err("block is not part of the rendered page");
    }
    let reloads = start_tags(page, "meta").iter().any(|attrs| {
        attr(attrs, "name") == Some("turbo-visit-control")
            && attr(attrs, "content") == Some("reload")
    });
    if reloads {
        return Err("page sets turbo-visit-control to reload");
    }
    Ok(())
}

/// Decide whether the rendered `block` can answer a stream's refresh for `name` in place of
/// the full `page`; `Err` carries the reason it cannot.
///
/// - The block, trimmed, is one element whose `id` is the name, closed with its end tag: the
///   client morphs the element with that id.
/// - The page has one element with that id: the client takes the first.
/// - The block appears verbatim in the page: a block in a false `if`, in a `for`, or that changes
///   at each render does not answer alone.
/// - The page does not ask for a reload with `turbo-visit-control`.
fn block_fragment(page: &str, block: &str, name: &str) -> Result<(), &'static str> {
    let root = single_root(block.trim()).ok_or("the block is not one element")?;
    if attr(&root, "id") != Some(name) {
        return Err("the block's element does not have the block's name as its id");
    }
    if !page.contains(block) {
        return Err("the block is not part of the rendered page, as it renders");
    }
    if count_ids(page, name) != 1 {
        return Err("the page has more than one element with the block's id");
    }
    let reloads = start_tags(page, "meta").iter().any(|attrs| {
        attr(attrs, "name") == Some("turbo-visit-control")
            && attr(attrs, "content") == Some("reload")
    });
    if reloads {
        return Err("page sets turbo-visit-control to reload");
    }
    Ok(())
}

/// The attributes of the element `html` is, when it is one element: it starts with a start tag
/// and ends with that element's end tag, the tags of the same name balanced in between. An
/// element without its end tag, or text or another element after it, is not one.
fn single_root(html: &str) -> Option<Vec<(String, String)>> {
    let rest = html.strip_prefix('<')?;
    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    if name_len == 0 || !rest.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let tag = &rest[..name_len];
    let delimited = |at: usize| matches!(html.as_bytes().get(at), Some(b) if b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
    if !delimited(1 + name_len) {
        return None;
    }
    let (attrs, mut at) = parse_attrs(html, 1 + name_len);
    if html[..at].ends_with("/>") {
        return None;
    }
    let mut depth = 1usize;
    while let Some(offset) = html[at..].find('<') {
        let start = at + offset + 1;
        at = start;
        let closing = html.as_bytes().get(start) == Some(&b'/');
        let name_at = if closing { start + 1 } else { start };
        let named = html
            .get(name_at..name_at + tag.len())
            .is_some_and(|name| name.eq_ignore_ascii_case(tag));
        if !named || !delimited(name_at + tag.len()) {
            continue;
        }
        let (_, next) = parse_attrs(html, name_at + tag.len());
        at = next;
        if closing {
            depth -= 1;
            if depth == 0 {
                return html[at..].trim().is_empty().then_some(attrs);
            }
        } else if !html[..at].ends_with("/>") {
            depth += 1;
        }
    }
    None
}

/// How many start tags in `html` have `id` equal to `id`. A tag inside a comment, a `<script>`
/// or a `<template>` counts too: the count errs toward the whole page.
fn count_ids(html: &str, id: &str) -> usize {
    let bytes = html.as_bytes();
    let mut count = 0;
    let mut at = 0;
    while let Some(offset) = html[at..].find('<') {
        let start = at + offset + 1;
        at = start;
        let name_len = html[start..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
            .count();
        if name_len == 0 || !bytes[start].is_ascii_alphabetic() {
            continue;
        }
        let end = start + name_len;
        let delimited = matches!(bytes.get(end), Some(b) if b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if !delimited {
            continue;
        }
        let (attrs, next) = parse_attrs(html, end);
        if attr(&attrs, "id") == Some(id) {
            count += 1;
        }
        at = next;
    }
    count
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// The attributes of every `<tag ...>` start tag in `html`. Tag and attribute
/// names are matched ASCII case-insensitively and returned lowercase; values are
/// returned as written (no entity decoding).
fn start_tags(html: &str, tag: &str) -> Vec<Vec<(String, String)>> {
    let bytes = html.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = html[at..].find('<') {
        let start = at + offset + 1;
        at = start;
        let end = start + tag.len();
        let named = html
            .get(start..end)
            .is_some_and(|name| name.eq_ignore_ascii_case(tag));
        let delimited = matches!(bytes.get(end), Some(b) if b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if !(named && delimited) {
            continue;
        }
        let (attrs, next) = parse_attrs(html, end);
        found.push(attrs);
        at = next;
    }
    found
}

/// Parse attributes from `html[at..]` up to the closing `>` of a start tag.
/// Returns the attributes and the index just past the tag.
fn parse_attrs(html: &str, mut at: usize) -> (Vec<(String, String)>, usize) {
    let bytes = html.as_bytes();
    let mut attrs = Vec::new();
    loop {
        while at < bytes.len() && (bytes[at].is_ascii_whitespace() || bytes[at] == b'/') {
            at += 1;
        }
        if at >= bytes.len() {
            return (attrs, at);
        }
        if bytes[at] == b'>' {
            return (attrs, at + 1);
        }
        let name_start = at;
        while at < bytes.len()
            && !bytes[at].is_ascii_whitespace()
            && !matches!(bytes[at], b'=' | b'>' | b'/')
        {
            at += 1;
        }
        let name = html[name_start..at].to_ascii_lowercase();
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let mut value = String::new();
        if bytes.get(at) == Some(&b'=') {
            at += 1;
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            match bytes.get(at) {
                Some(&quote) if quote == b'"' || quote == b'\'' => {
                    let value_start = at + 1;
                    let value_end = html[value_start..]
                        .find(quote as char)
                        .map_or(bytes.len(), |len| value_start + len);
                    value = html[value_start..value_end].to_string();
                    at = (value_end + 1).min(bytes.len());
                }
                _ => {
                    let value_start = at;
                    while at < bytes.len() && !bytes[at].is_ascii_whitespace() && bytes[at] != b'>'
                    {
                        at += 1;
                    }
                    value = html[value_start..at].to_string();
                }
            }
        }
        if !name.is_empty() {
            attrs.push((name, value));
        }
    }
}

/// Map a logical name to a template file name, defaulting the extension.
fn template_name(name: &str) -> String {
    if name.ends_with(".j2") || name.ends_with(".html") {
        name.to_string()
    } else {
        format!("{name}.html.j2")
    }
}

/// Layered resolver. `name` is the canonical lookup name (already suffixed with
/// `.html.j2` by `template_name`, module pages prefixed with `<module>/`).
fn load_template_layered(layers: &Layers, name: &str) -> Result<Option<String>, MjError> {
    // 1) Disk overlay (sandboxed).
    if let Some(overlay) = &layers.overlay_root {
        if let Some(path) = safe_join(&overlay.join("templates"), name) {
            if path.is_file() {
                return std::fs::read_to_string(&path)
                    .map(Some)
                    .map_err(|e| MjError::new(ErrorKind::TemplateNotFound, e.to_string()));
            }
        }
    }
    // 2) Source roots (live disk; misses fall through in a packaged binary).
    if let Some(src) = load_template_from_roots(&layers.roots, name)? {
        return Ok(Some(src));
    }
    // 3) Embedded baseline (canonical key).
    if let Some(embed) = &layers.embed {
        if let Some(bytes) = embed.get(name) {
            let src = std::str::from_utf8(&bytes)
                .map_err(|e| MjError::new(ErrorKind::SyntaxError, e.to_string()))?
                .to_string();
            return Ok(Some(src));
        }
    }
    // 4) The modules' embedded templates, under their namespace.
    if let Some(source) = layers.module_template(name) {
        return Ok(Some(source.to_string()));
    }
    // 5) A component of a module, which `<x-name>` includes without the namespace.
    if let Some(source) = layers.module_component(name) {
        return source.map(Some);
    }
    // 6) The framework's own templates (`rwfw/..`), compiled into rwfw-core.
    Ok(super::framework::template(name).map(str::to_string))
}

fn is_template_file(name: &str) -> bool {
    name.ends_with(".j2") || name.ends_with(".html")
}

/// Add the template files under `dir` to `names`, as `<prefix><relative path>`.
fn collect_template_names(dir: &Path, prefix: &str, names: &mut BTreeSet<String>) {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.is_file() {
                let Ok(relative) = path.strip_prefix(dir) else {
                    continue;
                };
                let Some(relative) = relative.to_str() else {
                    continue;
                };
                let relative = relative.replace('\\', "/");
                if is_template_file(&relative) {
                    names.insert(format!("{prefix}{relative}"));
                }
            }
        }
    }
}

/// A path for an error message: relative to the working directory when it is inside it.
pub(crate) fn display_path(path: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| path.to_path_buf())
        .display()
        .to_string()
}

/// Where the template `name` comes from, in the order [`load_template_layered`] resolves it.
fn locate_template(layers: &Layers, name: &str) -> Option<TemplateSource> {
    let from_disk = |path: PathBuf| {
        std::fs::read_to_string(&path)
            .ok()
            .map(|source| TemplateSource {
                location: display_path(&path),
                source,
            })
    };
    if let Some(overlay) = &layers.overlay_root
        && let Some(path) = safe_join(&overlay.join("templates"), name)
        && path.is_file()
    {
        return from_disk(path);
    }
    for root in &layers.roots {
        let relative = match &root.namespace {
            Some(ns) => match name.strip_prefix(&format!("{ns}/")) {
                Some(rest) => rest,
                None => continue,
            },
            None => name,
        };
        let path = root.dir.join(relative);
        if path.is_file() {
            return from_disk(path);
        }
    }
    if let Some(bytes) = layers.embed.as_ref().and_then(|embed| embed.get(name)) {
        return Some(TemplateSource {
            location: format!("embedded:{name}"),
            source: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
    if let Some(source) = layers.module_template(name) {
        return Some(TemplateSource {
            location: format!("module:{name}"),
            source: source.to_string(),
        });
    }
    super::framework::template(name).map(|source| TemplateSource {
        location: format!("rwfw:{name}"),
        source: source.to_string(),
    })
}

/// Every template in the layers, with the source that wins for its name: what the check at boot
/// reads.
pub(crate) fn template_sources(layers: &Layers) -> Vec<TemplateSource> {
    template_names(layers)
        .iter()
        .filter_map(|name| locate_template(layers, name))
        .collect()
}

/// The names of every template the layers have, the framework's included.
fn template_names(layers: &Layers) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if let Some(overlay) = &layers.overlay_root {
        collect_template_names(&overlay.join("templates"), "", &mut names);
    }
    for root in &layers.roots {
        let prefix = root
            .namespace
            .as_ref()
            .map(|ns| format!("{ns}/"))
            .unwrap_or_default();
        collect_template_names(&root.dir, &prefix, &mut names);
    }
    if let Some(embed) = &layers.embed {
        for key in embed.iter() {
            if is_template_file(&key) {
                names.insert(key.into_owned());
            }
        }
    }
    for module in &layers.modules {
        names.extend(module.names().filter(|name| is_template_file(name)));
    }
    names.extend(super::framework::names().map(str::to_string));
    names
}

/// Multi-root disk loader: tries each root in order. Module roots strip their
/// namespace prefix; the app root matches any name. First file found wins.
fn load_template_from_roots(roots: &[TemplateRoot], name: &str) -> Result<Option<String>, MjError> {
    for root in roots {
        let relative = match &root.namespace {
            Some(ns) => match name.strip_prefix(&format!("{ns}/")) {
                Some(rest) => rest,
                None => continue,
            },
            None => name,
        };
        let path = root.dir.join(relative);
        if path.is_file() {
            return std::fs::read_to_string(&path)
                .map(Some)
                .map_err(|e| MjError::new(ErrorKind::TemplateNotFound, e.to_string()));
        }
    }
    Ok(None)
}

/// Reject absolute, traversal, NUL, and backslash-smuggled relative keys.
/// Returns a normalized forward-slash relative key, or `None` if unsafe.
pub fn sanitize(path: &str) -> Option<String> {
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    let mut out = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => continue,
            ".." => return None,
            s if s.contains('\\') => return None,
            s => out.push(s),
        }
    }
    if out.is_empty() {
        return None;
    }
    Some(out.join("/"))
}

/// Join `rel` under `base` and canonicalize, ensuring the result does not escape
/// `base` (defends against `..` and symlinks). Returns `None` on escape/missing —
/// callers treat that as a miss and fall through to the next layer.
pub fn safe_join(base: &Path, rel: &str) -> Option<PathBuf> {
    let rel = sanitize(rel)?;
    let candidate = base.join(&rel);
    let base_c = base.canonicalize().ok()?;
    match candidate.canonicalize() {
        Ok(c) if c.starts_with(&base_c) => Some(c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rwfw_view_{}_{}", std::process::id(), n));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn renders_app_template_with_context() {
        let dir = temp_dir();
        std::fs::write(dir.join("hello.html.j2"), "<p>Hello {{ name }}</p>").unwrap();

        let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir)]);
        let html = renderer
            .render_to_string("hello", minijinja::context! { name => "World" })
            .unwrap();

        assert_eq!(html, "<p>Hello World</p>");
    }

    #[test]
    fn resolves_module_namespace_with_app_layout_fallback() {
        let app_dir = temp_dir();
        let blog_dir = temp_dir();
        std::fs::create_dir_all(app_dir.join("layouts")).unwrap();
        std::fs::write(
            app_dir.join("layouts/base.html.j2"),
            "<main>{% block content %}{% endblock %}</main>",
        )
        .unwrap();
        std::fs::write(
            blog_dir.join("index.html.j2"),
            "{% extends \"layouts/base.html.j2\" %}{% block content %}{{ title }}{% endblock %}",
        )
        .unwrap();

        let renderer = ViewRenderer::new(vec![
            TemplateRoot::module("blog", &blog_dir),
            TemplateRoot::app(&app_dir),
        ]);
        let html = renderer
            .render_to_string("blog/index", minijinja::context! { title => "Posts" })
            .unwrap();

        assert_eq!(html, "<main>Posts</main>");
    }

    #[test]
    fn app_root_overrides_module_template_when_registered_first() {
        let app_dir = temp_dir();
        let auth_dir = temp_dir();
        std::fs::create_dir_all(app_dir.join("auth")).unwrap();
        std::fs::write(app_dir.join("auth/login.html.j2"), "APP").unwrap();
        std::fs::write(auth_dir.join("login.html.j2"), "MODULE").unwrap();

        let renderer = ViewRenderer::new(vec![
            TemplateRoot::app(&app_dir),
            TemplateRoot::module("auth", &auth_dir),
        ]);
        let html = renderer
            .render_to_string("auth/login", minijinja::context! {})
            .unwrap();

        assert_eq!(html, "APP");
    }

    #[test]
    fn missing_template_is_an_error() {
        let dir = temp_dir();
        let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir)]);
        let err = renderer
            .render_to_string("nope", minijinja::context! {})
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TemplateNotFound);
    }

    #[test]
    fn the_modules_embed_answers_below_the_disk_and_the_apps_embed() {
        let app = temp_dir();
        std::fs::create_dir_all(app.join("kit")).unwrap();
        std::fs::write(app.join("kit/shadowed.html.j2"), "APP").unwrap();
        let module = temp_dir();
        std::fs::write(module.join("disk.html.j2"), "DISK").unwrap();
        let embed = TemplateEmbed::new(
            |name| (name == "kit/embedded.html.j2").then(|| Cow::Borrowed(&b"APP EMBED"[..])),
            || vec![Cow::Borrowed("kit/embedded.html.j2")],
        );
        static KIT: &[(&str, &str)] = &[
            ("page.html.j2", "MODULE"),
            ("shadowed.html.j2", "MODULE"),
            ("disk.html.j2", "MODULE"),
            ("embedded.html.j2", "MODULE"),
        ];
        let layers = Layers::new(
            None,
            vec![
                TemplateRoot::app(&app),
                TemplateRoot::module("kit", &module),
            ],
            Some(embed),
        )
        .with_modules(vec![ModuleTemplates::new("kit", KIT)]);
        let names = template_names(&layers);
        assert!(names.contains("kit/page.html.j2"), "{names:?}");
        assert!(names.contains("kit/disk.html.j2"), "{names:?}");
        let source = locate_template(&layers, "kit/page.html.j2").unwrap();
        assert_eq!(source.location, "module:kit/page.html.j2");
        let renderer = ViewRenderer::layered(layers);
        let render = |name: &str| {
            renderer
                .render_to_string(name, minijinja::context! {})
                .unwrap()
        };
        assert_eq!(render("kit/page"), "MODULE");
        // The app's file, the module's file on disk and the app's embed all win.
        assert_eq!(render("kit/shadowed"), "APP");
        assert_eq!(render("kit/disk"), "DISK");
        assert_eq!(render("kit/embedded"), "APP EMBED");
        // Another namespace does not see the module's files.
        assert!(
            renderer
                .render_to_string("other/page", minijinja::context! {})
                .is_err()
        );
    }

    #[test]
    fn renders_component_with_props_content_and_attrs() {
        let dir = temp_dir();
        std::fs::create_dir_all(dir.join("components/button")).unwrap();
        std::fs::write(
            dir.join("components/button/index.html.j2"),
            "{#def kind=\"primary\" #}\n<button {{ __attrs | attrs(class=\"btn btn-\" ~ kind) }}>{{ content }}</button>",
        )
        .unwrap();
        std::fs::write(
            dir.join("page.html.j2"),
            "<x-button kind=\"danger\" id=\"go\"><strong>Delete</strong></x-button>",
        )
        .unwrap();

        let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir)]);
        let html = renderer
            .render_to_string("page", minijinja::context! {})
            .unwrap();

        assert!(html.contains("class=\"btn btn-danger\""), "got: {html}");
        assert!(html.contains("id=\"go\""), "got: {html}");
        // HTML content is not double-escaped.
        assert!(html.contains("<strong>Delete</strong>"), "got: {html}");
    }

    /// A module's `web/templates/components/<name>/` is found by `<x-name>` on an app page: the
    /// tag includes `components/<name>/index.html.j2`, a name without the module's namespace.
    #[test]
    fn a_component_in_a_modules_templates_is_found() {
        let app = temp_dir();
        std::fs::write(app.join("page.html.j2"), "<x-etiqueta text=\"hi\" />").unwrap();
        let module = temp_dir();
        std::fs::create_dir_all(module.join("components/etiqueta")).unwrap();
        std::fs::write(
            module.join("components/etiqueta/index.html.j2"),
            "{#def text #}<b>{{ text }}</b>",
        )
        .unwrap();
        let renderer = ViewRenderer::new(vec![
            TemplateRoot::app(&app),
            TemplateRoot::module("kit", &module),
        ]);
        let html = renderer
            .render_to_string("page", minijinja::context! {})
            .unwrap();
        assert_eq!(html, "<b>hi</b>");
    }

    /// The same, for the templates a module compiles into its crate, and an app's own
    /// component of that name wins.
    #[test]
    fn a_component_in_a_modules_embed_is_found_and_the_apps_wins() {
        static KIT: &[(&str, &str)] = &[
            (
                "components/etiqueta/index.html.j2",
                "{#def text #}<i>{{ text }}</i>",
            ),
            (
                "components/badge/index.html.j2",
                "{#def text #}<i>module {{ text }}</i>",
            ),
        ];
        let app = temp_dir();
        std::fs::write(
            app.join("page.html.j2"),
            "<x-etiqueta text=\"hi\" /><x-badge text=\"b\" />",
        )
        .unwrap();
        std::fs::create_dir_all(app.join("components/badge")).unwrap();
        std::fs::write(
            app.join("components/badge/index.html.j2"),
            "{#def text #}<u>{{ text }}</u>",
        )
        .unwrap();
        let layers = Layers::new(None, vec![TemplateRoot::app(&app)], None)
            .with_modules(vec![ModuleTemplates::new("kit", KIT)]);
        let renderer = ViewRenderer::layered(layers);
        let html = renderer
            .render_to_string("page", minijinja::context! {})
            .unwrap();
        assert_eq!(html, "<i>hi</i><u>b</u>");
    }

    #[test]
    fn x_upload_renders_the_element_the_input_without_a_name_and_the_script() {
        let dir = temp_dir();
        std::fs::write(
            dir.join("page.html.j2"),
            "<x-upload name=\"cover\" url=\"/posts/uploads\" accept=\"image/png\" required />\
             <x-upload name=\"docs\" url=\"/posts/uploads\" multiple />",
        )
        .unwrap();
        let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir)]);
        let html = renderer
            .render_to_string("page", minijinja::context! {})
            .unwrap();

        assert!(
            html.contains("<rwfw-upload data-url=\"&#x2f;posts&#x2f;uploads\" data-name=\"cover\"")
                || html.contains("<rwfw-upload data-url=\"/posts/uploads\" data-name=\"cover\""),
            "got: {html}"
        );
        assert!(
            html.contains("data-empty=\"The file is empty.\""),
            "got: {html}"
        );
        assert!(
            html.contains("data-busy=\"Wait for the upload to finish.\""),
            "got: {html}"
        );
        // The file never goes in the form: the input has no name.
        let input_start = html.find("<input type=\"file\"").expect("file input");
        let input = &html[input_start..input_start + html[input_start..].find('>').unwrap()];
        assert!(!input.contains(" name="), "got: {input}");
        assert!(input.contains("accept=\"image&#x2f;png\""), "got: {input}");
        assert!(
            input.contains("aria-describedby=\"rwfw-upload-cover-status\""),
            "got: {input}"
        );
        // The token is a hidden field already in the page; `multiple` leaves it to the script.
        assert!(
            html.contains("<input type=\"hidden\" name=\"cover\" data-rwfw-upload-token required>"),
            "got: {html}"
        );
        assert!(
            !html.contains("<input type=\"hidden\" name=\"docs\""),
            "got: {html}"
        );
        assert!(
            html.contains(
                "<input type=\"file\" multiple aria-describedby=\"rwfw-upload-docs-status\">"
            ),
            "got: {html}"
        );
        assert!(
            html.contains("id=\"rwfw-upload-docs-status\""),
            "got: {html}"
        );
        assert!(
            html.contains("<noscript>Uploading a file needs JavaScript.</noscript>"),
            "got: {html}"
        );
        let file = super::super::framework::file("upload.js").unwrap();
        assert!(
            html.contains(&format!("upload.js?v={}", file.version)),
            "got: {html}"
        );
    }

    #[test]
    fn the_frameworks_component_gives_way_to_the_apps() {
        // `<x-stream>` comes from rwfw; an app's `components/stream` wins, as any template.
        let dir = temp_dir();
        std::fs::write(dir.join("page.html.j2"), "<x-stream channel=\"t\" />").unwrap();
        let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir)]);
        let html = renderer
            .render_to_string("page", minijinja::context! {})
            .unwrap();
        assert!(
            html.contains("<rwfw-stream channel=\"t\" hidden></rwfw-stream>"),
            "got: {html}"
        );
        let file = super::super::framework::file("stream.js").unwrap();
        assert!(
            html.contains(&format!("stream.js?v={}", file.version)),
            "got: {html}"
        );

        std::fs::create_dir_all(dir.join("components/stream")).unwrap();
        std::fs::write(
            dir.join("components/stream/index.html.j2"),
            "{#def channel #}\n<my-stream data-c=\"{{ channel }}\"></my-stream>",
        )
        .unwrap();
        let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir)]);
        let html = renderer
            .render_to_string("page", minijinja::context! {})
            .unwrap();
        assert_eq!(html.trim(), "<my-stream data-c=\"t\"></my-stream>");
    }

    #[test]
    fn rwfw_asset_names_only_the_frameworks_files() {
        let dir = temp_dir();
        std::fs::write(dir.join("page.html.j2"), "{{ rwfw_asset('app.js') }}").unwrap();
        let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir)]);
        let error = renderer
            .render_to_string("page", minijinja::context! {})
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("rwfw_asset('app.js'): rwfw has no such file"),
            "{error:#}"
        );
    }

    #[test]
    fn renders_named_slot_with_html() {
        let dir = temp_dir();
        std::fs::create_dir_all(dir.join("components/card")).unwrap();
        std::fs::write(
            dir.join("components/card/index.html.j2"),
            "{#def title #}\n<div class=\"card\"><h2>{{ title }}</h2>{{ content }}{% if slots.footer %}<footer>{{ slots.footer }}</footer>{% endif %}</div>",
        )
        .unwrap();
        std::fs::write(
            dir.join("page.html.j2"),
            "<x-card title=\"Hello\"><p>Body</p><x-slot name=\"footer\"><a href=\"/x\">Foot</a></x-slot></x-card>",
        )
        .unwrap();

        let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir)]);
        let html = renderer
            .render_to_string("page", minijinja::context! {})
            .unwrap();

        assert!(html.contains("<h2>Hello</h2>"), "got: {html}");
        assert!(html.contains("<p>Body</p>"), "got: {html}");
        assert!(
            html.contains("<footer><a href=\"/x\">Foot</a></footer>"),
            "got: {html}"
        );
    }

    #[test]
    fn disk_overlay_overrides_embedded_baseline() {
        // Embedded baseline serves "page" -> EMBED; an overlay file overrides it.
        let overlay = temp_dir();
        std::fs::create_dir_all(overlay.join("templates")).unwrap();
        std::fs::write(overlay.join("templates/page.html.j2"), "OVERLAY").unwrap();

        let embed = TemplateEmbed::new(
            |name| (name == "page.html.j2").then(|| Cow::Borrowed(&b"EMBED"[..])),
            || vec![Cow::Borrowed("page.html.j2")],
        );

        // With overlay present: overlay wins.
        let with_overlay = ViewRenderer::layered(Layers::new(
            Some(overlay.clone()),
            vec![],
            Some(embed.clone()),
        ));
        assert_eq!(
            with_overlay
                .render_to_string("page", minijinja::context! {})
                .unwrap(),
            "OVERLAY"
        );

        // Without overlay: embedded baseline is used.
        let embed_only = ViewRenderer::layered(Layers::new(None, vec![], Some(embed)));
        assert_eq!(
            embed_only
                .render_to_string("page", minijinja::context! {})
                .unwrap(),
            "EMBED"
        );
    }

    #[test]
    fn sanitize_rejects_traversal() {
        assert_eq!(sanitize("a/b.css").as_deref(), Some("a/b.css"));
        assert_eq!(sanitize("./a//b.css").as_deref(), Some("a/b.css"));
        assert!(sanitize("../secret").is_none());
        assert!(sanitize("a/../../b").is_none());
        assert!(sanitize("").is_none());
    }

    /// A layout plus pages exercising the Turbo Frame rules. `user` gates an
    /// admin frame; `items` feeds a loop.
    fn frame_renderer() -> ViewRenderer {
        let dir = temp_dir();
        std::fs::create_dir_all(dir.join("layouts")).unwrap();
        std::fs::write(
            dir.join("layouts/base.html.j2"),
            "<html><head><title>{% block title %}T{% endblock %}</title>{% block head %}{% endblock %}</head>\
             <body><nav>MENU</nav>{% block content %}{% endblock %}</body></html>",
        )
        .unwrap();
        std::fs::write(
            dir.join("page.html.j2"),
            r#"{% extends "layouts/base.html.j2" %}{% block content %}<h1>Posts</h1>
{% block results %}<turbo-frame id="results" target="_top"><p>{{ items | join(",") }}</p></turbo-frame>{% endblock %}
{% if user %}{% block admin %}<turbo-frame id="admin">SECRET</turbo-frame>{% endblock %}{% endif %}
<ul>{% for item in items %}{% block row %}<turbo-frame id="row"><li>{{ item }}</li></turbo-frame>{% endblock %}{% endfor %}</ul>
<turbo-frame id="outer">{% block outer %}<p>inside</p>{% endblock %}</turbo-frame>
{% block plain %}<p>no frame</p>{% endblock %}{% endblock %}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("reload.html.j2"),
            r#"{% extends "layouts/base.html.j2" %}{% block head %}<meta name="turbo-visit-control" content="reload">{% endblock %}
{% block content %}{% block results %}<turbo-frame id="results">R</turbo-frame>{% endblock %}{% endblock %}"#,
        )
        .unwrap();
        ViewRenderer::new(vec![TemplateRoot::app(&dir)])
    }

    fn page_ctx() -> minijinja::Value {
        minijinja::context! { items => vec!["a", "b"] }
    }

    #[test]
    fn frame_request_gets_only_the_matching_block() {
        let html = frame_renderer()
            .render_for_frame("page", "results", page_ctx())
            .unwrap();
        assert_eq!(
            html,
            r#"<turbo-frame id="results" target="_top"><p>a,b</p></turbo-frame>"#
        );
    }

    #[test]
    fn frame_request_falls_back_to_the_full_page() {
        let renderer = frame_renderer();
        let full = renderer.render_to_string("page", page_ctx()).unwrap();
        assert!(full.starts_with("<html>") && full.contains("MENU"));
        for (frame, why) in [
            ("post-form", "not a block name"),
            ("missing", "no such block"),
            ("plain", "block has no turbo-frame"),
            ("outer", "the frame wraps the block"),
            ("title", "layout block without a frame"),
            ("admin", "block inside a false if"),
            ("row", "block inside a for loop"),
        ] {
            let html = renderer
                .render_for_frame("page", frame, page_ctx())
                .unwrap();
            assert_eq!(html, full, "{frame}: {why}");
        }
        assert!(!full.contains("SECRET"));
    }

    #[test]
    fn frame_block_inside_a_true_if_is_served() {
        let ctx = minijinja::context! { items => vec!["a"], user => "ana" };
        let html = frame_renderer()
            .render_for_frame("page", "admin", ctx)
            .unwrap();
        assert_eq!(html, r#"<turbo-frame id="admin">SECRET</turbo-frame>"#);
    }

    #[test]
    fn frame_request_keeps_the_page_when_it_asks_for_a_reload() {
        let renderer = frame_renderer();
        let html = renderer
            .render_for_frame("reload", "results", page_ctx())
            .unwrap();
        assert!(html.contains("turbo-visit-control"), "{html}");
    }

    #[test]
    fn frame_request_still_reports_template_errors() {
        let error = frame_renderer()
            .render_for_frame("does-not-exist", "results", page_ctx())
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TemplateNotFound);
    }

    fn root_id(html: &str) -> Option<Option<String>> {
        super::single_root(html).map(|attrs| attr(&attrs, "id").map(str::to_string))
    }

    #[test]
    fn single_root_is_one_closed_element() {
        let some = |id: &str| Some(Some(id.to_string()));
        assert_eq!(root_id(r#"<div id="a">x</div>"#), some("a"));
        assert_eq!(root_id(r#"<div id="a"></div>"#), some("a"));
        // The same tag inside, balanced.
        assert_eq!(
            root_id(r#"<div id="a"><div>i</div><div/></div>"#),
            some("a")
        );
        // Another tag whose name starts with the root's is not the root's tag.
        assert_eq!(
            root_id(r#"<div id="a"><divider></divider></div>"#),
            some("a")
        );
        // Names and attributes in capitals.
        assert_eq!(root_id(r#"<DIV ID="a">x</DIV>"#), some("a"));
        // An element without an id is one element; the caller compares the id.
        assert_eq!(root_id("<div>x</div>"), Some(None));

        for (html, why) in [
            (r#"<div id="a">x</div><div>y</div>"#, "two elements"),
            (r#"<div id="a">x</div> tail"#, "text after"),
            (r#"<div id="a">x</div><!-- c -->"#, "a comment after"),
            (r#"<div id="a"/>"#, "self-closed"),
            (r#"<div id="a">x"#, "not closed"),
            (
                r#"<div id="a"><div>x</div>"#,
                "the inner one closes, not the root",
            ),
            (
                r#"<div id="a"><div>x</div></div><div>y</div>"#,
                "nested, then another",
            ),
            (r#"<!-- c --><div id="a">x</div>"#, "a comment first"),
            (r#"text<div id="a">x</div>"#, "text first"),
            ("", "nothing"),
            ("<>x</>", "no name"),
        ] {
            assert_eq!(root_id(html), None, "{why}: {html}");
        }
    }

    #[test]
    fn count_ids_counts_the_start_tags_with_the_id() {
        assert_eq!(count_ids(r#"<p id="a">x</p>"#, "a"), 1);
        assert_eq!(count_ids(r#"<p id="a"></p><div id="a"></div>"#, "a"), 2);
        assert_eq!(count_ids(r#"<p id="b"></p><p class="a"></p>"#, "a"), 0);
        assert_eq!(count_ids("", "a"), 0);
        assert_eq!(count_ids("<p id='a'>x</p>", "a"), 1);
        assert_eq!(count_ids("<p id=a>x</p>", "a"), 1);
        assert_eq!(count_ids("<p class=x id=a>x</p>", "a"), 1);
        // Neither a longer id nor another attribute with the id in its name.
        assert_eq!(count_ids(r#"<p id="ab" data-id="a"></p>"#, "a"), 0);
        // The text of a page is not a tag.
        assert_eq!(count_ids(r#"1 < 2 and id="a""#, "a"), 0);
    }

    /// Pages for the blocks of a live page's refresh.
    fn blocks_renderer() -> ViewRenderer {
        let dir = temp_dir();
        std::fs::write(
            dir.join("page.html.j2"),
            r#"<html><head>{% if reload %}<meta name="turbo-visit-control" content="reload">{% endif %}</head><body>
<p id="stamp">{{ stamp }}</p>
{% block items %}<div id="items">{{ items | join(",") }}</div>{% endblock %}
{% block tally %}  <div id="tally"><div>{{ items | length }}</div></div>
{% endblock %}
{% block two %}<p id="two">1</p><p>2</p>{% endblock %}
{% block twin %}<div id="twin">x</div>{% endblock %}<div id="twin">y</div>
{% if show %}{% block gated %}<div id="gated">g</div>{% endblock %}{% endif %}
{% for item in items %}{% block row %}<div id="row">{{ item }}</div>{% endblock %}{% endfor %}
{% block moving %}<div id="moving">{{ tick() }}</div>{% endblock %}
{% block named %}<div id="other">o</div>{% endblock %}
{% block text %}hello{% endblock %}
</body></html>"#,
        )
        .unwrap();
        ViewRenderer::new(vec![TemplateRoot::app(&dir)])
    }

    fn blocks_ctx() -> minijinja::Value {
        blocks_ctx_with(false, false)
    }

    /// The page's context; `tick` changes at each call, as a clock does.
    fn blocks_ctx_with(show: bool, reload: bool) -> minijinja::Value {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ticks = std::sync::Arc::new(AtomicUsize::new(0));
        let tick = minijinja::Value::from_function(move || ticks.fetch_add(1, Ordering::Relaxed));
        minijinja::context! {
            items => vec!["a", "b"],
            stamp => "S",
            show => show,
            reload => reload,
            tick => tick,
        }
    }

    fn ask(renderer: &ViewRenderer, template: &str, names: &[&str]) -> BlockAnswer {
        let names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
        renderer
            .render_for_blocks(template, &names, blocks_ctx())
            .unwrap()
    }

    /// The whole page, as a plain render gives it.
    fn page_of(renderer: &ViewRenderer) -> String {
        renderer.render_to_string("page", blocks_ctx()).unwrap()
    }

    fn assert_page(renderer: &ViewRenderer, names: &[&str], why: &str) {
        match ask(renderer, "page", names) {
            BlockAnswer::Page(html) => {
                assert!(html.contains("<p id=\"stamp\">S</p>"), "{why}: {html}");
                assert!(!html.contains("data-rwfw-block"), "{why}");
            }
            BlockAnswer::Blocks(blocks) => panic!("{why}: expected the page, got {blocks:?}"),
        }
    }

    #[test]
    fn blocks_a_one_element_block_with_its_id_answers_alone() {
        let renderer = blocks_renderer();
        let BlockAnswer::Blocks(blocks) = ask(&renderer, "page", &["items"]) else {
            panic!("expected the block");
        };
        assert_eq!(
            blocks,
            vec![(
                "items".to_string(),
                r#"<div id="items">a,b</div>"#.to_string()
            )]
        );
    }

    #[test]
    fn blocks_the_spaces_around_the_element_stay_in_the_answer() {
        // The check trims; the answer is the block as the page has it.
        let renderer = blocks_renderer();
        let BlockAnswer::Blocks(blocks) = ask(&renderer, "page", &["tally"]) else {
            panic!("expected the block");
        };
        assert_eq!(blocks[0].1, "  <div id=\"tally\"><div>2</div></div>\n");
    }

    #[test]
    fn blocks_two_good_ones_come_in_the_order_asked() {
        let renderer = blocks_renderer();
        let BlockAnswer::Blocks(blocks) = ask(&renderer, "page", &["tally", "items"]) else {
            panic!("expected the blocks");
        };
        let names: Vec<&str> = blocks.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["tally", "items"]);
    }

    #[test]
    fn blocks_one_that_does_not_qualify_makes_the_whole_page() {
        let renderer = blocks_renderer();
        for (name, why) in [
            ("gated", "a block in a false if"),
            ("two", "two elements at the root"),
            ("twin", "an id the page has twice"),
            ("row", "a block in a for"),
            ("moving", "a block that changes at each render"),
            ("named", "the element's id is not the block's name"),
            ("text", "text and not an element"),
            ("missing", "a block that does not exist"),
        ] {
            assert_page(&renderer, &[name], why);
        }
    }

    #[test]
    fn blocks_a_block_in_a_true_if_answers_alone() {
        // `show` true: the block is on the page as it renders, so it answers alone.
        let renderer = blocks_renderer();
        let ctx = blocks_ctx_with(true, false);
        let answer = renderer
            .render_for_blocks("page", &["gated".to_string()], ctx)
            .unwrap();
        let BlockAnswer::Blocks(blocks) = answer else {
            panic!("expected the block");
        };
        assert_eq!(blocks[0].1, r#"<div id="gated">g</div>"#);
    }

    #[test]
    fn blocks_a_bad_one_among_good_ones_makes_the_whole_page() {
        let renderer = blocks_renderer();
        assert_page(&renderer, &["items", "two"], "a good one, then a bad one");
        assert_page(&renderer, &["two", "items"], "a bad one, then a good one");
        assert_page(
            &renderer,
            &["items", "missing", "tally"],
            "a block that is not there",
        );
    }

    #[test]
    fn blocks_a_page_that_asks_for_a_reload_answers_whole() {
        let renderer = blocks_renderer();
        let ctx = blocks_ctx_with(false, true);
        let names = ["items".to_string()];
        let BlockAnswer::Page(html) = renderer.render_for_blocks("page", &names, ctx).unwrap()
        else {
            panic!("expected the page");
        };
        assert!(html.contains("turbo-visit-control"), "{html}");
        // The same page without the meta answers the block.
        assert!(matches!(
            ask(&renderer, "page", &["items"]),
            BlockAnswer::Blocks(_)
        ));
    }

    #[test]
    fn blocks_the_page_in_the_answer_is_the_page_of_a_plain_render() {
        let renderer = blocks_renderer();
        let BlockAnswer::Page(html) = ask(&renderer, "page", &["two"]) else {
            panic!("expected the page");
        };
        // `moving` ticks at each render, so compare what does not.
        let plain = page_of(&renderer);
        let strip = |html: &str| html.split("id=\"moving\"").next().unwrap().to_string();
        assert_eq!(strip(&html), strip(&plain));
    }

    #[test]
    fn blocks_still_report_template_errors() {
        let error = blocks_renderer()
            .render_for_blocks("does-not-exist", &["items".to_string()], blocks_ctx())
            .map(|_| ())
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TemplateNotFound);
    }

    #[test]
    fn explicit_block_renders_as_in_the_page() {
        let renderer = frame_renderer();
        let html = renderer.render_block("page", "plain", page_ctx()).unwrap();
        assert_eq!(html, "<p>no frame</p>");
        let html = renderer
            .render_block("page", "results", page_ctx())
            .unwrap();
        assert!(html.starts_with(r#"<turbo-frame id="results""#));
    }

    #[test]
    fn explicit_block_must_exist_and_be_part_of_the_page() {
        let renderer = frame_renderer();
        let missing = renderer
            .render_block("page", "missing", page_ctx())
            .unwrap_err();
        assert_eq!(missing.kind(), ErrorKind::UnknownBlock);
        for block in ["admin", "row"] {
            let error = renderer
                .render_block("page", block, page_ctx())
                .unwrap_err();
            assert!(
                error.to_string().contains("not part of the rendered page"),
                "{block}: {error}"
            );
        }
    }

    #[test]
    fn start_tags_reads_attributes() {
        let html = r#"<p>x</p><TURBO-FRAME ID='a' data-x=1 disabled/><turbo-frames id="b"><turbo-frame
            id = "c" title="a > b">"#;
        let tags = start_tags(html, "turbo-frame");
        assert_eq!(tags.len(), 2);
        assert_eq!(attr(&tags[0], "id"), Some("a"));
        assert_eq!(attr(&tags[0], "data-x"), Some("1"));
        assert_eq!(attr(&tags[0], "disabled"), Some(""));
        assert_eq!(attr(&tags[1], "id"), Some("c"));
        assert_eq!(attr(&tags[1], "title"), Some("a > b"));
    }

    #[test]
    fn block_names_follow_minijinja_identifiers() {
        assert!(is_block_name("results"));
        assert!(is_block_name("_post_42"));
        assert!(!is_block_name(""));
        assert!(!is_block_name("42"));
        assert!(!is_block_name("post-form"));
        assert!(!is_block_name("a b"));
    }
}
