//! R10: `rwfw vendor add`, `remove` and `verify`, run as the binary against a local server that
//! answers like jsDelivr (`RWFW_VENDOR_CDN`, `RWFW_VENDOR_API`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

const BUNDLED: &str = "/**\n * Bundled by jsDelivr using Rollup v4.62.2 and esbuild v0.28.1.\n *\n * Do NOT use SRI with dynamically generated files!\n */\n";
const TURBO_13: &str = "/*!\nTurbo 8.0.13\n */\nexport const version = \"8.0.13\";\n";
const TURBO_20: &str = "/*!\nTurbo 8.0.20\n */\nexport const version = \"8.0.20\";\n";

/// What the fake jsDelivr serves.
fn files() -> HashMap<String, String> {
    let esm = |body: &str| format!("{BUNDLED}{body}\n//# sourceMappingURL=/sm/0123.map");
    [
        (
            "/npm/chart.js@4.4.9/+esm",
            esm(r#"import{Color as c}from"/npm/@kurkle/color@0.3.4/+esm";export const Chart="4.4.9";"#),
        ),
        ("/npm/@kurkle/color@0.3.4/+esm", esm("export class Color{}")),
        (
            "/npm/chart.js@4.5.0/+esm",
            esm(r#"import{Color as c}from"/npm/@kurkle/color@0.3.5/+esm";export const Chart="4.5.0";"#),
        ),
        ("/npm/@kurkle/color@0.3.5/+esm", esm("export class Color{v=5}")),
        (
            "/npm/chartjs-plugin-x@1.0.0/+esm",
            esm(r#"import{Chart as C}from"/npm/chart.js@4.5.0/+esm";export default{id:"x"};"#),
        ),
        (
            "/npm/lit@3.2.1/+esm",
            esm(
                r#"export*from"/npm/lit-element@4.1.0/lit-element.js/+esm";export*from"/npm/lit-html@3.2.0/+esm";import{isServer as s}from'/npm/lit-html@3.2.0/is-server.js/+esm';"#,
            ),
        ),
        (
            "/npm/lit-element@4.1.0/lit-element.js/+esm",
            esm(
                r#"import{html}from"/npm/lit-html@3.2.0/+esm";export*from"/npm/@lit/reactive-element@2.0.4/+esm";export class LitElement{}"#,
            ),
        ),
        ("/npm/lit-html@3.2.0/+esm", esm("export const html=1;")),
        (
            "/npm/lit-html@3.2.0/is-server.js/+esm",
            esm("export const isServer=false;"),
        ),
        (
            "/npm/@lit/reactive-element@2.0.4/+esm",
            esm("export class ReactiveElement{}"),
        ),
        (
            "/npm/@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js",
            TURBO_13.to_string(),
        ),
        (
            "/npm/@hotwired/turbo@8.0.20/dist/turbo.es2017-esm.js",
            TURBO_20.to_string(),
        ),
        (
            "/npm/flatpickr@4.6.13/dist/flatpickr.min.css",
            ".flatpickr-calendar{display:none}\n/*# sourceMappingURL=flatpickr.min.css.map */\n"
                .to_string(),
        ),
        (
            "/npm/flatpickr@4.6.13/dist/flatpickr.js",
            "import l10n from \"./l10n.js\";\nexport default function flatpickr() {}\n".to_string(),
        ),
        (
            "/npm/broken@1.0.0/+esm",
            esm(r#"import"/npm/missing@1.0.0/+esm";"#),
        ),
    ]
    .into_iter()
    .map(|(path, body)| (path.to_string(), body))
    .collect()
}

fn versions() -> HashMap<&'static str, Vec<&'static str>> {
    HashMap::from([
        ("chart.js", vec!["4.4.9", "4.5.0"]),
        ("chartjs-plugin-x", vec!["1.0.0"]),
        ("lit", vec!["3.2.1"]),
        ("@hotwired/turbo", vec!["8.0.13", "8.0.20"]),
        ("flatpickr", vec!["4.6.13"]),
        ("broken", vec!["1.0.0"]),
        ("redirect", vec!["1.0.0"]),
        ("huge", vec!["1.0.0"]),
    ])
}

#[derive(Clone)]
struct Fake {
    files: Arc<HashMap<String, String>>,
    hits: Arc<Mutex<Vec<String>>>,
    port: u16,
}

async fn serve(State(fake): State<Fake>, uri: Uri) -> Response {
    let path = uri.path().to_string();
    fake.hits.lock().unwrap().push(path.clone());
    if let Some(rest) = path.strip_prefix("/v1/packages/npm/") {
        let package = rest.strip_suffix("/resolved").unwrap_or(rest);
        let specifier = uri
            .query()
            .and_then(|q| q.strip_prefix("specifier="))
            .unwrap_or("latest")
            .replace("%5E", "^");
        let versions = versions();
        let Some(known) = versions.get(package) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let version = if specifier == "latest" {
            known.last().copied()
        } else {
            known
                .iter()
                .rev()
                .find(|v| **v == specifier || v.starts_with(&format!("{specifier}.")))
                .copied()
        };
        return axum::Json(
            serde_json::json!({ "type": "npm", "name": package, "version": version }),
        )
        .into_response();
    }
    match path.as_str() {
        "/npm/redirect@1.0.0/+esm" => (
            StatusCode::FOUND,
            [(
                header::LOCATION,
                format!("http://localhost:{}/npm/chart.js@4.4.9/+esm", fake.port),
            )],
        )
            .into_response(),
        "/npm/huge@1.0.0/+esm" => "x".repeat(11 * 1024 * 1024).into_response(),
        _ => match fake.files.get(&path) {
            Some(body) => (
                [(
                    header::CONTENT_TYPE,
                    "application/javascript; charset=utf-8",
                )],
                body.clone(),
            )
                .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
    }
}

/// A generated app's folders, and the fake jsDelivr it talks to.
struct App {
    dir: PathBuf,
    base: String,
    hits: Arc<Mutex<Vec<String>>>,
}

impl App {
    async fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rwfw_vendor_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in [
            "crates/app/web/templates/layouts",
            "crates/app/web/assets",
            "crates/modules/blog/web/assets",
        ] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            files: Arc::new(files()),
            hits: hits.clone(),
            port,
        };
        let router = axum::Router::new().fallback(serve).with_state(fake);
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            dir,
            base: format!("http://127.0.0.1:{port}"),
            hits,
        }
    }

    async fn rwfw(&self, args: &[&str]) -> Output {
        tokio::process::Command::new(env!("CARGO_BIN_EXE_rwfw"))
            .args(args)
            .current_dir(&self.dir)
            .env("RWFW_VENDOR_CDN", &self.base)
            .env("RWFW_VENDOR_API", &self.base)
            .output()
            .await
            .unwrap()
    }

    /// Run `rwfw <args>` and expect it to work; returns stdout and stderr.
    async fn ok(&self, args: &[&str]) -> (String, String) {
        let output = self.rwfw(args).await;
        let (stdout, stderr) = texts(&output);
        assert!(
            output.status.success(),
            "rwfw {args:?} failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        (stdout, stderr)
    }

    /// Run `rwfw <args>` and expect it to fail; returns stderr.
    async fn fails(&self, args: &[&str]) -> String {
        let output = self.rwfw(args).await;
        let (stdout, stderr) = texts(&output);
        assert!(
            !output.status.success(),
            "rwfw {args:?} worked\nstdout:\n{stdout}"
        );
        stderr
    }

    fn web(&self, rel: &str) -> PathBuf {
        self.dir.join("crates/app/web").join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.dir.join(rel)).unwrap_or_else(|error| panic!("{rel}: {error}"))
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn lock(&self) -> String {
        self.read("crates/app/web/vendor.lock")
    }

    fn downloads_of(&self, path: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|hit| *hit == path)
            .count()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn texts(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn integrity(bytes: &[u8]) -> String {
    use base64::Engine as _;
    use sha2::{Digest, Sha384};
    format!(
        "sha384-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha384::digest(bytes))
    )
}

fn integrity_of_file(path: &Path) -> String {
    integrity(&std::fs::read(path).unwrap())
}

#[tokio::test]
async fn add_brings_the_build_with_its_imports_and_verify_passes() {
    let app = App::new().await;
    let (stdout, _) = app.ok(&["vendor", "add", "chart.js@4.4"]).await;
    assert!(
        stdout.contains("chart.js 4.4.9 → crates/app/web/vendor/chart.js@4.4.9.js\n  @kurkle/color 0.3.4 → crates/app/web/vendor/@kurkle/color@0.3.4.js"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Import it from \"/vendor/chart.js@4.4.9.js\"."),
        "{stdout}"
    );

    let chart = app.read("crates/app/web/vendor/chart.js@4.4.9.js");
    assert!(chart.starts_with(BUNDLED), "the jsDelivr header stays");
    assert!(
        chart.contains(r#"from"/vendor/@kurkle/color@0.3.4.js""#),
        "{chart}"
    );
    assert!(!chart.contains("sourceMappingURL"), "{chart}");

    let lock = app.lock();
    let chart_integrity = integrity_of_file(&app.web("vendor/chart.js@4.4.9.js"));
    let color_integrity = integrity_of_file(&app.web("vendor/@kurkle/color@0.3.4.js"));
    assert!(
        lock.contains(&format!(
            "[\"chart.js\"]\nversion = \"4.4.9\"\nfile = \"vendor/chart.js@4.4.9.js\"\n\
             source = \"https://cdn.jsdelivr.net/npm/chart.js@4.4.9/+esm\"\n\
             integrity = \"{chart_integrity}\"\nrequires = [\"@kurkle/color@0.3.4\"]\n\n\
             [\"@kurkle/color@0.3.4\"]\nversion = \"0.3.4\"\nfile = \"vendor/@kurkle/color@0.3.4.js\"\n\
             source = \"https://cdn.jsdelivr.net/npm/@kurkle/color@0.3.4/+esm\"\n\
             integrity = \"{color_integrity}\"\ndependency = true\n"
        )),
        "{lock}"
    );
    assert!(lock.starts_with("# Vendored frontend files"), "{lock}");

    let (stdout, _) = app.ok(&["vendor", "verify"]).await;
    assert!(
        stdout.contains("crates/app/web/vendor.lock: 2 files checked."),
        "{stdout}"
    );

    // The same version again changes nothing and downloads nothing.
    let (stdout, _) = app.ok(&["vendor", "add", "chart.js@4.4.9"]).await;
    assert!(
        stdout.contains("chart.js 4.4.9 is already vendored"),
        "{stdout}"
    );
    assert_eq!(app.downloads_of("/npm/chart.js@4.4.9/+esm"), 1);
}

#[tokio::test]
async fn subpaths_and_a_shared_import_come_once() {
    let app = App::new().await;
    app.ok(&["vendor", "add", "lit"]).await;
    for file in [
        "vendor/lit@3.2.1.js",
        "vendor/lit-element@4.1.0/lit-element.js",
        "vendor/lit-html@3.2.0.js",
        "vendor/lit-html@3.2.0/is-server.js",
        "vendor/@lit/reactive-element@2.0.4.js",
    ] {
        assert!(app.web(file).is_file(), "{file}");
    }
    assert_eq!(app.downloads_of("/npm/lit-html@3.2.0/+esm"), 1);
    let lit = app.read("crates/app/web/vendor/lit@3.2.1.js");
    assert!(
        lit.contains(r#"export*from"/vendor/lit-element@4.1.0/lit-element.js";"#)
            && lit.contains(r#"from'/vendor/lit-html@3.2.0/is-server.js';"#),
        "{lit}"
    );
    let lock = app.lock();
    assert!(
        lock.contains(
            "requires = [\"lit-element@4.1.0/lit-element.js\", \"lit-html@3.2.0\", \"lit-html@3.2.0/is-server.js\"]"
        ),
        "{lock}"
    );
    app.ok(&["vendor", "verify"]).await;
}

#[tokio::test]
async fn an_upgrade_moves_the_files_and_the_references_follow() {
    let app = App::new().await;
    app.ok(&["vendor", "add", "chart.js@4.4.9"]).await;
    let old_integrity = integrity_of_file(&app.web("vendor/chart.js@4.4.9.js"));
    app.write(
        "crates/modules/blog/web/assets/charts.js",
        "import { Chart } from \"/vendor/chart.js@4.4.9.js\"\n",
    );
    app.write(
        "crates/app/web/templates/layouts/base.html.j2",
        &format!(
            "<link rel=\"modulepreload\" href=\"/vendor/chart.js@4.4.9.js\" integrity=\"{old_integrity}\">\n"
        ),
    );

    let (stdout, _) = app.ok(&["vendor", "add", "chart.js"]).await;
    assert!(
        stdout.contains("chart.js 4.4.9 → 4.5.0 → crates/app/web/vendor/chart.js@4.5.0.js"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Updated crates/modules/blog/web/assets/charts.js"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Updated crates/app/web/templates/layouts/base.html.j2"),
        "{stdout}"
    );
    assert!(!app.web("vendor/chart.js@4.4.9.js").exists());
    assert!(!app.web("vendor/@kurkle/color@0.3.4.js").exists());
    assert!(app.web("vendor/@kurkle/color@0.3.5.js").is_file());
    assert_eq!(
        app.read("crates/modules/blog/web/assets/charts.js"),
        "import { Chart } from \"/vendor/chart.js@4.5.0.js\"\n"
    );
    let new_integrity = integrity_of_file(&app.web("vendor/chart.js@4.5.0.js"));
    assert_eq!(
        app.read("crates/app/web/templates/layouts/base.html.j2"),
        format!(
            "<link rel=\"modulepreload\" href=\"/vendor/chart.js@4.5.0.js\" integrity=\"{new_integrity}\">\n"
        )
    );
    assert!(!app.lock().contains("0.3.4"), "{}", app.lock());
    app.ok(&["vendor", "verify"]).await;
}

#[tokio::test]
async fn with_importmap_in_the_layout_add_names_the_package() {
    let app = App::new().await;
    app.write(
        "crates/app/web/templates/layouts/base.html.j2",
        "<head>\n  {{ importmap(preload=[\"@hotwired/turbo\"]) }}\n</head>\n",
    );
    let (stdout, _) = app.ok(&["vendor", "add", "chart.js@4.4"]).await;
    assert!(
        stdout.ends_with("\nImport it as \"chart.js\".\n"),
        "{stdout}"
    );

    // A file of a package, the only one asked for: the package's name.
    let (stdout, _) = app
        .ok(&[
            "vendor",
            "add",
            "@hotwired/turbo@8.0.13",
            "--file",
            "dist/turbo.es2017-esm.js",
        ])
        .await;
    assert!(
        stdout.ends_with("\nImport it as \"@hotwired/turbo\".\n"),
        "{stdout}"
    );

    // CSS has no name in the map.
    let (stdout, _) = app
        .ok(&[
            "vendor",
            "add",
            "flatpickr@4.6.13",
            "--file",
            "dist/flatpickr.min.css",
        ])
        .await;
    assert!(
        stdout.contains("Link it as \"/vendor/flatpickr@4.6.13/dist/flatpickr.min.css\"."),
        "{stdout}"
    );
}

#[tokio::test]
async fn turbo_upgrades_in_place_and_the_layout_follows() {
    let app = App::new().await;
    let old = integrity(TURBO_13.as_bytes());
    app.write("crates/app/web/vendor/turbo.min.js", TURBO_13);
    app.write(
        "crates/app/web/vendor.lock",
        &format!(
            "# Vendored frontend assets — pinned + SRI-verified (no npm).\n\
             # Managed by `rwfw add component`; verify in CI with `rwfw vendor verify`.\n\n\
             [turbo]\nversion = \"8.0.13\"\nfile = \"vendor/turbo.min.js\"\n\
             source = \"https://cdn.jsdelivr.net/npm/@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js\"\n\
             integrity = \"{old}\"\n"
        ),
    );
    let layout =
        format!("<link rel=\"modulepreload\" href=\"/vendor/turbo.min.js\" integrity=\"{old}\">\n");
    app.write("crates/app/web/templates/layouts/base.html.j2", &layout);
    app.ok(&["vendor", "verify"]).await;

    let (stdout, _) = app.ok(&["vendor", "add", "@hotwired/turbo@8.0.20"]).await;
    assert!(
        stdout.contains("@hotwired/turbo 8.0.13 → 8.0.20 → crates/app/web/vendor/turbo.min.js"),
        "{stdout}"
    );
    assert_eq!(app.read("crates/app/web/vendor/turbo.min.js"), TURBO_20);
    let new = integrity(TURBO_20.as_bytes());
    assert_eq!(
        app.read("crates/app/web/templates/layouts/base.html.j2"),
        layout.replace(&old, &new)
    );
    let lock = app.lock();
    assert!(
        lock.contains(&format!(
            "[turbo]\nversion = \"8.0.20\"\nfile = \"vendor/turbo.min.js\"\n\
             source = \"https://cdn.jsdelivr.net/npm/@hotwired/turbo@8.0.20/dist/turbo.es2017-esm.js\"\n\
             integrity = \"{new}\"\n"
        )),
        "{lock}"
    );
    assert!(!lock.contains("rwfw add component"), "{lock}");
    app.ok(&["vendor", "verify"]).await;
}

#[tokio::test]
async fn remove_keeps_what_another_package_imports() {
    let app = App::new().await;
    // The plugin first: chart.js comes in as its import, then the app asks for it.
    app.ok(&["vendor", "add", "chartjs-plugin-x"]).await;
    assert!(
        app.lock().contains("[\"chart.js@4.5.0\"]"),
        "{}",
        app.lock()
    );
    let (stdout, _) = app.ok(&["vendor", "add", "chart.js@4.5.0"]).await;
    assert!(stdout.contains("it was already here"), "{stdout}");
    assert_eq!(app.downloads_of("/npm/chart.js@4.5.0/+esm"), 1);
    let lock = app.lock();
    assert!(
        lock.contains("[\"chart.js\"]") && lock.contains("requires = [\"chart.js\"]"),
        "{lock}"
    );
    app.ok(&["vendor", "verify"]).await;

    let (stdout, _) = app.ok(&["vendor", "remove", "chart.js"]).await;
    assert!(
        stdout.contains("Kept chart.js (imported by chartjs-plugin-x)"),
        "{stdout}"
    );
    assert!(app.web("vendor/chart.js@4.5.0.js").is_file());
    let lock = app.lock();
    assert!(
        lock.contains("[\"chart.js@4.5.0\"]") && lock.contains("requires = [\"chart.js@4.5.0\"]"),
        "{lock}"
    );
    app.ok(&["vendor", "verify"]).await;

    let error = app.fails(&["vendor", "remove", "@kurkle/color"]).await;
    assert!(
        error.contains("@kurkle/color is not vendored on its own: chart.js@4.5.0 imports it"),
        "{error}"
    );

    app.write(
        "crates/app/web/assets/charts.js",
        "import x from \"/vendor/chartjs-plugin-x@1.0.0.js\"\n",
    );
    let (stdout, stderr) = app.ok(&["vendor", "remove", "chartjs-plugin-x"]).await;
    assert!(stdout.contains("Removed chartjs-plugin-x:"), "{stdout}");
    assert!(
        stderr.contains("crates/app/web/assets/charts.js: /vendor/chartjs-plugin-x@1.0.0.js"),
        "{stderr}"
    );
    assert!(!app.web("vendor/chart.js@4.5.0.js").exists());
    assert!(!app.web("vendor/@kurkle").exists(), "empty folders go too");
    assert!(!app.lock().contains('['), "{}", app.lock());
}

#[tokio::test]
async fn two_versions_of_one_package_are_reported() {
    let app = App::new().await;
    app.ok(&["vendor", "add", "chart.js@4.4.9"]).await;
    let (_, stderr) = app.ok(&["vendor", "add", "chartjs-plugin-x"]).await;
    assert!(
        stderr.contains("chart.js loads twice, 4.4.9 and 4.5.0"),
        "{stderr}"
    );
}

#[tokio::test]
async fn a_failure_writes_nothing() {
    let app = App::new().await;
    for (spec, problem) in [
        (
            "broken",
            "https://cdn.jsdelivr.net/npm/missing@1.0.0/+esm answered 404",
        ),
        ("redirect", "redirected to another host"),
        ("huge", "is larger than 10 MB"),
        ("nothing-here", "there is no npm package nothing-here"),
        ("chart.js@9", "no version of chart.js matches 9"),
        ("../etc", "is not an npm package name"),
    ] {
        let error = app.fails(&["vendor", "add", spec]).await;
        assert!(error.contains(problem), "{spec}: {error}");
        assert!(!app.web("vendor.lock").exists(), "{spec}");
        assert!(!app.web("vendor").exists(), "{spec}");
    }
}

#[tokio::test]
async fn a_package_file_comes_as_it_is() {
    let app = App::new().await;
    let (stdout, _) = app
        .ok(&[
            "vendor",
            "add",
            "flatpickr@4.6.13",
            "--file",
            "dist/flatpickr.min.css",
        ])
        .await;
    assert!(
        stdout.contains("Link it as \"/vendor/flatpickr@4.6.13/dist/flatpickr.min.css\"."),
        "{stdout}"
    );
    assert_eq!(
        app.read("crates/app/web/vendor/flatpickr@4.6.13/dist/flatpickr.min.css"),
        files()["/npm/flatpickr@4.6.13/dist/flatpickr.min.css"],
        "byte for byte, source map comment included"
    );
    assert!(
        app.lock()
            .contains("[\"flatpickr/dist/flatpickr.min.css\"]"),
        "{}",
        app.lock()
    );

    let (_, stderr) = app
        .ok(&[
            "vendor",
            "add",
            "flatpickr@4.6.13",
            "--file",
            "dist/flatpickr.js",
        ])
        .await;
    assert!(
        stderr.contains("imports ./l10n.js, which will not load from /vendor"),
        "{stderr}"
    );
    app.ok(&["vendor", "verify"]).await;
}

#[tokio::test]
async fn verify_lists_what_drifted() {
    let app = App::new().await;
    app.ok(&["vendor", "add", "chart.js@4.4.9"]).await;
    let file = app.web("vendor/chart.js@4.4.9.js");
    let original = std::fs::read(&file).unwrap();
    let locked = integrity(&original);
    std::fs::write(&file, b"edited").unwrap();
    app.write(
        "crates/app/web/templates/layouts/base.html.j2",
        "<head>\n<link rel=\"modulepreload\" href=\"/vendor/chart.js@4.4.9.js\" integrity=\"sha384-stale\">\n\
         <script type=\"module\" src=\"/vendor/other.js\" integrity=\"sha384-x\"></script>\n",
    );
    app.write("crates/app/web/vendor/own-build/app.wasm", "wasm");

    let error = app.fails(&["vendor", "verify"]).await;
    assert!(
        error.contains("vendor check failed: 3 problems to fix"),
        "{error}"
    );
    assert!(
        error.contains(&format!(
            "crates/app/web/vendor/chart.js@4.4.9.js\n      its sha384 is {}…, vendor.lock says {}…",
            &integrity(b"edited")[..15],
            &locked[..15]
        )),
        "{error}"
    );
    assert!(
        error.contains(
            "crates/app/web/templates/layouts/base.html.j2:2  /vendor/chart.js@4.4.9.js\n      integrity sha384-stale, vendor.lock says"
        ),
        "{error}"
    );
    assert!(
        error.contains("base.html.j2:3  /vendor/other.js\n      has an integrity, but the file is not in vendor.lock"),
        "{error}"
    );

    std::fs::write(&file, &original).unwrap();
    std::fs::remove_file(app.web("templates/layouts/base.html.j2")).unwrap();
    let lock = app.lock().replace(
        "requires = [\"@kurkle/color@0.3.4\"]",
        "requires = [\"gone@1\"]",
    );
    app.write("crates/app/web/vendor.lock", &lock);
    let error = app.fails(&["vendor", "verify"]).await;
    assert!(
        error.contains("requires [gone@1], which is not in vendor.lock"),
        "{error}"
    );

    app.write(
        "crates/app/web/vendor.lock",
        &lock.replace("[\"gone@1\"]", "[\"@kurkle/color@0.3.4\"]"),
    );
    let (stdout, _) = app.ok(&["vendor", "verify"]).await;
    assert!(
        stdout.contains("Note: not in vendor.lock: crates/app/web/vendor/own-build/ (1 file)"),
        "{stdout}"
    );
}

#[tokio::test]
async fn verify_remote_compares_package_files_and_skips_builds() {
    let app = App::new().await;
    app.ok(&["vendor", "add", "chart.js@4.4.9"]).await;
    app.ok(&[
        "vendor",
        "add",
        "@hotwired/turbo@8.0.13",
        "--file",
        "dist/turbo.es2017-esm.js",
    ])
    .await;
    let (stdout, _) = app.ok(&["vendor", "verify", "--remote"]).await;
    assert!(
        stdout.contains("Note: 2 ESM builds not compared with jsDelivr"),
        "{stdout}"
    );
    assert!(
        stdout.contains("3 files checked, against jsDelivr too."),
        "{stdout}"
    );

    // The repository holds 8.0.20 but says it is 8.0.13: only the remote check sees it.
    let file = "crates/app/web/vendor/@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js";
    app.write(file, TURBO_20);
    let lock = app.lock().replace(
        &integrity(TURBO_13.as_bytes()),
        &integrity(TURBO_20.as_bytes()),
    );
    app.write("crates/app/web/vendor.lock", &lock);
    app.ok(&["vendor", "verify"]).await;
    let error = app.fails(&["vendor", "verify", "--remote"]).await;
    assert!(
        error.contains(
            "https://cdn.jsdelivr.net/npm/@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js serves"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn the_web_folder_can_be_named() {
    let app = App::new().await;
    std::fs::create_dir_all(app.dir.join("site/web")).unwrap();
    app.ok(&["vendor", "add", "lit", "--web", "site/web"]).await;
    assert!(app.dir.join("site/web/vendor/lit@3.2.1.js").is_file());
    app.ok(&["vendor", "verify", "--web", "site/web"]).await;
    let error = app.fails(&["vendor", "verify", "--web", "nowhere"]).await;
    assert!(error.contains("nowhere is not a folder"), "{error}");
}

/// Against the real jsDelivr, with `RWFW_VENDOR_NETWORK=1`: a package with an import, one with
/// subpaths, and the remote check of the Turbo and Stimulus RWFW ships.
#[tokio::test]
async fn real_jsdelivr() {
    if std::env::var("RWFW_VENDOR_NETWORK").ok().as_deref() != Some("1") {
        eprintln!("skipping real_jsdelivr: set RWFW_VENDOR_NETWORK=1 to reach jsDelivr");
        return;
    }
    let app = App::new().await;
    let run = |args: &[&str], dir: &Path| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_rwfw"))
            .args(args)
            .current_dir(dir)
            .env_remove("RWFW_VENDOR_CDN")
            .env_remove("RWFW_VENDOR_API")
            .output()
            .unwrap();
        let (stdout, stderr) = texts(&output);
        assert!(
            output.status.success(),
            "rwfw {args:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        stdout
    };
    let stdout = run(&["vendor", "add", "chart.js@4.4.7"], &app.dir);
    assert!(stdout.contains("  @kurkle/color "), "{stdout}");
    let chart = app.read("crates/app/web/vendor/chart.js@4.4.7.js");
    assert!(
        chart.contains("\"/vendor/@kurkle/color@"),
        "{}",
        &chart[..400]
    );
    assert!(!chart.contains("\"/npm/"), "every import is local");
    run(&["vendor", "add", "lit@3.2.1"], &app.dir);
    assert!(app.web("vendor/lit-html@3.2.0/is-server.js").is_file());
    run(&["vendor", "verify"], &app.dir);

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let stdout = run(
        &[
            "vendor",
            "verify",
            "--remote",
            "--web",
            "crates/rwfw-app/web",
        ],
        &repo,
    );
    assert!(
        stdout.contains("2 files checked, against jsDelivr too."),
        "{stdout}"
    );
}
