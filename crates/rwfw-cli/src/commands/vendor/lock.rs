//! `web/vendor.lock`: what is vendored, where it came from, and the SHA-384 of each copy.
//!
//! The file is TOML, one table per vendored file. The CLI writes it whole, in a fixed order: the
//! entries the app asked for, as they were added, then the dependencies, by key.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use sha2::{Digest, Sha384};

pub const HEADER: &str = "# Vendored frontend files — pinned, with the SHA-384 of the copy in this repository (no npm).\n\
# Managed by `rwfw vendor add` and `rwfw vendor remove`; check it in CI with `rwfw vendor verify`.\n";

/// Where every `source` points: the files are downloaded from here, or from the test server that
/// stands in for it.
pub const CDN_ORIGIN: &str = "https://cdn.jsdelivr.net";

/// One vendored file.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub version: String,
    /// Relative to the `web/` folder: `vendor/chart.js@4.4.9.js`.
    pub file: String,
    pub source: String,
    /// `sha384-<base64>` of the file in the repository.
    pub integrity: String,
    /// The keys of the entries this file imports.
    pub requires: Vec<String>,
    /// It came in because another entry imports it; the app did not ask for it.
    pub dependency: bool,
    /// Fields the CLI does not know, kept as they were.
    pub extra: Vec<(String, toml::Value)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lock {
    pub entries: Vec<(String, Entry)>,
}

impl Lock {
    pub fn parse(text: &str) -> Result<Self> {
        let table: toml::Table = text.parse().context("vendor.lock is not valid TOML")?;
        let mut entries = Vec::new();
        for (key, value) in table {
            let toml::Value::Table(fields) = value else {
                bail!("vendor.lock: `{key}` is not a table");
            };
            entries.push((key.clone(), entry(&key, fields)?));
        }
        Ok(Self { entries })
    }

    /// The lock as the CLI writes it.
    pub fn render(&self) -> String {
        let mut out = String::from(HEADER);
        let asked = self.entries.iter().filter(|(_, entry)| !entry.dependency);
        let mut dependencies: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.dependency)
            .collect();
        dependencies.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, entry) in asked.chain(dependencies) {
            out.push('\n');
            out.push_str(&format!("[{}]\n", toml_key(key)));
            out.push_str(&format!("version = {}\n", toml_string(&entry.version)));
            out.push_str(&format!("file = {}\n", toml_string(&entry.file)));
            out.push_str(&format!("source = {}\n", toml_string(&entry.source)));
            out.push_str(&format!("integrity = {}\n", toml_string(&entry.integrity)));
            if !entry.requires.is_empty() {
                let keys: Vec<String> = entry.requires.iter().map(|k| toml_string(k)).collect();
                out.push_str(&format!("requires = [{}]\n", keys.join(", ")));
            }
            if entry.dependency {
                out.push_str("dependency = true\n");
            }
            for (name, value) in &entry.extra {
                out.push_str(&format!("{} = {}\n", toml_key(name), value));
            }
        }
        out
    }

    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, entry)| entry)
    }

    /// The key of the entry downloaded from `source`.
    pub fn key_of_source(&self, source: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(_, entry)| entry.source == source)
            .map(|(key, _)| key.as_str())
    }

    /// Put `entry` under `key`: in place when the key is there, at the end otherwise.
    pub fn insert(&mut self, key: &str, entry: Entry) {
        match self.entries.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = entry,
            None => self.entries.push((key.to_string(), entry)),
        }
    }

    pub fn remove(&mut self, key: &str) {
        self.entries.retain(|(k, _)| k != key);
    }

    /// Give the entry `from` the key `to`, in its place, and in every `requires` that names it.
    pub fn rename(&mut self, from: &str, to: &str) {
        for (key, entry) in &mut self.entries {
            if key == from {
                *key = to.to_string();
            }
            for required in &mut entry.requires {
                if required == from {
                    *required = to.to_string();
                }
            }
        }
    }

    /// Drop the dependencies no entry the app asked for reaches. Returns their keys.
    pub fn collect_garbage(&mut self) -> Vec<String> {
        let index: HashMap<&str, &Entry> = self
            .entries
            .iter()
            .map(|(key, entry)| (key.as_str(), entry))
            .collect();
        let mut reached: BTreeSet<String> = BTreeSet::new();
        let mut stack: Vec<&str> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.dependency)
            .map(|(key, _)| key.as_str())
            .collect();
        while let Some(key) = stack.pop() {
            if !reached.insert(key.to_string()) {
                continue;
            }
            if let Some(entry) = index.get(key) {
                stack.extend(entry.requires.iter().map(String::as_str));
            }
        }
        let dropped: Vec<String> = self
            .entries
            .iter()
            .filter(|(key, _)| !reached.contains(key))
            .map(|(key, _)| key.clone())
            .collect();
        self.entries.retain(|(key, _)| reached.contains(key));
        dropped
    }

    /// Every `file`, once.
    pub fn files(&self) -> BTreeSet<String> {
        self.entries
            .iter()
            .map(|(_, entry)| entry.file.clone())
            .collect()
    }
}

fn entry(key: &str, mut fields: toml::Table) -> Result<Entry> {
    let mut text = |name: &str| -> Result<String> {
        match fields.remove(name) {
            Some(toml::Value::String(value)) if !value.is_empty() => Ok(value),
            Some(_) => bail!("vendor.lock: `{name}` of [{key}] must be a non-empty string"),
            None => bail!("vendor.lock: [{key}] has no `{name}`"),
        }
    };
    let version = text("version")?;
    let file = text("file")?;
    let source = text("source")?;
    let integrity = text("integrity")?;
    let requires = match fields.remove("requires") {
        None => Vec::new(),
        Some(toml::Value::Array(items)) => items
            .into_iter()
            .map(|item| match item {
                toml::Value::String(key) => Ok(key),
                _ => bail!("vendor.lock: `requires` of [{key}] must list strings"),
            })
            .collect::<Result<_>>()?,
        Some(_) => bail!("vendor.lock: `requires` of [{key}] must be a list"),
    };
    let dependency = match fields.remove("dependency") {
        None => false,
        Some(toml::Value::Boolean(value)) => value,
        Some(_) => bail!("vendor.lock: `dependency` of [{key}] must be true or false"),
    };
    Ok(Entry {
        version,
        file,
        source,
        integrity,
        requires,
        dependency,
        extra: fields.into_iter().collect(),
    })
}

/// A key as TOML writes it: bare when it can be, quoted otherwise (`["chart.js"]`).
fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        key.to_string()
    } else {
        toml_string(key)
    }
}

fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `sha384-<base64>`: the value of an `integrity` attribute.
pub fn integrity_of(bytes: &[u8]) -> String {
    format!(
        "sha384-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha384::digest(bytes))
    )
}

/// What a jsDelivr URL names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Source {
    pub package: String,
    pub version: String,
    pub target: Target,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    /// `/npm/<package>@<version>[/<subpath>]/+esm`: jsDelivr's ESM build.
    Esm(Option<String>),
    /// `/npm/<package>@<version>/<path>`: a file of the package, byte for byte.
    File(String),
}

impl Source {
    /// Read a `source` URL of the lock.
    pub fn from_url(url: &str) -> Result<Self> {
        let Some(path) = url
            .strip_prefix(CDN_ORIGIN)
            .and_then(|rest| rest.strip_prefix("/npm/"))
        else {
            bail!("{url} is not a {CDN_ORIGIN}/npm/ URL");
        };
        Self::from_npm_path(path).with_context(|| format!("source {url}"))
    }

    /// Read what follows `/npm/`: `chart.js@4.4.9/+esm`, `lit-html@3.2.0/is-server.js/+esm`,
    /// `@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js`.
    pub fn from_npm_path(path: &str) -> Result<Self> {
        let name_end = if path.starts_with('@') {
            let slash = path.find('/').context("a scoped package needs a name")?;
            slash
                + 1
                + path[slash + 1..]
                    .find('@')
                    .context("the package has no version")?
        } else {
            path.find('@').context("the package has no version")?
        };
        let package = &path[..name_end];
        let rest = &path[name_end + 1..];
        let (version, rest) = rest.split_once('/').unwrap_or((rest, ""));
        check_package(package)?;
        check_version(version)?;
        let target = if rest == "+esm" {
            Target::Esm(None)
        } else if let Some(subpath) = rest.strip_suffix("/+esm") {
            check_path(subpath)?;
            Target::Esm(Some(subpath.to_string()))
        } else {
            check_path(rest)?;
            Target::File(rest.to_string())
        };
        Ok(Self {
            package: package.to_string(),
            version: version.to_string(),
            target,
        })
    }

    /// `/npm/chart.js@4.4.9/+esm`
    pub fn npm_path(&self) -> String {
        let base = format!("/npm/{}@{}", self.package, self.version);
        match &self.target {
            Target::Esm(None) => format!("{base}/+esm"),
            Target::Esm(Some(subpath)) => format!("{base}/{subpath}/+esm"),
            Target::File(path) => format!("{base}/{path}"),
        }
    }

    pub fn url(&self) -> String {
        format!("{CDN_ORIGIN}{}", self.npm_path())
    }

    /// Where a new entry for this source goes, under `web/`: the URL, with the version.
    pub fn default_file(&self) -> String {
        let base = format!("vendor/{}@{}", self.package, self.version);
        match &self.target {
            Target::Esm(None) => format!("{base}.js"),
            Target::Esm(Some(subpath)) if subpath.ends_with(".js") || subpath.ends_with(".mjs") => {
                format!("{base}/{subpath}")
            }
            Target::Esm(Some(subpath)) => format!("{base}/{subpath}.js"),
            Target::File(path) => format!("{base}/{path}"),
        }
    }

    /// The key of an entry the app asked for: the package for the ESM build, `<package>/<path>`
    /// for a file of it.
    pub fn asked_key(&self) -> String {
        match &self.target {
            Target::Esm(None) => self.package.clone(),
            Target::Esm(Some(subpath)) => format!("{}/{subpath}", self.package),
            Target::File(path) => format!("{}/{path}", self.package),
        }
    }

    /// The key of a dependency: `<package>@<version>[/<subpath>]`.
    pub fn dependency_key(&self) -> String {
        match &self.target {
            Target::Esm(None) => format!("{}@{}", self.package, self.version),
            Target::Esm(Some(subpath)) | Target::File(subpath) => {
                format!("{}@{}/{subpath}", self.package, self.version)
            }
        }
    }

    pub fn is_esm(&self) -> bool {
        matches!(self.target, Target::Esm(_))
    }
}

/// An npm package name: `chart.js`, `@hotwired/turbo`.
pub fn check_package(name: &str) -> Result<()> {
    let part_ok = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-'))
    };
    let ok = name.len() <= 214
        && match name.strip_prefix('@') {
            Some(scoped) => scoped
                .split_once('/')
                .is_some_and(|(scope, rest)| part_ok(scope) && part_ok(rest)),
            None => part_ok(name),
        };
    if ok {
        Ok(())
    } else {
        bail!("`{name}` is not an npm package name")
    }
}

/// An exact version: `4.4.9`, `1.0.0-beta.2+build.5`.
pub fn check_version(version: &str) -> Result<()> {
    let ok = version
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'));
    if ok {
        Ok(())
    } else {
        bail!("`{version}` is not a version")
    }
}

/// A path inside a package: `dist/turbo.es2017-esm.js`.
pub fn check_path(path: &str) -> Result<()> {
    let ok = path.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-' | '@' | '+')
            })
    });
    if ok {
        Ok(())
    } else {
        bail!("`{path}` is not a path inside a package")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RWFW_APP_LOCK: &str = include_str!("../../../../rwfw-app/web/vendor.lock");

    fn entry(file: &str, source: &str, requires: &[&str], dependency: bool) -> Entry {
        Entry {
            version: "1.0.0".into(),
            file: file.into(),
            source: source.into(),
            integrity: "sha384-x".into(),
            requires: requires.iter().map(|k| (*k).to_string()).collect(),
            dependency,
            extra: Vec::new(),
        }
    }

    #[test]
    fn the_rwfw_app_lock_comes_back_the_same_but_for_the_header() {
        let lock = Lock::parse(RWFW_APP_LOCK).unwrap();
        assert_eq!(lock.entries.len(), 2);
        assert_eq!(lock.entries[0].0, "turbo");
        let body = |text: &str| {
            text.lines()
                .skip_while(|l| l.starts_with('#'))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(body(&lock.render()), body(RWFW_APP_LOCK));
        assert!(lock.render().starts_with(HEADER));
    }

    #[test]
    fn keys_with_dots_and_slashes_are_quoted_and_dependencies_come_last() {
        let mut lock = Lock::default();
        lock.insert(
            "@kurkle/color@0.3.4",
            entry("vendor/@kurkle/color@0.3.4.js", "s1", &[], true),
        );
        lock.insert(
            "chart.js",
            entry(
                "vendor/chart.js@4.4.9.js",
                "s2",
                &["@kurkle/color@0.3.4"],
                false,
            ),
        );
        lock.entries[1]
            .1
            .extra
            .push(("note".into(), toml::Value::String("kept".into())));
        let text = lock.render();
        assert!(
            text.contains(
                "\n[\"chart.js\"]\nversion = \"1.0.0\"\nfile = \"vendor/chart.js@4.4.9.js\"\nsource = \"s2\"\n\
                 integrity = \"sha384-x\"\nrequires = [\"@kurkle/color@0.3.4\"]\nnote = \"kept\"\n\n\
                 [\"@kurkle/color@0.3.4\"]\n"
            ),
            "{text}"
        );
        assert!(text.contains("dependency = true\n"), "{text}");
        assert_eq!(Lock::parse(&text).unwrap().render(), text);
    }

    #[test]
    fn a_broken_lock_says_what_is_wrong() {
        for (text, problem) in [
            ("[turbo]\nversion = \"1\"\n", "[turbo] has no `file`"),
            ("turbo = 1\n", "`turbo` is not a table"),
            (
                "[turbo]\nversion = \"1\"\nfile = \"f\"\nsource = \"s\"\nintegrity = \"i\"\nrequires = \"x\"\n",
                "must be a list",
            ),
            ("[turbo\n", "not valid TOML"),
        ] {
            let error = format!("{:#}", Lock::parse(text).unwrap_err());
            assert!(error.contains(problem), "{text}: {error}");
        }
    }

    #[test]
    fn garbage_is_what_no_asked_entry_reaches() {
        let mut lock = Lock::default();
        lock.insert("a", entry("vendor/a.js", "sa", &["b@1"], false));
        lock.insert("b@1", entry("vendor/b.js", "sb", &["c@1"], true));
        lock.insert("c@1", entry("vendor/c.js", "sc", &[], true));
        lock.insert("d@1", entry("vendor/d.js", "sd", &[], true));
        assert_eq!(lock.collect_garbage(), ["d@1"]);
        lock.remove("a");
        assert_eq!(lock.collect_garbage(), ["b@1", "c@1"]);
        assert!(lock.entries.is_empty());
    }

    #[test]
    fn sources_map_to_files_and_keys() {
        let cases = [
            (
                "chart.js@4.4.9/+esm",
                "vendor/chart.js@4.4.9.js",
                "chart.js",
                "chart.js@4.4.9",
            ),
            (
                "@kurkle/color@0.3.4/+esm",
                "vendor/@kurkle/color@0.3.4.js",
                "@kurkle/color",
                "@kurkle/color@0.3.4",
            ),
            (
                "lit-html@3.2.0/is-server.js/+esm",
                "vendor/lit-html@3.2.0/is-server.js",
                "lit-html/is-server.js",
                "lit-html@3.2.0/is-server.js",
            ),
            (
                "@codemirror/x@1.0.0/dist/view/+esm",
                "vendor/@codemirror/x@1.0.0/dist/view.js",
                "@codemirror/x/dist/view",
                "@codemirror/x@1.0.0/dist/view",
            ),
            (
                "@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js",
                "vendor/@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js",
                "@hotwired/turbo/dist/turbo.es2017-esm.js",
                "@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js",
            ),
        ];
        for (path, file, asked, dependency) in cases {
            let source = Source::from_npm_path(path).unwrap();
            assert_eq!(source.npm_path(), format!("/npm/{path}"));
            assert_eq!(source.default_file(), file, "{path}");
            assert_eq!(source.asked_key(), asked, "{path}");
            assert_eq!(source.dependency_key(), dependency, "{path}");
            assert_eq!(Source::from_url(&source.url()).unwrap(), source);
        }
    }

    #[test]
    fn names_versions_and_paths_that_could_leave_the_folder_are_refused() {
        for path in [
            "chart.js/+esm",
            "../x@1/+esm",
            "x@1/../../etc/passwd",
            "x@1/a//b",
            "@scope@1/+esm",
            "x@1 2/+esm",
            "x@/+esm",
            "x@1/",
        ] {
            assert!(Source::from_npm_path(path).is_err(), "{path}");
        }
        assert!(Source::from_url("https://unpkg.com/npm/x@1/+esm").is_err());
        assert!(check_package("Chart.js").is_ok());
        assert!(check_package(".hidden").is_err());
        assert!(check_version("1.0.0-beta.2+build.5").is_ok());
        assert!(check_version("^4").is_err());
    }

    #[test]
    fn integrity_is_sha384_in_base64() {
        // printf abc | openssl dgst -sha384 -binary | base64
        assert_eq!(
            integrity_of(b"abc"),
            "sha384-ywB1P0WjXou1oD1pmsZQBycsMqsO3tFjGotgWkP/W+2AhgcroefMI1i67KE0yCWn"
        );
    }
}
