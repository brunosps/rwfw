//! jsDelivr: resolving a version, downloading a file, and the graph of an ESM build.
//!
//! The ESM build (`/npm/<package>@<version>/+esm`) imports its dependencies as
//! `"/npm/<package>@<version>[/<subpath>]/+esm"`. Each one is downloaded too, and every import
//! is rewritten to the local copy, so the files work from `/vendor` with `script-src 'self'`.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::dedupe::Declared;
use super::lock::{CDN_ORIGIN, Source, Target, check_package};

const API_ORIGIN: &str = "https://data.jsdelivr.com";
pub const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_FILES: usize = 100;

pub struct Cdn {
    client: reqwest::Client,
    files: String,
    api: String,
}

impl Cdn {
    /// The real jsDelivr. `RWFW_VENDOR_CDN` and `RWFW_VENDOR_API` point it at a test server.
    pub fn from_env() -> Result<Self> {
        let files = std::env::var("RWFW_VENDOR_CDN").unwrap_or_else(|_| CDN_ORIGIN.to_string());
        let api = std::env::var("RWFW_VENDOR_API").unwrap_or_else(|_| API_ORIGIN.to_string());
        let client = reqwest::Client::builder()
            .user_agent(concat!("rwfw-cli/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .https_only(files.starts_with("https://") && api.starts_with("https://"))
            // Follow a redirect only inside the same host: a file never comes from elsewhere.
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let same_host = attempt
                    .previous()
                    .first()
                    .is_some_and(|first| first.host_str() == attempt.url().host_str());
                if attempt.previous().len() > 5 {
                    attempt.error("too many redirects")
                } else if same_host {
                    attempt.follow()
                } else {
                    let to = attempt.url().to_string();
                    attempt.error(format!("redirected to another host, {to}"))
                }
            }))
            .build()
            .context("could not start the HTTP client")?;
        Ok(Self { client, files, api })
    }

    /// The exact version of `package` that `specifier` (`latest`, `4`, `^4.4`, `4.4.9`) names.
    pub async fn resolve(&self, package: &str, specifier: &str) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Resolved {
            version: Option<String>,
        }
        let url = format!("{}/v1/packages/npm/{package}/resolved", self.api);
        let response = self
            .client
            .get(&url)
            .query(&[("specifier", specifier)])
            .send()
            .await
            .with_context(|| format!("could not ask jsDelivr for the versions of {package}"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            bail!("there is no npm package {package}");
        }
        let resolved: Resolved = response
            .error_for_status()
            .with_context(|| format!("jsDelivr did not resolve {package}@{specifier}"))?
            .json()
            .await
            .with_context(|| {
                format!("jsDelivr answered {package}@{specifier} with something else")
            })?;
        let Some(version) = resolved.version else {
            bail!("no version of {package} matches {specifier}");
        };
        super::lock::check_version(&version)?;
        Ok(version)
    }

    /// What the `package.json` of `package@version` asks of its dependencies (R11a).
    pub async fn declared(&self, package: &str, version: &str) -> Result<Declared> {
        let npm_path = format!("/npm/{package}@{version}/package.json");
        let bytes = self.download(&npm_path).await?;
        let json: serde_json::Value = serde_json::from_slice(&bytes)
            .with_context(|| format!("{CDN_ORIGIN}{npm_path} is not JSON"))?;
        Ok(declared_in(&json))
    }

    /// The bytes at `npm_path` (`/npm/…`), at most [`MAX_FILE_BYTES`].
    pub async fn download(&self, npm_path: &str) -> Result<Vec<u8>> {
        let url = format!("{}{npm_path}", self.files);
        let mut response = self
            .client
            .get(&url)
            .send()
            .await
            .with_context(|| format!("could not download {CDN_ORIGIN}{npm_path}"))?;
        if !response.status().is_success() {
            bail!(
                "{CDN_ORIGIN}{npm_path} answered {}",
                response.status().as_u16()
            );
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_FILE_BYTES as u64)
        {
            bail!("{CDN_ORIGIN}{npm_path} is larger than 10 MB");
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("could not download {CDN_ORIGIN}{npm_path}"))?
        {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_FILE_BYTES {
                bail!("{CDN_ORIGIN}{npm_path} is larger than 10 MB");
            }
        }
        Ok(bytes)
    }
}

/// `chart.js`, `chart.js@4.4`, `@hotwired/turbo@8.0.20`: the package and the version or range
/// (`latest` when there is none).
pub fn parse_spec(spec: &str) -> Result<(String, String)> {
    let at = if let Some(scoped) = spec.strip_prefix('@') {
        scoped.find('@').map(|at| at + 1)
    } else {
        spec.find('@')
    };
    let (package, specifier) = match at {
        Some(at) => (&spec[..at], &spec[at + 1..]),
        None => (spec, "latest"),
    };
    check_package(package)?;
    if specifier.is_empty()
        || !specifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " .+-^~<>=|*".contains(c))
    {
        bail!("`{specifier}` is not a version or a range");
    }
    Ok((package.to_string(), specifier.to_string()))
}

/// One module of an ESM build, ready to write.
#[derive(Debug)]
pub struct Module {
    pub source: Source,
    /// With the imports rewritten to the local copies and without the source map line.
    pub bytes: Vec<u8>,
    pub imports: Vec<Source>,
}

/// What an ESM build imports, read from its text.
#[derive(Debug, Default, PartialEq)]
pub struct Imports {
    /// `(start, end, source)`: the byte range of the URL inside its quotes.
    pub esm: Vec<(usize, usize, Source)>,
    /// `/npm/` strings that are not an ESM build. They stay as they are.
    pub other: Vec<String>,
}

pub fn esm_imports(text: &str) -> Result<Imports> {
    let bytes = text.as_bytes();
    let mut imports = Imports::default();
    let mut at = 0;
    while let Some(found) = text[at..].find("/npm/") {
        let start = at + found;
        at = start + 5;
        let Some(&quote) = start.checked_sub(1).and_then(|i| bytes.get(i)) else {
            continue;
        };
        if quote != b'"' && quote != b'\'' {
            continue;
        }
        let Some(len) = text[start..].find(quote as char) else {
            continue;
        };
        let literal = &text[start..start + len];
        match literal
            .strip_prefix("/npm/")
            .filter(|path| path.ends_with("/+esm"))
        {
            Some(path) => {
                let source = Source::from_npm_path(path)
                    .with_context(|| format!("the build imports {literal}"))?;
                imports.esm.push((start, start + len, source));
            }
            None => imports.other.push(literal.to_string()),
        }
        at = start + len;
    }
    Ok(imports)
}

/// The text with each ESM import pointing at its copy under `/vendor`, and without the
/// `sourceMappingURL` line (jsDelivr's map would not be there).
pub fn rewrite(text: &str, imports: &Imports) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end, source) in &imports.esm {
        out.push_str(&text[at..*start]);
        out.push('/');
        out.push_str(&source.default_file());
        at = *end;
    }
    out.push_str(&text[at..]);
    out.lines()
        .filter(|line| !line.trim_start().starts_with("//# sourceMappingURL="))
        .collect::<Vec<_>>()
        .join("\n")
        + if out.ends_with('\n') { "\n" } else { "" }
}

/// Download `root` and everything it imports. `known(url)` says a module is already vendored:
/// it is not downloaded again, and its own imports are not followed.
pub async fn esm_graph(
    cdn: &Cdn,
    root: &Source,
    known: impl Fn(&Source) -> bool,
) -> Result<Vec<Module>> {
    let mut modules = Vec::new();
    let mut seen: HashSet<Source> = HashSet::new();
    let mut queue = VecDeque::from([root.clone()]);
    while let Some(source) = queue.pop_front() {
        if !seen.insert(source.clone()) || (source != *root && known(&source)) {
            continue;
        }
        if modules.len() == MAX_FILES {
            bail!(
                "{}@{} imports more than {MAX_FILES} files",
                root.package,
                root.version
            );
        }
        let bytes = cdn.download(&source.npm_path()).await?;
        let text = String::from_utf8(bytes)
            .with_context(|| format!("{} is not UTF-8 text", source.url()))?;
        let imports = esm_imports(&text)?;
        if !imports.other.is_empty() {
            eprintln!(
                "  warning: {} also names {}, which is not vendored",
                source.url(),
                imports.other.join(", ")
            );
        }
        let rewritten = rewrite(&text, &imports);
        let mut found = Vec::new();
        for (_, _, import) in &imports.esm {
            if !found.contains(import) {
                found.push(import.clone());
            }
        }
        queue.extend(found.iter().cloned());
        modules.push(Module {
            source,
            bytes: rewritten.into_bytes(),
            imports: found,
        });
    }
    Ok(modules)
}

/// The imports a file of a package makes by name (`from "x"`) or by relative path
/// (`from "./x.js"`): without an ESM build, they will not load from `/vendor`.
pub fn unresolved_imports(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    for keyword in ["from", "import"] {
        let mut at = 0;
        while let Some(offset) = text[at..].find(keyword) {
            let start = at + offset;
            at = start + keyword.len();
            let before_ok = start == 0
                || !(bytes[start - 1].is_ascii_alphanumeric()
                    || matches!(bytes[start - 1], b'_' | b'$' | b'.'));
            if !before_ok {
                continue;
            }
            let mut i = at;
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'(') {
                i += 1;
            }
            let Some(&quote) = bytes.get(i) else { break };
            if quote != b'"' && quote != b'\'' {
                continue;
            }
            let Some(len) = text[i + 1..].find(quote as char) else {
                continue;
            };
            let specifier = &text[i + 1..i + 1 + len];
            let resolvable = specifier.starts_with('/')
                || specifier.starts_with("https://")
                || specifier.starts_with("http://");
            if !specifier.is_empty() && !resolvable && !found.iter().any(|s| s == specifier) {
                found.push(specifier.to_string());
            }
        }
    }
    found
}

/// The ranges a `package.json` gives each dependency in `dependencies`, `peerDependencies` and
/// `optionalDependencies`. A value that is not a string is kept as `?`, which is no range.
pub fn declared_in(json: &serde_json::Value) -> Declared {
    let mut declared = Declared::new();
    for section in ["dependencies", "peerDependencies", "optionalDependencies"] {
        let Some(names) = json.get(section).and_then(|value| value.as_object()) else {
            continue;
        };
        for (name, range) in names {
            declared
                .entry(name.clone())
                .or_default()
                .push(range.as_str().unwrap_or("?").to_string());
        }
    }
    declared
}

/// The file of the package an ESM build of `source` was made from, as jsDelivr's header says:
/// ` * Original file: /npm/@hotwired/stimulus@3.2.2/dist/stimulus.js` gives `dist/stimulus.js`.
pub fn original_file(text: &str, source: &Source) -> Option<String> {
    let header = text.strip_prefix("/**")?;
    let header = &header[..header.find("*/")?];
    let named = header.lines().find_map(|line| {
        line.trim()
            .trim_start_matches('*')
            .trim()
            .strip_prefix("Original file: /npm/")
    })?;
    let original = Source::from_npm_path(named.trim()).ok()?;
    match original.target {
        Target::File(path)
            if original.package == source.package && original.version == source.version =>
        {
            Some(path)
        }
        _ => None,
    }
}

/// `text` with its imports of `/<from>` pointing at `/<to>`; `None` when it has none.
pub fn retarget(text: &str, from: &str, to: &str) -> Option<String> {
    let mut out = text.to_string();
    let mut found = false;
    for quote in ['"', '\''] {
        let old = format!("{quote}/{from}{quote}");
        if out.contains(&old) {
            found = true;
            out = out.replace(&old, &format!("{quote}/{to}{quote}"));
        }
    }
    found.then_some(out)
}

/// The `/vendor/…` paths a vendored ESM build imports, once each, in order.
pub fn vendor_imports(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut found: Vec<&str> = Vec::new();
    let mut at = 0;
    while let Some(offset) = text[at..].find("/vendor/") {
        let start = at + offset;
        at = start + 1;
        let Some(&quote) = start.checked_sub(1).and_then(|i| bytes.get(i)) else {
            continue;
        };
        if quote != b'"' && quote != b'\'' {
            continue;
        }
        let Some(len) = text[start..].find(quote as char) else {
            continue;
        };
        let path = &text[start..start + len];
        if !found.contains(&path) {
            found.push(path);
        }
        at = start + len;
    }
    found
}

/// What the app asked for: the ESM build or a file of the package.
pub fn asked_target(file: Option<&str>) -> Result<Target> {
    match file {
        Some(path) => {
            let path = path.trim_start_matches('/');
            super::lock::check_path(path)?;
            Ok(Target::File(path.to_string()))
        }
        None => Ok(Target::Esm(None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_split_into_package_and_range() {
        assert_eq!(
            parse_spec("chart.js").unwrap(),
            ("chart.js".into(), "latest".into())
        );
        assert_eq!(
            parse_spec("chart.js@4.4").unwrap(),
            ("chart.js".into(), "4.4".into())
        );
        assert_eq!(
            parse_spec("@hotwired/turbo@^8.0").unwrap(),
            ("@hotwired/turbo".into(), "^8.0".into())
        );
        assert_eq!(
            parse_spec("@hotwired/turbo").unwrap(),
            ("@hotwired/turbo".into(), "latest".into())
        );
        for bad in ["chart.js@", "../x", "x@1;rm", "@scope"] {
            assert!(parse_spec(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn imports_in_every_form_point_at_the_local_copies() {
        let text = "/**\n * Bundled by jsDelivr.\n */\n\
            import{Color as c}from\"/npm/@kurkle/color@0.3.4/+esm\";\
            import'/npm/lit-html@3.2.0/is-server.js/+esm';\
            export*from\"/npm/lit-html@3.2.0/+esm\";\
            const m=import(\"/npm/@lit/reactive-element@2.0.4/+esm\");\
            const w=\"/npm/x@1.0.0/file.wasm\";const p=\"see /npm/ docs\";\n\
            //# sourceMappingURL=/sm/abc.map";
        let imports = esm_imports(text).unwrap();
        let found: Vec<String> = imports.esm.iter().map(|(_, _, s)| s.npm_path()).collect();
        assert_eq!(
            found,
            [
                "/npm/@kurkle/color@0.3.4/+esm",
                "/npm/lit-html@3.2.0/is-server.js/+esm",
                "/npm/lit-html@3.2.0/+esm",
                "/npm/@lit/reactive-element@2.0.4/+esm",
            ]
        );
        assert_eq!(imports.other, ["/npm/x@1.0.0/file.wasm"]);
        assert_eq!(
            rewrite(text, &imports),
            "/**\n * Bundled by jsDelivr.\n */\n\
             import{Color as c}from\"/vendor/@kurkle/color@0.3.4.js\";\
             import'/vendor/lit-html@3.2.0/is-server.js';\
             export*from\"/vendor/lit-html@3.2.0.js\";\
             const m=import(\"/vendor/@lit/reactive-element@2.0.4.js\");\
             const w=\"/npm/x@1.0.0/file.wasm\";const p=\"see /npm/ docs\";"
        );
    }

    #[test]
    fn the_header_names_the_file_the_build_came_from() {
        let stimulus = Source::from_npm_path("@hotwired/stimulus@3.2.2/+esm").unwrap();
        let text = "/**\n * Bundled by jsDelivr using Rollup v4.62.2 and esbuild v0.28.1.\n \
                    * Original file: /npm/@hotwired/stimulus@3.2.2/dist/stimulus.js\n *\n \
                    * Do NOT use SRI with dynamically generated files!\n */\nclass G{}";
        assert_eq!(
            original_file(text, &stimulus).as_deref(),
            Some("dist/stimulus.js")
        );
        // Another package or version in the header, or none, says nothing.
        let other = Source::from_npm_path("@hotwired/stimulus@3.2.3/+esm").unwrap();
        assert_eq!(original_file(text, &other), None);
        assert_eq!(original_file("class G{}", &stimulus), None);
        assert_eq!(
            original_file(
                "/** x */\n// Original file: /npm/@hotwired/stimulus@3.2.2/dist/stimulus.js",
                &stimulus
            ),
            None,
            "only the header counts"
        );
    }

    #[test]
    fn an_import_moves_to_another_copy_in_every_quote() {
        let text = "import{a}from\"/vendor/lit-html@3.3.1.js\";export*from'/vendor/lit-html@3.3.1.js';\
                    const m=import(\"/vendor/lit-html@3.3.1.js\");import\"/vendor/lit-html@3.3.1.js.map\";";
        assert_eq!(
            retarget(text, "vendor/lit-html@3.3.1.js", "vendor/lit-html@3.3.2.js").unwrap(),
            "import{a}from\"/vendor/lit-html@3.3.2.js\";export*from'/vendor/lit-html@3.3.2.js';\
             const m=import(\"/vendor/lit-html@3.3.2.js\");import\"/vendor/lit-html@3.3.1.js.map\";"
        );
        assert_eq!(retarget(text, "vendor/x.js", "vendor/y.js"), None);
        assert_eq!(
            vendor_imports(text),
            ["/vendor/lit-html@3.3.1.js", "/vendor/lit-html@3.3.1.js.map"]
        );
    }

    #[test]
    fn every_section_of_the_package_json_counts() {
        let json = serde_json::json!({
            "dependencies": { "lit-html": "^3.3.0", "a": "^1" },
            "peerDependencies": { "@hotwired/stimulus": ">= 3" },
            "optionalDependencies": { "a": "~1.2", "b": { "not": "a string" } },
            "devDependencies": { "typescript": "^5" },
        });
        let declared = declared_in(&json);
        assert_eq!(declared["lit-html"], ["^3.3.0"]);
        assert_eq!(declared["@hotwired/stimulus"], [">= 3"]);
        assert_eq!(declared["a"], ["^1", "~1.2"]);
        assert_eq!(declared["b"], ["?"]);
        assert!(!declared.contains_key("typescript"));
    }

    #[test]
    fn a_bad_import_in_the_build_is_an_error() {
        let error = esm_imports("import\"/npm/../../x@1/+esm\";").unwrap_err();
        assert!(
            format!("{error:#}").contains("the build imports"),
            "{error:#}"
        );
    }

    #[test]
    fn imports_by_name_or_relative_path_are_found_in_a_package_file() {
        let text = "import { a } from \"lit\";\nimport './side.js';\nexport * from '/vendor/x.js';\n\
                    const y = await import(\"https://example.com/y.js\");\nconst from = 1; reform(\"z\");\n\
                    import(\"./lazy.js\")";
        assert_eq!(unresolved_imports(text), ["lit", "./side.js", "./lazy.js"]);
        let turbo = include_str!("../../../../rwfw-app/web/vendor/turbo.min.js");
        let stimulus = include_str!("../../../../rwfw-app/web/vendor/stimulus.min.js");
        assert!(unresolved_imports(turbo).is_empty());
        assert!(unresolved_imports(stimulus).is_empty());
    }
}
