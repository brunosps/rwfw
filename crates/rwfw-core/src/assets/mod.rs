//! The files under `/assets` and `/vendor`.
//!
//! [`AssetStore`] finds a file the same way for every use: the request handlers, the `asset()`
//! template function and the check at boot.
//!
//! - `/assets/<path>`: the disk overlay (`<exe>/web/assets`), then the app web root
//!   (`web/assets`), then the embedded baseline.
//! - `/vendor/<path>`: the app web root (`web/vendor`), then the embedded baseline. The overlay
//!   cannot replace a vendored file.
//!
//! A file's version is the first 16 hex digits of the SHA-256 of its content. It is the `ETag` of
//! every response, and the `v` that `asset()` and the import map put in the URL. A request whose
//! `v` is the current version is cached for a year as immutable. Any other request gets
//! `no-cache`: the browser asks again with the `ETag` and gets a `304` when the file has not
//! changed.
//!
//! [`AssetStore::import_map`] builds the import map of `importmap()` from `web/vendor.lock` and the
//! JS of `/assets` (the [`importmap`] module).

mod check;
pub mod importmap;
pub mod lock;
mod template;

pub(crate) use check::check;
pub use check::{AssetCheckError, AssetProblem};
pub use importmap::{ImportMap, ImportMapCheckError, ImportMapProblem, csp_with_source};
pub(crate) use template::asset_function;

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

use crate::view::{AssetEmbed, safe_join, sanitize};

/// The `Cache-Control` of a response whose `v` is the file's version.
pub const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// The `Cache-Control` of every other response: the browser keeps the file and asks again with
/// the `ETag` before it uses it.
pub const REVALIDATE: &str = "no-cache";

/// The folder a path is under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AssetDir {
    /// `/assets`: the app's CSS, JS and images.
    Assets,
    /// `/vendor`: vendored JS, locked by `integrity`.
    Vendor,
}

impl AssetDir {
    fn folder(self) -> &'static str {
        match self {
            Self::Assets => "assets",
            Self::Vendor => "vendor",
        }
    }
}

/// What tells a file on disk changed without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }

    fn read(file: &Path) -> Option<Self> {
        std::fs::metadata(file).ok().map(|meta| Self::of(&meta))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Disk(PathBuf),
    Embed(AssetDir, String),
}

struct Cached {
    /// `None` for a file of the embed, which does not change while the process runs.
    stamp: Option<Stamp>,
    version: String,
}

/// Where a request found its file.
enum Located {
    Disk {
        file: PathBuf,
        stamp: Stamp,
    },
    /// The embed may still not have it: only reading it tells.
    Embed {
        dir: AssetDir,
        path: String,
    },
}

impl Located {
    fn key(&self) -> (Key, Option<Stamp>) {
        match self {
            Self::Disk { file, stamp } => (Key::Disk(file.clone()), Some(*stamp)),
            Self::Embed { dir, path } => (Key::Embed(*dir, path.clone()), None),
        }
    }
}

/// Where the `vendor.lock` the import map reads comes from, and how it was when read.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LockOrigin {
    Disk(PathBuf, Stamp),
    Embed,
}

/// The `vendor.lock` as last read.
#[derive(Clone, Debug)]
pub(crate) struct LockRead {
    /// Where it is, for messages: `crates/app/web/vendor.lock`.
    pub location: String,
    /// The lock, or why it does not read.
    pub lock: Result<Arc<lock::Lock>, String>,
}

/// Finds the files of `/assets` and `/vendor` and serves them with their version. Built by
/// `RwfwApp::build`, kept in `AppState::assets`.
pub struct AssetStore {
    overlay_root: Option<PathBuf>,
    web_root: Option<PathBuf>,
    embed: Option<AssetEmbed>,
    /// The version of each file read so far. A file on disk is read again when its size or its
    /// modification time changes.
    versions: Mutex<HashMap<Key, Cached>>,
    /// The `vendor.lock` as last read, read again when it changes on disk.
    lock: Mutex<Option<(LockOrigin, LockRead)>>,
    /// The import map as last built, built again when what it holds changes.
    import_map: Mutex<Option<Arc<ImportMap>>>,
}

impl std::fmt::Debug for AssetStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssetStore")
            .field("overlay_root", &self.overlay_root)
            .field("web_root", &self.web_root)
            .field("embed", &self.embed.is_some())
            .finish()
    }
}

impl AssetStore {
    /// `overlay_root` and `web_root` are `web/` folders: the store looks in their `assets/` and
    /// `vendor/`.
    pub fn new(
        overlay_root: Option<PathBuf>,
        web_root: Option<PathBuf>,
        embed: Option<AssetEmbed>,
    ) -> Self {
        Self {
            overlay_root,
            web_root,
            embed,
            versions: Mutex::new(HashMap::new()),
            lock: Mutex::new(None),
            import_map: Mutex::new(None),
        }
    }

    /// The import map of the files served now: every JS file of `web/vendor.lock` and of
    /// `/assets` mapped to its URL with `?v=`, the names of the packages the app vendored, and
    /// their `integrity`. Built again when a file changes; the same files give the same map.
    ///
    /// A handler that sets its own `Content-Security-Policy` on a page with `importmap()` adds
    /// the map's hash with [`ImportMap::add_to_csp`].
    pub fn import_map(&self) -> Arc<ImportMap> {
        let content = importmap::content(self);
        let mut last = self
            .import_map
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(map) = last.as_ref()
            && map.content() == &content
        {
            return map.clone();
        }
        let map = Arc::new(ImportMap::new(content));
        *last = Some(map.clone());
        map
    }

    /// The `vendor.lock`: the web root's, or else the embed's. `None` when neither has one.
    pub(crate) fn vendor_lock(&self) -> Option<LockRead> {
        let disk = self.web_root.as_ref().and_then(|web| {
            let file = web.join("vendor.lock");
            let meta = std::fs::metadata(&file)
                .ok()
                .filter(|meta| meta.is_file())?;
            Some((file, Stamp::of(&meta)))
        });
        let origin = match &disk {
            Some((file, stamp)) => LockOrigin::Disk(file.clone(), *stamp),
            None if self.embed.as_ref()?.vendor_lock().is_some() => LockOrigin::Embed,
            None => return None,
        };
        let mut last = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((read_from, read)) = last.as_ref()
            && *read_from == origin
        {
            return Some(read.clone());
        }
        let read = match &disk {
            Some((file, _)) => LockRead {
                location: crate::view::display_path(file),
                lock: std::fs::read_to_string(file)
                    .map_err(|error| format!("could not read it: {error}"))
                    .and_then(|text| parse_lock(&text)),
            },
            None => LockRead {
                location: "vendor.lock (embedded)".to_string(),
                lock: parse_lock(self.embed.as_ref()?.vendor_lock()?),
            },
        };
        *last = Some((origin, read.clone()));
        Some(read)
    }

    /// The version of the file `/assets/<path>` serves, or `None` when there is no such file.
    pub fn version(&self, path: &str) -> Option<String> {
        self.version_in(AssetDir::Assets, path)
    }

    /// The version of the file `/<dir>/<path>` serves, or `None` when there is no such file.
    pub fn version_in(&self, dir: AssetDir, path: &str) -> Option<String> {
        let located = self.locate(dir, path)?;
        self.cached(&located)
            .or_else(|| self.load(&located).map(|(_, version)| version))
    }

    /// The response to `GET /<dir>/<path>?<query>`:
    ///
    /// - `404` when there is no such file;
    /// - `304`, without a body, when `If-None-Match` names the file's version;
    /// - otherwise the file, with its `Content-Type`.
    ///
    /// Every found file carries its `ETag`. The `Cache-Control` is [`IMMUTABLE`] for a request
    /// whose `v` is the version, and [`REVALIDATE`] for anything else: an old `v`, or no `v`.
    pub fn respond(
        &self,
        dir: AssetDir,
        path: &str,
        query: Option<&str>,
        request: &HeaderMap,
    ) -> Response {
        let Some(located) = self.locate(dir, path) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let wanted = requested_version(query);
        if let Some(version) = self.cached(&located)
            && etag_matches(request, &version)
        {
            return not_modified(&version, wanted);
        }
        let Some((bytes, version)) = self.load(&located) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if etag_matches(request, &version) {
            return not_modified(&version, wanted);
        }
        let mut headers = cache_headers(&version, wanted);
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(mime.as_ref())
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
        );
        (headers, Body::from(bytes)).into_response()
    }

    /// The folders on disk a path under `dir` is looked for in, in order.
    fn disk_folders(&self, dir: AssetDir) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        if dir == AssetDir::Assets
            && let Some(overlay) = &self.overlay_root
        {
            folders.push(overlay.join("assets"));
        }
        if let Some(web) = &self.web_root {
            folders.push(web.join(dir.folder()));
        }
        folders
    }

    fn locate(&self, dir: AssetDir, path: &str) -> Option<Located> {
        let path = sanitize(path)?;
        for folder in self.disk_folders(dir) {
            if let Some(file) = safe_join(&folder, &path)
                && let Ok(meta) = std::fs::metadata(&file)
                && meta.is_file()
            {
                return Some(Located::Disk {
                    file,
                    stamp: Stamp::of(&meta),
                });
            }
        }
        self.embed.as_ref().map(|_| Located::Embed { dir, path })
    }

    fn cached(&self, located: &Located) -> Option<String> {
        let (key, stamp) = located.key();
        let versions = self.versions.lock().unwrap_or_else(PoisonError::into_inner);
        versions
            .get(&key)
            .filter(|cached| cached.stamp == stamp)
            .map(|cached| cached.version.clone())
    }

    fn remember(&self, located: &Located, version: &str) {
        let (key, stamp) = located.key();
        let mut versions = self.versions.lock().unwrap_or_else(PoisonError::into_inner);
        versions.insert(
            key,
            Cached {
                stamp,
                version: version.to_string(),
            },
        );
    }

    /// The file's content and the version of that content.
    fn load(&self, located: &Located) -> Option<(Cow<'static, [u8]>, String)> {
        let bytes: Cow<'static, [u8]> = match located {
            Located::Disk { file, stamp } => {
                let bytes = std::fs::read(file).ok()?;
                if Stamp::read(file) != Some(*stamp) {
                    // It changed while it was read: version what was read, and keep nothing.
                    let version = version_of(&bytes);
                    return Some((bytes.into(), version));
                }
                bytes.into()
            }
            Located::Embed { dir, path } => {
                let embed = self.embed.as_ref()?;
                match dir {
                    AssetDir::Assets => embed.asset(path),
                    AssetDir::Vendor => embed.vendor(path),
                }?
            }
        };
        let version = match self.cached(located) {
            Some(version) => version,
            None => {
                let version = version_of(&bytes);
                self.remember(located, &version);
                version
            }
        };
        Some((bytes, version))
    }

    /// The files `/assets` serves, as paths under it: those of the `assets/` folders on disk, and
    /// those of the embed when it can list them.
    pub(crate) fn asset_paths(&self) -> Vec<String> {
        let mut paths = Vec::new();
        for folder in self.disk_folders(AssetDir::Assets) {
            collect_files(&folder, "", 0, &mut paths);
        }
        if let Some(embed) = &self.embed {
            paths.extend(embed.asset_paths());
        }
        paths.sort();
        paths.dedup();
        paths
    }
}

fn collect_files(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if path.is_dir() {
            if depth < 8 {
                collect_files(&path, &format!("{prefix}{name}/"), depth + 1, out);
            }
        } else if path.is_file() {
            out.push(format!("{prefix}{name}"));
        }
    }
}

fn parse_lock(text: &str) -> Result<Arc<lock::Lock>, String> {
    lock::Lock::parse(text)
        .map(Arc::new)
        .map_err(|error| format!("{error:#}"))
}

/// The first 16 hex digits of the SHA-256 of `bytes`.
pub(crate) fn version_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A file compiled into rwfw (`/__rwfw/assets/{file}`), answered as [`AssetStore::respond`]
/// answers one of the app's: `ETag`, `304`, and [`IMMUTABLE`] when the `v` is the version.
pub(crate) fn respond_static(
    bytes: &'static [u8],
    version: &str,
    mime: &'static str,
    query: Option<&str>,
    request: &HeaderMap,
) -> Response {
    let wanted = requested_version(query);
    if etag_matches(request, version) {
        return not_modified(version, wanted);
    }
    let mut headers = cache_headers(version, wanted);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    (headers, Body::from(bytes)).into_response()
}

/// The `v` of a query string.
fn requested_version(query: Option<&str>) -> Option<&str> {
    query?.split('&').find_map(|pair| pair.strip_prefix("v="))
}

/// Whether `If-None-Match` names `version`. It compares weakly, as RFC 9110 says for this header:
/// `W/"…"` matches too, and so does `*`.
fn etag_matches(request: &HeaderMap, version: &str) -> bool {
    request
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|tag| {
            tag == "*"
                || tag
                    .strip_prefix("W/")
                    .unwrap_or(tag)
                    .strip_prefix('"')
                    .and_then(|tag| tag.strip_suffix('"'))
                    == Some(version)
        })
}

fn cache_headers(version: &str, wanted: Option<&str>) -> HeaderMap {
    let cache_control = if wanted == Some(version) {
        IMMUTABLE
    } else {
        REVALIDATE
    };
    let mut headers = HeaderMap::new();
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{version}\"")) {
        headers.insert(ETAG, etag);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    headers
}

fn not_modified(version: &str, wanted: Option<&str>) -> Response {
    (StatusCode::NOT_MODIFIED, cache_headers(version, wanted)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// A fresh `web/`-like folder per call: tests run in parallel.
    pub(super) fn temp_web() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rwfw_assets_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::create_dir_all(dir.join("vendor")).unwrap();
        dir
    }

    pub(super) fn write(root: &Path, rel: &str, content: &str) {
        let file = root.join(rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }

    fn embed() -> AssetEmbed {
        AssetEmbed::new(
            |path| (path == "turbo.js").then(|| Cow::Borrowed(&b"embedded turbo"[..])),
            |path| match path {
                "app.css" => Some(Cow::Borrowed(&b"embedded css"[..])),
                "only-embed.js" => Some(Cow::Borrowed(&b"embedded js"[..])),
                _ => None,
            },
        )
    }

    fn body_of(response: Response) -> Vec<u8> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime
            .block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
            .unwrap()
            .to_vec()
    }

    fn if_none_match(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn the_version_is_the_start_of_the_sha256_of_the_content() {
        // sha256("abc") = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
        assert_eq!(version_of(b"abc"), "ba7816bf8f01cfea");
    }

    #[test]
    fn overlay_then_web_root_then_embed() {
        let overlay = temp_web();
        let web = temp_web();
        let store = AssetStore::new(Some(overlay.clone()), Some(web.clone()), Some(embed()));

        assert_eq!(
            store.version("app.css").unwrap(),
            version_of(b"embedded css")
        );
        write(&web, "assets/app.css", "web css");
        assert_eq!(store.version("app.css").unwrap(), version_of(b"web css"));
        write(&overlay, "assets/app.css", "overlay css");
        assert_eq!(
            store.version("app.css").unwrap(),
            version_of(b"overlay css")
        );
        assert_eq!(
            store.version("only-embed.js").unwrap(),
            version_of(b"embedded js")
        );
        assert_eq!(store.version("missing.js"), None);
    }

    #[test]
    fn vendor_comes_from_the_web_root_or_the_embed_never_the_overlay() {
        let overlay = temp_web();
        let web = temp_web();
        write(&overlay, "vendor/turbo.js", "overlay turbo");
        let store = AssetStore::new(Some(overlay), Some(web.clone()), Some(embed()));
        assert_eq!(
            store.version_in(AssetDir::Vendor, "turbo.js").unwrap(),
            version_of(b"embedded turbo")
        );
        write(&web, "vendor/turbo.js", "web turbo");
        assert_eq!(
            store.version_in(AssetDir::Vendor, "turbo.js").unwrap(),
            version_of(b"web turbo")
        );
    }

    #[test]
    fn the_version_follows_the_file_on_disk() {
        let web = temp_web();
        write(&web, "assets/app.css", "one");
        let store = AssetStore::new(None, Some(web.clone()), None);
        assert_eq!(store.version("app.css").unwrap(), version_of(b"one"));
        // Another size: the stamp changes even when the clock does not move.
        write(&web, "assets/app.css", "two and more");
        assert_eq!(
            store.version("app.css").unwrap(),
            version_of(b"two and more")
        );
    }

    #[test]
    fn paths_that_leave_the_folder_are_not_found() {
        let web = temp_web();
        write(&web, "secret.txt", "no");
        write(&web, "assets/app.css", "css");
        let store = AssetStore::new(None, Some(web), None);
        assert_eq!(store.version("../secret.txt"), None);
        assert_eq!(store.version("assets"), None);
        assert_eq!(store.version(""), None);
        let response = store.respond(AssetDir::Assets, "../secret.txt", None, &HeaderMap::new());
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn the_current_version_is_immutable_and_anything_else_revalidates() {
        let web = temp_web();
        write(&web, "assets/app.css", "body { color: red }");
        let store = AssetStore::new(None, Some(web), None);
        let version = store.version("app.css").unwrap();
        let none = HeaderMap::new();

        let current = format!("v={version}");
        let response = store.respond(AssetDir::Assets, "app.css", Some(&current), &none);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CACHE_CONTROL], IMMUTABLE);
        assert_eq!(response.headers()[ETAG], format!("\"{version}\"").as_str());
        assert_eq!(response.headers()[CONTENT_TYPE], "text/css");
        assert_eq!(body_of(response), b"body { color: red }");

        for query in [Some("v=0123456789abcdef"), Some("x=1"), None] {
            let response = store.respond(AssetDir::Assets, "app.css", query, &none);
            assert_eq!(response.status(), StatusCode::OK, "{query:?}");
            assert_eq!(response.headers()[CACHE_CONTROL], REVALIDATE, "{query:?}");
            assert_eq!(body_of(response), b"body { color: red }", "{query:?}");
        }
    }

    #[test]
    fn vendor_with_the_current_version_is_immutable_too() {
        let web = temp_web();
        write(&web, "vendor/turbo.js", "turbo");
        let store = AssetStore::new(None, Some(web), None);
        let version = store.version_in(AssetDir::Vendor, "turbo.js").unwrap();
        let none = HeaderMap::new();
        let query = format!("v={version}");
        let response = store.respond(AssetDir::Vendor, "turbo.js", Some(&query), &none);
        assert_eq!(response.headers()[CACHE_CONTROL], IMMUTABLE);
        assert_eq!(response.headers()[ETAG], format!("\"{version}\"").as_str());
        assert_eq!(response.headers()[CONTENT_TYPE], "text/javascript");

        for query in [Some("v=0123456789abcdef"), None] {
            let response = store.respond(AssetDir::Vendor, "turbo.js", query, &none);
            assert_eq!(response.headers()[CACHE_CONTROL], REVALIDATE, "{query:?}");
        }
    }

    #[test]
    fn if_none_match_gets_a_304_without_a_body() {
        let web = temp_web();
        write(&web, "assets/boot.js", "boot");
        let store = AssetStore::new(None, Some(web), Some(embed()));
        let version = store.version("boot.js").unwrap();
        let tag = format!("\"{version}\"");

        for header in [
            tag.clone(),
            format!("W/{tag}"),
            format!("\"other\", {tag}"),
            "*".to_string(),
        ] {
            let response =
                store.respond(AssetDir::Assets, "boot.js", None, &if_none_match(&header));
            assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{header}");
            assert_eq!(response.headers()[ETAG], tag.as_str(), "{header}");
            assert_eq!(response.headers()[CACHE_CONTROL], REVALIDATE, "{header}");
            assert!(body_of(response).is_empty(), "{header}");
        }

        let response = store.respond(AssetDir::Assets, "boot.js", None, &if_none_match("\"old\""));
        assert_eq!(response.status(), StatusCode::OK);

        // From the embed too, the first time it is asked for.
        let embedded = version_of(b"embedded js");
        let response = store.respond(
            AssetDir::Assets,
            "only-embed.js",
            None,
            &if_none_match(&format!("\"{embedded}\"")),
        );
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    }

    #[test]
    fn the_query_names_the_version_by_v_only() {
        assert_eq!(requested_version(Some("v=abc")), Some("abc"));
        assert_eq!(requested_version(Some("x=1&v=abc")), Some("abc"));
        assert_eq!(requested_version(Some("vv=abc")), None);
        assert_eq!(requested_version(None), None);
    }

    #[test]
    fn it_lists_the_files_on_disk_and_in_the_embed() {
        let overlay = temp_web();
        let web = temp_web();
        write(&web, "assets/app.css", "");
        write(&web, "assets/brand/logo.svg", "");
        write(&overlay, "assets/app.css", "");
        write(&overlay, "assets/extra.js", "");
        let store = AssetStore::new(Some(overlay), Some(web), Some(embed()));
        assert_eq!(
            store.asset_paths(),
            ["app.css", "brand/logo.svg", "extra.js"]
        );
        // With an embed that lists its files, those too.
        let listed = embed().with_asset_list(|| vec![Cow::Borrowed("only-embed.js")]);
        let store = AssetStore::new(None, Some(temp_web()), Some(listed));
        assert_eq!(store.asset_paths(), ["only-embed.js"]);
    }
}
