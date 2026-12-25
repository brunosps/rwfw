//! `importmap()`: the page's import map, built from `web/vendor.lock` and the JS of `web/assets`,
//! and the hash that lets it run under the CSP.
//!
//! The map has:
//!
//! - every JS file of the lock and every `.js` or `.mjs` of `/assets`, each mapped to its own URL
//!   with `?v=`, so an `import "/vendor/turbo.min.js"` loads the versioned URL, which the server
//!   caches as immutable;
//! - a name for each JS file the app asked `rwfw vendor add` for ([`Lock::import_names`]), so
//!   code can `import { Chart } from "chart.js"`;
//! - the SHA-384 of each vendored file, under `integrity`, which the browser checks on every
//!   import of it.
//!
//! The text depends only on the files: the same files give the same text and the same hash. A
//! response whose page has the map carries the hash in its `script-src`
//! ([`csp_with_source`]); the request builds the map once ([`RequestImportMap`]), so the page and
//! the header agree even while a file changes.
//!
//! [`Lock::import_names`]: super::lock::Lock::import_names

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::extract::Request;
use axum::http::header::{CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue};
use axum::middleware::Next;
use base64::Engine as _;
use minijinja::value::{Kwargs, Value};
use minijinja::{Error, ErrorKind, State};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::lock::is_module_path;
use super::{AssetDir, AssetStore};

/// What the URL parser percent-encodes in a path (the WHATWG URL "path percent-encode set"). A
/// key written this way is the URL an import of the plain path resolves to, so the two match.
const PATH: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

/// Something that keeps the import map from being whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportMapProblem {
    /// The `vendor.lock` does not open or does not parse.
    Lock { location: String, error: String },
    /// A JS entry of the lock names a file `/vendor` does not serve.
    Missing {
        location: String,
        key: String,
        file: String,
    },
}

impl fmt::Display for ImportMapProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lock { location, error } => write!(f, "{location}: {error}"),
            Self::Missing {
                location,
                key,
                file,
            } => write!(
                f,
                "{location} [{key}]: {file} is not in web/vendor; run `rwfw vendor verify`"
            ),
        }
    }
}

/// The check at boot found the import map broken.
#[derive(Debug)]
pub struct ImportMapCheckError {
    pub problems: Vec<ImportMapProblem>,
}

impl fmt::Display for ImportMapCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let missing = self
            .problems
            .iter()
            .filter(|problem| matches!(problem, ImportMapProblem::Missing { .. }))
            .count();
        let files = if missing == 1 { "file" } else { "files" };
        match missing {
            0 => write!(f, "import map check failed")?,
            n => write!(f, "import map check failed: {n} {files} to fix")?,
        }
        for problem in &self.problems {
            match problem {
                ImportMapProblem::Lock { location, error } => {
                    write!(f, "\n  {location} does not read\n      {error}")?
                }
                ImportMapProblem::Missing {
                    location,
                    key,
                    file,
                } => write!(
                    f,
                    "\n  {location} [{key}]\n      {file} is not in web/vendor; run `rwfw vendor verify`"
                )?,
            }
        }
        Ok(())
    }
}

impl std::error::Error for ImportMapCheckError {}

/// What the map holds, before it is written out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(super) struct Content {
    imports: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    integrity: BTreeMap<String, String>,
    #[serde(skip)]
    problems: Vec<ImportMapProblem>,
}

/// The URL path of `/<dir>/<path>`, encoded as the URL parser encodes it.
fn url_of(dir: AssetDir, path: &str) -> String {
    format!("/{}/{}", dir.folder(), utf8_percent_encode(path, PATH))
}

/// What the files `store` serves now put in the map.
pub(super) fn content(store: &AssetStore) -> Content {
    let mut content = Content::default();
    for path in store.asset_paths() {
        if is_module_path(&path)
            && let Some(version) = store.version(&path)
        {
            let url = url_of(AssetDir::Assets, &path);
            content
                .imports
                .insert(url.clone(), format!("{url}?v={version}"));
        }
    }
    let Some(read) = store.vendor_lock() else {
        return content;
    };
    let lock = match &read.lock {
        Ok(lock) => lock,
        Err(error) => {
            content.problems.push(ImportMapProblem::Lock {
                location: read.location.clone(),
                error: error.clone(),
            });
            return content;
        }
    };
    // The versioned URL of each JS entry, by key.
    let mut resolved: HashMap<&str, String> = HashMap::new();
    for (key, entry) in &lock.entries {
        if !entry.is_module() {
            continue;
        }
        let found = entry.file.strip_prefix("vendor/").and_then(|path| {
            let version = store.version_in(AssetDir::Vendor, path)?;
            Some((path, version))
        });
        let Some((path, version)) = found else {
            content.problems.push(ImportMapProblem::Missing {
                location: read.location.clone(),
                key: key.clone(),
                file: entry.file.clone(),
            });
            continue;
        };
        let url = url_of(AssetDir::Vendor, path);
        let versioned = format!("{url}?v={version}");
        content.imports.insert(url, versioned.clone());
        content
            .integrity
            .insert(versioned.clone(), entry.integrity.clone());
        resolved.insert(key, versioned);
    }
    for (name, key) in lock.import_names() {
        if let Some(url) = resolved.get(key.as_str()) {
            content.imports.insert(name, url.clone());
        }
    }
    content
}

/// The import map of the files the app serves now. [`AssetStore::import_map`] gives it.
#[derive(Debug)]
pub struct ImportMap {
    content: Content,
    text: String,
    csp_source: String,
}

impl ImportMap {
    pub(super) fn new(content: Content) -> Self {
        let json = serde_json::to_string_pretty(&content).unwrap_or_default();
        // Nothing in it may close the <script>: `<`, `>` and `&` are only ever inside strings.
        let json = json
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('&', "\\u0026");
        let text = format!("\n{json}\n");
        let digest = Sha256::digest(text.as_bytes());
        let csp_source = format!(
            "'sha256-{}'",
            base64::engine::general_purpose::STANDARD.encode(digest)
        );
        Self {
            content,
            text,
            csp_source,
        }
    }

    pub(super) fn content(&self) -> &Content {
        &self.content
    }

    /// The JSON inside `<script type="importmap">`, exactly as the page gets it.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// `'sha256-<base64>'`: the CSP source that lets this map run.
    pub fn csp_source(&self) -> &str {
        &self.csp_source
    }

    /// `csp` with this map's hash where it lets an inline script run, by the rules of
    /// [`csp_with_source`]. For a handler that sets its own `Content-Security-Policy` on a page
    /// with the map.
    pub fn add_to_csp(&self, csp: &str) -> String {
        csp_with_source(csp, &self.csp_source).unwrap_or_else(|| csp.to_string())
    }

    /// The URL an `import` of `specifier` loads: `chart.js` gives
    /// `/vendor/chart.js@4.4.9.js?v=…`.
    pub fn resolve(&self, specifier: &str) -> Option<&str> {
        self.content.imports.get(specifier).map(String::as_str)
    }

    /// The `sha384-…` the browser checks the file at `url` against.
    pub fn integrity(&self, url: &str) -> Option<&str> {
        self.content.integrity.get(url).map(String::as_str)
    }

    /// The names of packages in the map: `@hotwired/turbo`, `chart.js`.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.content
            .imports
            .keys()
            .map(String::as_str)
            .filter(|key| !key.starts_with('/'))
    }

    /// What keeps the map from being whole: an unreadable lock, a missing file.
    pub fn problems(&self) -> &[ImportMapProblem] {
        &self.content.problems
    }

    /// The `<script type="importmap">`, then a `modulepreload` for each of `preload`.
    pub fn html(&self, preload: &[String]) -> Result<String, String> {
        let mut html = format!(
            "<script type=\"importmap\" data-turbo-track=\"reload\">{}</script>",
            self.text
        );
        for name in preload {
            let Some(url) = self.resolve(name) else {
                return Err(self.unknown(name));
            };
            html.push_str("\n<link rel=\"modulepreload\" href=\"");
            html.push_str(&escape_attr(url));
            html.push('"');
            if let Some(integrity) = self.integrity(url) {
                html.push_str(" integrity=\"");
                html.push_str(&escape_attr(integrity));
                html.push('"');
            }
            html.push('>');
        }
        Ok(html)
    }

    fn unknown(&self, name: &str) -> String {
        let names: Vec<&str> = self.names().collect();
        if names.is_empty() {
            format!(
                "preload: \"{name}\" is not in the import map, which names no package; \
                 is web/vendor.lock there?"
            )
        } else {
            format!(
                "preload: \"{name}\" is not in the import map; it names {}",
                names.join(", ")
            )
        }
    }
}

fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `csp` with `source` (`'sha256-…'`) added where it lets an inline `<script>` run, or `None`
/// when nothing changes. In each policy of the header:
///
/// - in `script-src-elem` and in `script-src`, the ones that exist;
/// - with no `script-src`, in a new `script-src` with the sources of `default-src`, which then
///   rules scripts the same way plus `source`;
/// - with neither, nowhere: the policy does not restrict scripts.
///
/// A directive that already lets inline scripts run (`'unsafe-inline'` without a nonce, a hash or
/// `'strict-dynamic'`) stays as it is: a hash there would turn `'unsafe-inline'` off and stop the
/// inline scripts the page relies on, and the map runs anyway.
pub fn csp_with_source(csp: &str, source: &str) -> Option<String> {
    let mut changed = false;
    let policies: Vec<String> = csp
        .split(',')
        .map(|policy| match policy_with_source(policy, source) {
            Some(updated) => {
                changed = true;
                updated
            }
            None => policy.to_string(),
        })
        .collect();
    changed.then(|| policies.join(","))
}

fn policy_with_source(policy: &str, source: &str) -> Option<String> {
    let mut directives: Vec<String> = policy.split(';').map(str::to_string).collect();
    // Only the first of a repeated directive counts.
    let find = |directives: &[String], name: &str| {
        directives.iter().position(|directive| {
            directive
                .split_whitespace()
                .next()
                .is_some_and(|found| found.eq_ignore_ascii_case(name))
        })
    };
    let mut changed = false;
    let script = find(&directives, "script-src");
    for index in [find(&directives, "script-src-elem"), script]
        .into_iter()
        .flatten()
    {
        if let Some(updated) = directive_with_source(&directives[index], source) {
            directives[index] = updated;
            changed = true;
        }
    }
    if script.is_none()
        && let Some(default) = find(&directives, "default-src")
    {
        let sources: Vec<&str> = directives[default].split_whitespace().skip(1).collect();
        if !allows_inline(&sources) {
            let kept: Vec<&str> = sources
                .into_iter()
                .filter(|s| !s.eq_ignore_ascii_case("'none'"))
                .chain([source])
                .collect();
            directives.insert(default + 1, format!(" script-src {}", kept.join(" ")));
            changed = true;
        }
    }
    changed.then(|| directives.join(";"))
}

fn directive_with_source(directive: &str, source: &str) -> Option<String> {
    let mut words = directive.split_whitespace();
    let name = words.next()?;
    let sources: Vec<&str> = words.collect();
    if allows_inline(&sources) || sources.contains(&source) {
        return None;
    }
    let leading = &directive[..directive.len() - directive.trim_start().len()];
    let kept: Vec<&str> = sources
        .into_iter()
        .filter(|s| !s.eq_ignore_ascii_case("'none'"))
        .chain([source])
        .collect();
    Some(format!("{leading}{name} {}", kept.join(" ")))
}

/// Whether these sources let any inline script run: `'unsafe-inline'`, which a nonce, a hash or
/// `'strict-dynamic'` would turn off.
fn allows_inline(sources: &[&str]) -> bool {
    let has = |wanted: &str| sources.iter().any(|s| s.eq_ignore_ascii_case(wanted));
    let lowered: Vec<String> = sources.iter().map(|s| s.to_ascii_lowercase()).collect();
    has("'unsafe-inline'")
        && !has("'strict-dynamic'")
        && !lowered.iter().any(|s| {
            s.starts_with("'nonce-")
                || s.starts_with("'sha256-")
                || s.starts_with("'sha384-")
                || s.starts_with("'sha512-")
        })
}

/// The import map of one request, built the first time the page or the CSP needs it.
#[derive(Clone, Debug, Default)]
pub(crate) struct RequestImportMap(Arc<OnceLock<Arc<ImportMap>>>);

thread_local! {
    /// The request whose page is rendering on this thread.
    static RENDERING: RefCell<Option<RequestImportMap>> = const { RefCell::new(None) };
}

impl RequestImportMap {
    fn get_or_build(&self, store: &AssetStore) -> Arc<ImportMap> {
        self.0.get_or_init(|| store.import_map()).clone()
    }

    fn built(&self) -> Option<Arc<ImportMap>> {
        self.0.get().cloned()
    }

    /// Run `render` with this request's map as the one `importmap()` writes. Rendering is
    /// synchronous, so the map stays with the thread for exactly that long.
    pub(crate) fn during<R>(&self, render: impl FnOnce() -> R) -> R {
        struct Restore(Option<RequestImportMap>);
        impl Drop for Restore {
            fn drop(&mut self) {
                let previous = self.0.take();
                RENDERING.with(|current| *current.borrow_mut() = previous);
            }
        }
        let previous = RENDERING.with(|current| current.borrow_mut().replace(self.clone()));
        let _restore = Restore(previous);
        render()
    }
}

/// The map `importmap()` writes now: the request's, or else the store's.
fn for_this_render(store: &AssetStore) -> Arc<ImportMap> {
    let request = RENDERING.with(|current| current.borrow().clone());
    match request {
        Some(request) => request.get_or_build(store),
        None => store.import_map(),
    }
}

fn template_error(problem: impl fmt::Display) -> Error {
    Error::new(
        ErrorKind::InvalidOperation,
        format!("importmap(): {problem}"),
    )
}

/// `importmap(preload=["@hotwired/turbo"])`: the `<script type="importmap">` and a
/// `modulepreload` for each name of `preload`.
///
/// - A name not in the map, a lock that does not read, or a lock entry without its file is an
///   error.
/// - Without a store (a renderer made outside `RwfwApp`), it writes nothing.
pub(crate) fn importmap_function(
    store: Option<Arc<AssetStore>>,
) -> impl Fn(&State, Kwargs) -> Result<Value, Error> + Send + Sync + 'static {
    move |_state: &State, kwargs: Kwargs| {
        let preload: Vec<String> = kwargs
            .get::<Option<Vec<String>>>("preload")?
            .unwrap_or_default();
        kwargs.assert_all_used()?;
        let Some(store) = &store else {
            return Ok(Value::from_safe_string(String::new()));
        };
        let map = for_this_render(store);
        if let Some(problem) = map.problems().first() {
            return Err(template_error(problem));
        }
        map.html(&preload)
            .map(Value::from_safe_string)
            .map_err(template_error)
    }
}

/// The check at boot, when a template calls `importmap()`: the lock reads, and `/vendor` serves
/// each JS file it names.
pub(crate) fn check(store: &AssetStore) -> Result<(), ImportMapCheckError> {
    let map = store.import_map();
    if map.problems().is_empty() {
        Ok(())
    } else {
        Err(ImportMapCheckError {
            problems: map.problems().to_vec(),
        })
    }
}

fn is_html(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .trim_start()
                .get(..9)
                .is_some_and(|start| start.eq_ignore_ascii_case("text/html"))
        })
}

/// Put the hash of the import map in the `Content-Security-Policy` of every HTML response whose
/// page has the map, or of every HTML response when `layouts_use_it` (a template calls
/// `importmap()`): `csp` with the hash, by the rules of [`csp_with_source`]. A response that
/// already has the header keeps it.
///
/// Add it inside the security headers, which then leave the header alone.
pub(crate) fn csp_layer<S>(
    router: Router<S>,
    store: Arc<AssetStore>,
    csp: String,
    layouts_use_it: bool,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router.layer(axum::middleware::from_fn(
        move |mut request: Request, next: Next| {
            let store = store.clone();
            let csp = csp.clone();
            async move {
                let map = RequestImportMap::default();
                request.extensions_mut().insert(map.clone());
                let mut response = next.run(request).await;
                add_csp(&mut response, &map, &store, &csp, layouts_use_it);
                response
            }
        },
    ))
}

/// The tail of [`csp_layer`]: the hash of `map` in the `Content-Security-Policy` of an HTML
/// `response` that has none. The error pages call it too, since they render outside that layer.
pub(crate) fn add_csp(
    response: &mut axum::response::Response,
    map: &RequestImportMap,
    store: &AssetStore,
    csp: &str,
    layouts_use_it: bool,
) {
    if response.headers().contains_key(CONTENT_SECURITY_POLICY) || !is_html(response.headers()) {
        return;
    }
    let map = match map.built() {
        Some(map) => map,
        None if layouts_use_it => map.get_or_build(store),
        None => return,
    };
    if let Some(value) =
        csp_with_source(csp, map.csp_source()).and_then(|csp| HeaderValue::from_str(&csp).ok())
    {
        response
            .headers_mut()
            .insert(CONTENT_SECURITY_POLICY, value);
    }
}

#[cfg(test)]
mod tests {
    use super::super::lock::tests::RWFW_APP_LOCK;
    use super::super::tests::{temp_web, write};
    use super::*;
    use crate::view::AssetEmbed;
    use std::borrow::Cow;

    const STRICT: &str = crate::config::STRICT_CONTENT_SECURITY_POLICY;
    const LEGACY: &str = crate::config::LEGACY_CONTENT_SECURITY_POLICY;
    const HASH: &str = "'sha256-abc'";

    fn sri(content: &str) -> String {
        use sha2::Sha384;
        format!(
            "sha384-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha384::digest(content.as_bytes()))
        )
    }

    fn version(content: &str) -> String {
        super::super::version_of(content.as_bytes())
    }

    /// A `web/` with the rwfw-app lock, the two vendored files and three controllers.
    fn rwfw_app_web() -> std::path::PathBuf {
        let web = temp_web();
        write(&web, "vendor.lock", RWFW_APP_LOCK);
        write(&web, "vendor/turbo.min.js", "turbo");
        write(&web, "vendor/stimulus.min.js", "stimulus");
        write(&web, "assets/boot.js", "boot");
        write(&web, "assets/controllers/hello.mjs", "hello");
        write(&web, "assets/app.css", "css");
        web
    }

    #[test]
    fn the_map_of_the_rwfw_app_lock() {
        let web = rwfw_app_web();
        let store = AssetStore::new(None, Some(web), None);
        let map = store.import_map();
        assert!(map.problems().is_empty(), "{:?}", map.problems());
        let turbo = format!("/vendor/turbo.min.js?v={}", version("turbo"));
        let stimulus = format!("/vendor/stimulus.min.js?v={}", version("stimulus"));
        let expected = format!(
            r#"
{{
  "imports": {{
    "/assets/boot.js": "/assets/boot.js?v={boot}",
    "/assets/controllers/hello.mjs": "/assets/controllers/hello.mjs?v={hello}",
    "/vendor/stimulus.min.js": "{stimulus}",
    "/vendor/turbo.min.js": "{turbo}",
    "@hotwired/stimulus": "{stimulus}",
    "@hotwired/stimulus/dist/stimulus.js": "{stimulus}",
    "@hotwired/turbo": "{turbo}",
    "@hotwired/turbo/dist/turbo.es2017-esm.js": "{turbo}"
  }},
  "integrity": {{
    "{stimulus}": "sha384-Z9ISq680E84zQ7uFT7Pw8g/TlnoyCUECFycQz5aZs9IlrNFR56FhXoVi5U7bVi+l",
    "{turbo}": "sha384-NI8CHsRkv24yLcjakziHOUy0OgIw7LgwYbPOqGKuor2vpEPx5JrJOBoVjXzDrubd"
  }}
}}
"#,
            boot = version("boot"),
            hello = version("hello"),
        );
        assert_eq!(map.text(), expected);
        let digest = Sha256::digest(expected.as_bytes());
        assert_eq!(
            map.csp_source(),
            format!(
                "'sha256-{}'",
                base64::engine::general_purpose::STANDARD.encode(digest)
            )
        );
        assert_eq!(map.resolve("@hotwired/turbo"), Some(turbo.as_str()));
        let names: Vec<&str> = map.names().collect();
        assert_eq!(
            names,
            [
                "@hotwired/stimulus",
                "@hotwired/stimulus/dist/stimulus.js",
                "@hotwired/turbo",
                "@hotwired/turbo/dist/turbo.es2017-esm.js"
            ]
        );
    }

    #[test]
    fn the_same_files_give_the_same_map_and_a_change_a_new_one() {
        let web = rwfw_app_web();
        let store = AssetStore::new(None, Some(web.clone()), None);
        let first = store.import_map();
        let again = store.import_map();
        assert!(Arc::ptr_eq(&first, &again));
        let other = AssetStore::new(None, Some(web.clone()), None).import_map();
        assert_eq!(first.text(), other.text());
        assert_eq!(first.csp_source(), other.csp_source());

        write(&web, "assets/boot.js", "boot, edited");
        let changed = store.import_map();
        assert_ne!(changed.text(), first.text());
        assert_ne!(changed.csp_source(), first.csp_source());
        write(&web, "assets/new.js", "new");
        assert!(store.import_map().resolve("/assets/new.js").is_some());
    }

    #[test]
    fn a_vendored_esm_build_and_its_dependency() {
        let web = temp_web();
        let chart = "import '/vendor/@kurkle/color@0.3.4.js'";
        let color = "export const color = 1";
        write(
            &web,
            "vendor.lock",
            &format!(
                r#"
["chart.js"]
version = "4.4.9"
file = "vendor/chart.js@4.4.9.js"
source = "https://cdn.jsdelivr.net/npm/chart.js@4.4.9/+esm"
integrity = "{}"
requires = ["@kurkle/color@0.3.4"]

["flatpickr/dist/flatpickr.min.css"]
version = "4.6.13"
file = "vendor/flatpickr@4.6.13/dist/flatpickr.min.css"
source = "https://cdn.jsdelivr.net/npm/flatpickr@4.6.13/dist/flatpickr.min.css"
integrity = "sha384-css"

["@kurkle/color@0.3.4"]
version = "0.3.4"
file = "vendor/@kurkle/color@0.3.4.js"
source = "https://cdn.jsdelivr.net/npm/@kurkle/color@0.3.4/+esm"
integrity = "{}"
dependency = true
"#,
                sri(chart),
                sri(color)
            ),
        );
        write(&web, "vendor/chart.js@4.4.9.js", chart);
        write(&web, "vendor/@kurkle/color@0.3.4.js", color);
        write(
            &web,
            "vendor/flatpickr@4.6.13/dist/flatpickr.min.css",
            "css",
        );
        // Not in the lock: it stays out of the map.
        write(&web, "vendor/app_bg.js", "wasm glue");
        let map = AssetStore::new(None, Some(web), None).import_map();
        assert!(map.problems().is_empty(), "{:?}", map.problems());

        let chart_url = format!("/vendor/chart.js@4.4.9.js?v={}", version(chart));
        let color_url = format!("/vendor/@kurkle/color@0.3.4.js?v={}", version(color));
        assert_eq!(map.resolve("chart.js"), Some(chart_url.as_str()));
        assert_eq!(
            map.resolve("/vendor/@kurkle/color@0.3.4.js"),
            Some(color_url.as_str())
        );
        assert_eq!(map.integrity(&chart_url), Some(sri(chart).as_str()));
        assert_eq!(map.integrity(&color_url), Some(sri(color).as_str()));
        assert_eq!(map.resolve("@kurkle/color"), None);
        assert_eq!(map.names().collect::<Vec<_>>(), ["chart.js"]);
        assert!(!map.text().contains("flatpickr"));
        assert!(!map.text().contains("app_bg"));
    }

    #[test]
    fn without_a_lock_the_map_has_the_assets_only() {
        let web = temp_web();
        write(&web, "assets/boot.js", "boot");
        let map = AssetStore::new(None, Some(web), None).import_map();
        assert!(map.problems().is_empty());
        assert_eq!(map.names().count(), 0);
        assert!(map.resolve("/assets/boot.js").is_some());
        assert!(!map.text().contains("integrity"));
    }

    #[test]
    fn the_json_escapes_what_could_close_the_script() {
        let web = temp_web();
        write(&web, "assets/a<b>&c.js", "x");
        let map = AssetStore::new(None, Some(web), None).import_map();
        assert!(!map.text().contains('<'), "{}", map.text());
        assert!(!map.text().contains('>'), "{}", map.text());
        assert!(!map.text().contains('&'), "{}", map.text());
        assert!(map.text().contains("a%3Cb%3E\\u0026c.js"), "{}", map.text());
        let json: serde_json::Value = serde_json::from_str(map.text()).unwrap();
        assert!(json["imports"]["/assets/a%3Cb%3E&c.js"].is_string());
    }

    #[test]
    fn paths_are_written_as_the_url_parser_writes_them() {
        // `@` and `+` stay; a space is encoded, as in the URL an import of the path resolves to.
        assert_eq!(
            url_of(AssetDir::Vendor, "@kurkle/color@0.3.4+x.js"),
            "/vendor/@kurkle/color@0.3.4+x.js"
        );
        assert_eq!(
            url_of(AssetDir::Assets, "my file.js"),
            "/assets/my%20file.js"
        );
    }

    #[test]
    fn a_broken_lock_and_a_missing_file_are_problems() {
        let web = rwfw_app_web();
        std::fs::remove_file(web.join("vendor/stimulus.min.js")).unwrap();
        let store = AssetStore::new(None, Some(web.clone()), None);
        let error = check(&store).unwrap_err();
        let location = crate::view::display_path(&web.join("vendor.lock"));
        assert_eq!(
            error.to_string(),
            format!(
                "import map check failed: 1 file to fix\n  {location} [stimulus]\n      \
                 vendor/stimulus.min.js is not in web/vendor; run `rwfw vendor verify`"
            )
        );
        // The rest of the map is still there.
        assert!(store.import_map().resolve("@hotwired/turbo").is_some());

        write(&web, "vendor.lock", "[turbo]\nversion = \"1\"\n");
        let error = check(&store).unwrap_err().to_string();
        assert!(
            error.starts_with(&format!(
                "import map check failed\n  {location} does not read\n      "
            )),
            "{error}"
        );
        assert!(error.contains("[turbo] has no `file`"), "{error}");
    }

    fn embed() -> AssetEmbed {
        AssetEmbed::new(
            |path| match path {
                "turbo.min.js" => Some(Cow::Borrowed(&b"turbo"[..])),
                "stimulus.min.js" => Some(Cow::Borrowed(&b"stimulus"[..])),
                _ => None,
            },
            |path| match path {
                "boot.js" => Some(Cow::Borrowed(&b"boot"[..])),
                "controllers/hello.mjs" => Some(Cow::Borrowed(&b"hello"[..])),
                "app.css" => Some(Cow::Borrowed(&b"css"[..])),
                _ => None,
            },
        )
        .with_vendor_lock(RWFW_APP_LOCK)
        .with_asset_list(|| {
            vec![
                Cow::Borrowed("app.css"),
                Cow::Borrowed("boot.js"),
                Cow::Borrowed("controllers/hello.mjs"),
            ]
        })
    }

    #[test]
    fn the_embed_alone_gives_the_same_map() {
        let from_disk = AssetStore::new(None, Some(rwfw_app_web()), None).import_map();
        let from_embed = AssetStore::new(None, None, Some(embed())).import_map();
        assert_eq!(from_embed.text(), from_disk.text());
        // A web root without a lock falls back to the embedded one.
        let empty = temp_web();
        let mixed = AssetStore::new(None, Some(empty), Some(embed())).import_map();
        assert_eq!(mixed.text(), from_disk.text());
    }

    #[test]
    fn preload_links_the_url_the_import_resolves_to() {
        let map = AssetStore::new(None, Some(rwfw_app_web()), None).import_map();
        let html = map
            .html(&["@hotwired/turbo".into(), "/assets/boot.js".into()])
            .unwrap();
        let turbo = map.resolve("@hotwired/turbo").unwrap();
        let boot = map.resolve("/assets/boot.js").unwrap();
        assert_eq!(
            html,
            format!(
                "<script type=\"importmap\" data-turbo-track=\"reload\">{}</script>\n\
                 <link rel=\"modulepreload\" href=\"{turbo}\" integrity=\"sha384-NI8CHsRkv24yLcjakziHOUy0OgIw7LgwYbPOqGKuor2vpEPx5JrJOBoVjXzDrubd\">\n\
                 <link rel=\"modulepreload\" href=\"{boot}\">",
                map.text()
            )
        );
        let error = map.html(&["chart.js".into()]).unwrap_err();
        assert_eq!(
            error,
            "preload: \"chart.js\" is not in the import map; it names @hotwired/stimulus, \
             @hotwired/stimulus/dist/stimulus.js, @hotwired/turbo, \
             @hotwired/turbo/dist/turbo.es2017-esm.js"
        );
    }

    fn render(store: Option<AssetStore>, source: &str) -> Result<String, Error> {
        let mut env = minijinja::Environment::new();
        env.add_function("importmap", importmap_function(store.map(Arc::new)));
        env.render_named_str("page.html.j2", source, minijinja::context! {})
    }

    #[test]
    fn the_template_function() {
        let web = rwfw_app_web();
        let html = render(
            Some(AssetStore::new(None, Some(web.clone()), None)),
            "{{ importmap(preload=['@hotwired/stimulus']) }}",
        )
        .unwrap();
        assert!(html.starts_with("<script type=\"importmap\" data-turbo-track=\"reload\">\n{"));
        assert!(html.contains("<link rel=\"modulepreload\" href=\"/vendor/stimulus.min.js?v="));
        assert!(!html.contains("&quot;"), "{html}");

        let plain = render(
            Some(AssetStore::new(None, Some(web.clone()), None)),
            "{{ importmap() }}",
        )
        .unwrap();
        assert!(plain.ends_with("</script>"), "{plain}");

        let error = render(
            Some(AssetStore::new(None, Some(web.clone()), None)),
            "{{ importmap(preload=['nope']) }}",
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("importmap(): preload: \"nope\" is not in the import map"),
            "{error}"
        );
        let error = render(
            Some(AssetStore::new(None, Some(web.clone()), None)),
            "{{ importmap(other=1) }}",
        )
        .unwrap_err();
        assert!(error.to_string().contains("other"), "{error}");

        std::fs::remove_file(web.join("vendor/turbo.min.js")).unwrap();
        let error = render(
            Some(AssetStore::new(None, Some(web), None)),
            "{{ importmap() }}",
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("[turbo]: vendor/turbo.min.js is not in web/vendor"),
            "{error}"
        );

        assert_eq!(render(None, "{{ importmap(preload=['x']) }}").unwrap(), "");
    }

    #[test]
    fn a_render_uses_the_map_of_its_request() {
        let web = rwfw_app_web();
        let store = Arc::new(AssetStore::new(None, Some(web.clone()), None));
        let request = RequestImportMap::default();
        let before = request.get_or_build(&store);
        // The file changes after the request built its map: the page still gets that map.
        write(&web, "assets/boot.js", "boot, edited");
        let mut env = minijinja::Environment::new();
        env.add_function("importmap", importmap_function(Some(store.clone())));
        let html = request
            .during(|| {
                env.render_named_str("page.html.j2", "{{ importmap() }}", minijinja::context! {})
            })
            .unwrap();
        assert!(html.contains(before.text()));
        // Outside the request, the current files.
        let now = env
            .render_named_str("page.html.j2", "{{ importmap() }}", minijinja::context! {})
            .unwrap();
        assert!(!now.contains(before.text()));
        assert!(now.contains(store.import_map().text()));
    }

    #[test]
    fn the_hash_goes_in_script_src() {
        assert_eq!(
            csp_with_source(STRICT, HASH).unwrap(),
            STRICT.replace("script-src 'self'", "script-src 'self' 'sha256-abc'")
        );
        assert_eq!(
            csp_with_source("script-src-elem 'self'; script-src 'self'", HASH).unwrap(),
            "script-src-elem 'self' 'sha256-abc'; script-src 'self' 'sha256-abc'"
        );
        // Only default-src: a script-src with its sources, and the hash.
        assert_eq!(
            csp_with_source("default-src 'self' https://cdn.example; img-src *", HASH).unwrap(),
            "default-src 'self' https://cdn.example; script-src 'self' https://cdn.example 'sha256-abc'; img-src *"
        );
        assert_eq!(
            csp_with_source("default-src 'none';", HASH).unwrap(),
            "default-src 'none'; script-src 'sha256-abc';"
        );
        // Neither: the policy does not restrict scripts.
        assert_eq!(
            csp_with_source("img-src 'self'; frame-ancestors 'none'", HASH),
            None
        );
        // Case and spacing as written.
        assert_eq!(
            csp_with_source("Default-Src 'self' ;  SCRIPT-SRC   'self'  ", HASH).unwrap(),
            "Default-Src 'self' ;  SCRIPT-SRC 'self' 'sha256-abc'"
        );
        // 'none' goes when the hash comes.
        assert_eq!(
            csp_with_source("script-src 'none'", HASH).unwrap(),
            "script-src 'sha256-abc'"
        );
        // Already there.
        assert_eq!(
            csp_with_source("script-src 'self' 'sha256-abc'", HASH),
            None
        );
        // Each policy of a list.
        assert_eq!(
            csp_with_source("script-src 'self', script-src 'self' https://x", HASH).unwrap(),
            "script-src 'self' 'sha256-abc', script-src 'self' https://x 'sha256-abc'"
        );
    }

    #[test]
    fn a_policy_that_allows_inline_scripts_stays_as_it_is() {
        assert_eq!(csp_with_source(LEGACY, HASH), None);
        assert_eq!(
            csp_with_source("default-src 'self' 'unsafe-inline'", HASH),
            None
        );
        assert_eq!(
            csp_with_source("script-src 'self' 'UNSAFE-INLINE'", HASH),
            None
        );
        // With a nonce or a hash, 'unsafe-inline' is off already: the hash goes in.
        assert_eq!(
            csp_with_source("script-src 'self' 'unsafe-inline' 'nonce-x'", HASH).unwrap(),
            "script-src 'self' 'unsafe-inline' 'nonce-x' 'sha256-abc'"
        );
        // Only the directive that allows inline scripts stays.
        assert_eq!(
            csp_with_source(
                "script-src-elem 'self'; script-src 'self' 'unsafe-inline'",
                HASH
            )
            .unwrap(),
            "script-src-elem 'self' 'sha256-abc'; script-src 'self' 'unsafe-inline'"
        );
        let map = AssetStore::new(None, Some(rwfw_app_web()), None).import_map();
        assert_eq!(map.add_to_csp(LEGACY), LEGACY);
        assert!(map.add_to_csp(STRICT).contains(map.csp_source()));
    }

    #[test]
    fn only_html_counts() {
        let mut headers = HeaderMap::new();
        assert!(!is_html(&headers));
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        assert!(is_html(&headers));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("TEXT/HTML"));
        assert!(is_html(&headers));
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/vnd.turbo-stream.html"),
        );
        assert!(!is_html(&headers));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        assert!(!is_html(&headers));
    }
}
