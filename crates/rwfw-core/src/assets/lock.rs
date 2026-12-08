//! `web/vendor.lock`: what is vendored, where it came from, and the SHA-384 of each copy.
//!
//! The file is TOML, one table per vendored file, written by `rwfw vendor add` and
//! `rwfw vendor remove`. The import map reads it here, and so does the CLI: one lock, one reader.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result, bail};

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
    /// Fields this reader does not know, kept as they were.
    pub extra: Vec<(String, toml::Value)>,
}

impl Entry {
    /// Whether the file is a JavaScript module: `.js` or `.mjs`.
    pub fn is_module(&self) -> bool {
        is_module_path(&self.file)
    }
}

/// Whether `path` names a JavaScript module: `.js` or `.mjs`.
pub fn is_module_path(path: &str) -> bool {
    path.ends_with(".js") || path.ends_with(".mjs")
}

/// The entries of a `vendor.lock`, in the order of the file.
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

    /// The names the import map gives the JS files the app asked for, each with the key of its
    /// entry. A dependency gets no name: the files that import it name its path.
    ///
    /// - The ESM build: the package (`chart.js`), or `<package>/<subpath>` for a subpath.
    /// - A file of the package (`--file`): `<package>/<path>`, and also the package when it is
    ///   the only JS file the app asked for from that package (`@hotwired/turbo`).
    ///
    /// When two entries would get the same name, the first in the lock keeps it.
    pub fn import_names(&self) -> BTreeMap<String, String> {
        let asked: Vec<(&str, Source)> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.dependency && entry.is_module())
            .filter_map(|(key, entry)| Some((key.as_str(), Source::from_url(&entry.source).ok()?)))
            .collect();
        let mut names = BTreeMap::new();
        for (key, source) in &asked {
            let only_one = asked
                .iter()
                .filter(|(_, other)| other.package == source.package)
                .count()
                == 1;
            let mut own = vec![source.asked_key()];
            if only_one && matches!(source.target, Target::File(_)) {
                own.push(source.package.clone());
            }
            for name in own {
                names.entry(name).or_insert_with(|| (*key).to_string());
            }
        }
        names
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
            Target::Esm(Some(subpath)) if is_module_path(subpath) => format!("{base}/{subpath}"),
            Target::Esm(Some(subpath)) => format!("{base}/{subpath}.js"),
            Target::File(path) => format!("{base}/{path}"),
        }
    }

    /// The key of an entry the app asked for, and its name in the import map: the package for the
    /// ESM build, `<package>/<path>` for a subpath or a file of it.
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
pub(crate) mod tests {
    use super::*;

    pub(crate) const RWFW_APP_LOCK: &str = include_str!("../../../rwfw-app/web/vendor.lock");

    pub(crate) fn entry(file: &str, source: &str, requires: &[&str], dependency: bool) -> Entry {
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
    fn it_reads_the_rwfw_app_lock() {
        let lock = Lock::parse(RWFW_APP_LOCK).unwrap();
        let keys: Vec<&str> = lock.entries.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["turbo", "stimulus"]);
        let turbo = lock.get("turbo").unwrap();
        assert_eq!(turbo.file, "vendor/turbo.min.js");
        assert!(turbo.is_module());
        assert!(!turbo.dependency);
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

    fn npm(path: &str) -> String {
        format!("{CDN_ORIGIN}/npm/{path}")
    }

    #[test]
    fn names_come_from_the_entries_the_app_asked_for() {
        let mut lock = Lock::default();
        // The ESM build, its dependency, and a subpath.
        lock.insert(
            "chart.js",
            entry(
                "vendor/chart.js@4.4.9.js",
                &npm("chart.js@4.4.9/+esm"),
                &["@kurkle/color@0.3.4"],
                false,
            ),
        );
        lock.insert(
            "@kurkle/color@0.3.4",
            entry(
                "vendor/@kurkle/color@0.3.4.js",
                &npm("@kurkle/color@0.3.4/+esm"),
                &[],
                true,
            ),
        );
        lock.insert(
            "lit/decorators.js",
            entry(
                "vendor/lit@3.3.1/decorators.js",
                &npm("lit@3.3.1/decorators.js/+esm"),
                &[],
                false,
            ),
        );
        // The only JS file of its package: it gets the package's name too.
        lock.insert(
            "turbo",
            entry(
                "vendor/turbo.min.js",
                &npm("@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js"),
                &[],
                false,
            ),
        );
        // Two files of one package: only their paths.
        lock.insert(
            "flatpickr/dist/esm/index.js",
            entry(
                "vendor/flatpickr@4.6.13/dist/esm/index.js",
                &npm("flatpickr@4.6.13/dist/esm/index.js"),
                &[],
                false,
            ),
        );
        lock.insert(
            "flatpickr/dist/esm/l10n/pt.js",
            entry(
                "vendor/flatpickr@4.6.13/dist/esm/l10n/pt.js",
                &npm("flatpickr@4.6.13/dist/esm/l10n/pt.js"),
                &[],
                false,
            ),
        );
        // Not JS, or not from jsDelivr: no name.
        lock.insert(
            "flatpickr/dist/flatpickr.min.css",
            entry(
                "vendor/flatpickr@4.6.13/dist/flatpickr.min.css",
                &npm("flatpickr@4.6.13/dist/flatpickr.min.css"),
                &[],
                false,
            ),
        );
        lock.insert(
            "local",
            entry(
                "vendor/local.js",
                "https://example.com/local.js",
                &[],
                false,
            ),
        );

        let names = lock.import_names();
        let pairs: Vec<(&str, &str)> = names
            .iter()
            .map(|(name, key)| (name.as_str(), key.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("@hotwired/turbo", "turbo"),
                ("@hotwired/turbo/dist/turbo.es2017-esm.js", "turbo"),
                ("chart.js", "chart.js"),
                ("flatpickr/dist/esm/index.js", "flatpickr/dist/esm/index.js"),
                (
                    "flatpickr/dist/esm/l10n/pt.js",
                    "flatpickr/dist/esm/l10n/pt.js"
                ),
                ("lit/decorators.js", "lit/decorators.js"),
            ]
        );
    }

    #[test]
    fn the_rwfw_app_lock_names_turbo_and_stimulus() {
        let names = Lock::parse(RWFW_APP_LOCK).unwrap().import_names();
        assert_eq!(names["@hotwired/turbo"], "turbo");
        assert_eq!(names["@hotwired/stimulus"], "stimulus");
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
}
