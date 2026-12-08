//! One copy of each vendored module (R11a).
//!
//! jsDelivr resolves an ESM build's dependency ranges when it builds it, so packages built at
//! different times import different versions of the same dependency. After every `add`, each
//! import between vendored files moves to the newest copy of the same module that the importer's
//! `package.json` range accepts, the way npm keeps one copy in `node_modules`. A copy nobody
//! imports any more goes with the lock's garbage.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use semver::Version;

use super::jsdelivr;
use super::lock::{Entry, Lock, Source, Target, integrity_of};
use super::range::{self, Range};

/// The ranges a `package.json` gives each dependency, from `dependencies`, `peerDependencies` and
/// `optionalDependencies`: every one that names it.
pub type Declared = BTreeMap<String, Vec<String>>;

/// `(package, version)` of an importer → what its `package.json` declares.
pub type DeclaredBy = BTreeMap<(String, String), Declared>;

/// The text of the vendored modules the CLI may read and rewrite, by `file`: the new downloads,
/// and the files on disk that match the lock.
pub type Texts = BTreeMap<String, String>;

/// An import that moves to a better copy.
#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    /// Keys in the lock.
    pub importer: String,
    pub from: String,
    pub to: String,
    /// What the importer's `package.json` asks for.
    pub ranges: Vec<String>,
}

/// An import that stays, though a better copy is there.
#[derive(Debug, Clone, PartialEq)]
pub struct Stay {
    pub importer: String,
    pub imported: String,
    pub why: Why,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Why {
    /// The importer's ranges accept none of the better copies.
    Outside(Vec<String>),
    /// The importer's `package.json` does not name the package, or names it in a form this does
    /// not read.
    Unknown,
    /// The importer's file does not match the lock: it is not rewritten.
    Changed,
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub moves: Vec<Move>,
    pub stays: Vec<Stay>,
}

struct Module<'a> {
    key: &'a str,
    entry: &'a Entry,
    source: Source,
    version: Version,
    /// An ESM build: the file of the package jsDelivr built it from.
    original: Option<String>,
    /// A file of the package that loads on its own: it imports nothing by name or relative path.
    standalone: bool,
}

impl Module<'_> {
    /// The order among copies of one module: the version, then a copy the app asked for, then a
    /// file of the package (the app's own `stimulus.min.js` before a build of the same file).
    fn rank(&self) -> (&Version, bool, bool) {
        (
            &self.version,
            !self.entry.dependency,
            matches!(self.source.target, Target::File(_)),
        )
    }
}

fn modules<'a>(lock: &'a Lock, texts: &Texts) -> BTreeMap<&'a str, Module<'a>> {
    lock.entries
        .iter()
        .filter(|(_, entry)| entry.is_module())
        .filter_map(|(key, entry)| {
            let source = Source::from_url(&entry.source).ok()?;
            let version = range::version(&source.version)?;
            let text = texts.get(&entry.file);
            let original = match &source.target {
                Target::Esm(_) => text.and_then(|text| jsdelivr::original_file(text, &source)),
                Target::File(_) => None,
            };
            let standalone = matches!(source.target, Target::File(_))
                && text.is_some_and(|text| jsdelivr::unresolved_imports(text).is_empty());
            Some((
                key.as_str(),
                Module {
                    key,
                    entry,
                    source,
                    version,
                    original,
                    standalone,
                },
            ))
        })
        .collect()
}

/// Whether `candidate` can stand in for `current`: another copy of the same file of the package.
fn same_module(current: &Module, candidate: &Module) -> bool {
    if current.key == candidate.key || current.source.package != candidate.source.package {
        return false;
    }
    match (&current.source.target, &candidate.source.target) {
        (Target::Esm(a), Target::Esm(b)) => a == b,
        (Target::Esm(_), Target::File(path)) => {
            candidate.standalone && current.original.as_deref() == Some(path.as_str())
        }
        (Target::File(a), Target::File(b)) => candidate.standalone && a == b,
        (Target::File(path), Target::Esm(_)) => {
            candidate.original.as_deref() == Some(path.as_str())
        }
    }
}

/// The imports between files of different packages: `(importer, imported)`.
fn imports<'m, 'a>(
    modules: &'m BTreeMap<&'a str, Module<'a>>,
) -> Vec<(&'m Module<'a>, &'m Module<'a>)> {
    let mut found = Vec::new();
    for importer in modules.values() {
        for key in &importer.entry.requires {
            if let Some(imported) = modules.get(key.as_str())
                && imported.source.package != importer.source.package
            {
                found.push((importer, imported));
            }
        }
    }
    found
}

/// The copies that rank above `imported`, the best first.
fn better<'m, 'a>(
    modules: &'m BTreeMap<&'a str, Module<'a>>,
    imported: &Module,
) -> Vec<&'m Module<'a>> {
    let mut found: Vec<&Module> = modules
        .values()
        .filter(|candidate| same_module(imported, candidate) && candidate.rank() > imported.rank())
        .collect();
    found.sort_by(|a, b| b.rank().cmp(&a.rank()));
    found
}

/// The importers, as `(package, version)`, whose `package.json` the plan reads: those that can
/// be rewritten and import a module that has a better copy.
pub fn wanted(lock: &Lock, texts: &Texts) -> BTreeSet<(String, String)> {
    let modules = modules(lock, texts);
    imports(&modules)
        .into_iter()
        .filter(|(importer, imported)| {
            texts.contains_key(&importer.entry.file) && !better(&modules, imported).is_empty()
        })
        .map(|(importer, _)| {
            (
                importer.source.package.clone(),
                importer.source.version.clone(),
            )
        })
        .collect()
}

/// Where each import goes: the best copy the importer's ranges accept, or nowhere.
pub fn plan(lock: &Lock, texts: &Texts, declared: &DeclaredBy) -> Plan {
    let modules = modules(lock, texts);
    let mut plan = Plan::default();
    for (importer, imported) in imports(&modules) {
        let better = better(&modules, imported);
        if better.is_empty() {
            continue;
        }
        let stay = |why| Stay {
            importer: importer.key.to_string(),
            imported: imported.key.to_string(),
            why,
        };
        if !texts.contains_key(&importer.entry.file) {
            plan.stays.push(stay(Why::Changed));
            continue;
        }
        let ranges = declared
            .get(&(
                importer.source.package.clone(),
                importer.source.version.clone(),
            ))
            .and_then(|declared| declared.get(&imported.source.package))
            .cloned()
            .unwrap_or_default();
        let parsed: Option<Vec<Range>> = if ranges.is_empty() {
            None
        } else {
            ranges.iter().map(|range| Range::parse(range)).collect()
        };
        let Some(parsed) = parsed else {
            plan.stays.push(stay(Why::Unknown));
            continue;
        };
        match better
            .into_iter()
            .find(|candidate| parsed.iter().all(|range| range.accepts(&candidate.version)))
        {
            Some(to) => plan.moves.push(Move {
                importer: importer.key.to_string(),
                from: imported.key.to_string(),
                to: to.key.to_string(),
                ranges,
            }),
            None => plan.stays.push(stay(Why::Outside(ranges))),
        }
    }
    plan
}

/// Point each moved import at its new copy: in the importer's text, its `requires` and its
/// `integrity`. Returns the rewritten files and their bytes.
pub fn apply(plan: &Plan, lock: &mut Lock, texts: &mut Texts) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut rewritten = BTreeMap::new();
    for step in &plan.moves {
        let (Some(from), Some(to)) = (lock.get(&step.from), lock.get(&step.to)) else {
            continue;
        };
        let (from_file, to_file) = (from.file.clone(), to.file.clone());
        let Some((_, importer)) = lock
            .entries
            .iter_mut()
            .find(|(key, _)| *key == step.importer)
        else {
            continue;
        };
        let Some(text) = texts.get(&importer.file) else {
            continue;
        };
        let Some(text) = jsdelivr::retarget(text, &from_file, &to_file) else {
            bail!(
                "{} does not import /{from_file}, though vendor.lock says [{}] requires [{}]; \
                 run `rwfw vendor verify`",
                importer.file,
                step.importer,
                step.from
            );
        };
        let mut requires = Vec::new();
        for key in importer.requires.drain(..) {
            let key = if key == step.from {
                step.to.clone()
            } else {
                key
            };
            if !requires.contains(&key) {
                requires.push(key);
            }
        }
        importer.requires = requires;
        importer.integrity = integrity_of(text.as_bytes());
        rewritten.insert(importer.file.clone(), text.clone().into_bytes());
        texts.insert(importer.file.clone(), text);
    }
    Ok(rewritten)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "/**\n * Bundled by jsDelivr using Rollup v4.62.2 and esbuild v0.28.1.\n";

    /// A lock and the texts of its files, built from `(key, source path, requires, dependency)`.
    struct Fixture {
        lock: Lock,
        texts: Texts,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                lock: Lock::default(),
                texts: Texts::new(),
            }
        }

        /// An ESM build at `npm_path` (`lit-html@3.3.1/+esm`) that imports `requires`.
        fn esm(self, key: &str, npm_path: &str, requires: &[&str], dependency: bool) -> Self {
            let source = Source::from_npm_path(npm_path).unwrap();
            let original = match &source.target {
                Target::Esm(Some(subpath)) => subpath.clone(),
                _ => "index.js".to_string(),
            };
            self.esm_of(key, npm_path, &original, requires, dependency)
        }

        /// An ESM build whose header says jsDelivr built it from `original`.
        fn esm_of(
            self,
            key: &str,
            npm_path: &str,
            original: &str,
            requires: &[&str],
            dependency: bool,
        ) -> Self {
            let source = Source::from_npm_path(npm_path).unwrap();
            let file = source.default_file();
            let mut text = format!(
                "{HEADER} * Original file: /npm/{}@{}/{original}\n */\n",
                source.package, source.version
            );
            for key in requires {
                let imported = self.lock.get(key).unwrap_or_else(|| panic!("{key} first"));
                text.push_str(&format!("import\"/{}\";", imported.file));
            }
            self.add(key, &source, file, text, requires, dependency)
        }

        /// A file of a package (`--file`), with `text`.
        fn file(self, key: &str, npm_path: &str, file: &str, text: &str) -> Self {
            let source = Source::from_npm_path(npm_path).unwrap();
            self.add(key, &source, file.to_string(), text.to_string(), &[], false)
        }

        fn add(
            mut self,
            key: &str,
            source: &Source,
            file: String,
            text: String,
            requires: &[&str],
            dependency: bool,
        ) -> Self {
            self.lock.insert(
                key,
                Entry {
                    version: source.version.clone(),
                    file: file.clone(),
                    source: source.url(),
                    integrity: integrity_of(text.as_bytes()),
                    requires: requires.iter().map(|key| key.to_string()).collect(),
                    dependency,
                    extra: Vec::new(),
                },
            );
            self.texts.insert(file, text);
            self
        }
    }

    /// `(package, version, [(dependency, range)])`
    type Asks<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

    fn declared(entries: &[Asks]) -> DeclaredBy {
        entries
            .iter()
            .map(|(package, version, ranges)| {
                (
                    (package.to_string(), version.to_string()),
                    ranges
                        .iter()
                        .map(|(name, range)| (name.to_string(), vec![range.to_string()]))
                        .collect(),
                )
            })
            .collect()
    }

    /// Today's `lit@3.3.3` on jsDelivr: `lit-element` was built against older copies.
    fn lit() -> Fixture {
        Fixture::new()
            .esm(
                "@lit/reactive-element@2.1.1",
                "@lit/reactive-element@2.1.1/+esm",
                &[],
                true,
            )
            .esm("lit-html@3.3.1", "lit-html@3.3.1/+esm", &[], true)
            .esm(
                "@lit/reactive-element@2.1.2",
                "@lit/reactive-element@2.1.2/+esm",
                &[],
                true,
            )
            .esm("lit-html@3.3.2", "lit-html@3.3.2/+esm", &[], true)
            .esm(
                "lit-html@3.3.2/is-server.js",
                "lit-html@3.3.2/is-server.js/+esm",
                &[],
                true,
            )
            .esm(
                "lit-element@4.2.2/lit-element.js",
                "lit-element@4.2.2/lit-element.js/+esm",
                &["@lit/reactive-element@2.1.1", "lit-html@3.3.1"],
                true,
            )
            .esm(
                "lit",
                "lit@3.3.3/+esm",
                &[
                    "@lit/reactive-element@2.1.2",
                    "lit-html@3.3.2",
                    "lit-element@4.2.2/lit-element.js",
                    "lit-html@3.3.2/is-server.js",
                ],
                false,
            )
    }

    fn lit_element_asks(lit_html: &str) -> DeclaredBy {
        declared(&[(
            "lit-element",
            "4.2.2",
            &[("lit-html", lit_html), ("@lit/reactive-element", "^2.1.0")],
        )])
    }

    #[test]
    fn the_lit_of_today_comes_down_to_five_files() {
        let mut fixture = lit();
        assert_eq!(
            wanted(&fixture.lock, &fixture.texts),
            BTreeSet::from([("lit-element".to_string(), "4.2.2".to_string())])
        );
        let plan = plan(&fixture.lock, &fixture.texts, &lit_element_asks("^3.3.0"));
        assert_eq!(
            plan.moves,
            [
                Move {
                    importer: "lit-element@4.2.2/lit-element.js".into(),
                    from: "@lit/reactive-element@2.1.1".into(),
                    to: "@lit/reactive-element@2.1.2".into(),
                    ranges: vec!["^2.1.0".into()],
                },
                Move {
                    importer: "lit-element@4.2.2/lit-element.js".into(),
                    from: "lit-html@3.3.1".into(),
                    to: "lit-html@3.3.2".into(),
                    ranges: vec!["^3.3.0".into()],
                },
            ]
        );
        assert!(plan.stays.is_empty());

        let rewritten = apply(&plan, &mut fixture.lock, &mut fixture.texts).unwrap();
        let file = "vendor/lit-element@4.2.2/lit-element.js";
        let text = std::str::from_utf8(&rewritten[file]).unwrap();
        assert!(
            text.ends_with(
                "import\"/vendor/@lit/reactive-element@2.1.2.js\";import\"/vendor/lit-html@3.3.2.js\";"
            ),
            "{text}"
        );
        let entry = fixture
            .lock
            .get("lit-element@4.2.2/lit-element.js")
            .unwrap();
        assert_eq!(
            entry.requires,
            ["@lit/reactive-element@2.1.2", "lit-html@3.3.2"]
        );
        assert_eq!(entry.integrity, integrity_of(text.as_bytes()));

        fixture.lock.collect_garbage();
        assert_eq!(fixture.lock.entries.len(), 5, "{:?}", fixture.lock.files());
        assert!(fixture.lock.get("lit-html@3.3.1").is_none());
    }

    #[test]
    fn a_range_that_refuses_or_does_not_say_keeps_the_copy() {
        let fixture = lit();
        let refused = plan(
            &fixture.lock,
            &fixture.texts,
            &lit_element_asks("~3.3.1 <3.3.2"),
        );
        assert_eq!(
            refused.stays,
            [Stay {
                importer: "lit-element@4.2.2/lit-element.js".into(),
                imported: "lit-html@3.3.1".into(),
                why: Why::Outside(vec!["~3.3.1 <3.3.2".into()]),
            }]
        );
        assert_eq!(refused.moves.len(), 1, "reactive-element still moves");

        for unknown in ["npm:lit-html@^3", "workspace:*"] {
            let unread = plan(&fixture.lock, &fixture.texts, &lit_element_asks(unknown));
            assert_eq!(unread.stays[0].why, Why::Unknown, "{unknown}");
        }
        // Not in the package.json at all, or no package.json read.
        let unsaid = plan(&fixture.lock, &fixture.texts, &DeclaredBy::new());
        assert!(unsaid.moves.is_empty());
        assert!(unsaid.stays.iter().all(|stay| stay.why == Why::Unknown));
    }

    #[test]
    fn a_file_that_does_not_match_the_lock_is_not_rewritten() {
        let mut fixture = lit();
        fixture
            .texts
            .remove("vendor/lit-element@4.2.2/lit-element.js");
        assert!(wanted(&fixture.lock, &fixture.texts).is_empty());
        let plan = plan(&fixture.lock, &fixture.texts, &lit_element_asks("^3.3.0"));
        assert!(plan.moves.is_empty());
        assert_eq!(plan.stays.len(), 2);
        assert!(plan.stays.iter().all(|stay| stay.why == Why::Changed));
    }

    #[test]
    fn each_import_goes_to_the_newest_copy_its_range_accepts_and_never_down() {
        let fixture = Fixture::new()
            .esm("x@1.0.0", "x@1.0.0/+esm", &[], true)
            .esm("x@1.1.0", "x@1.1.0/+esm", &[], true)
            .esm("x@2.0.0", "x@2.0.0/+esm", &[], true)
            .esm("a", "a@1.0.0/+esm", &["x@1.0.0"], false)
            .esm("b", "b@1.0.0/+esm", &["x@1.1.0"], false)
            .esm("c", "c@1.0.0/+esm", &["x@2.0.0"], false);
        let declared = declared(&[
            ("a", "1.0.0", &[("x", "^1.0.0")]),
            ("b", "1.0.0", &[("x", ">=1")]),
            ("c", "1.0.0", &[("x", "*")]),
        ]);
        let plan = plan(&fixture.lock, &fixture.texts, &declared);
        let moves: Vec<(&str, &str)> = plan
            .moves
            .iter()
            .map(|step| (step.importer.as_str(), step.to.as_str()))
            .collect();
        // `c` has the newest already, and `*` would accept 1.0.0: it does not go down.
        assert_eq!(moves, [("a", "x@1.1.0"), ("b", "x@2.0.0")]);
        assert!(plan.stays.is_empty());

        // Planned again after the moves, nothing moves, and what stays says why.
        let (mut lock, mut texts) = (fixture.lock, fixture.texts);
        apply(&plan, &mut lock, &mut texts).unwrap();
        lock.collect_garbage();
        assert!(lock.get("x@1.0.0").is_none());
        let again = super::plan(&lock, &texts, &declared);
        assert!(again.moves.is_empty());
        assert_eq!(
            again.stays,
            [Stay {
                importer: "a".into(),
                imported: "x@1.1.0".into(),
                why: Why::Outside(vec!["^1.0.0".into()]),
            }]
        );
    }

    #[test]
    fn every_range_of_the_package_json_has_to_accept() {
        let fixture = Fixture::new()
            .esm("x@1.0.0", "x@1.0.0/+esm", &[], true)
            .esm("x@1.5.0", "x@1.5.0/+esm", &[], true)
            .esm("a", "a@1.0.0/+esm", &["x@1.0.0"], false)
            .esm("b", "b@1.0.0/+esm", &["x@1.5.0"], false);
        let mut declared = declared(&[("a", "1.0.0", &[("x", "^1.0.0")])]);
        declared
            .get_mut(&("a".to_string(), "1.0.0".to_string()))
            .unwrap()
            .get_mut("x")
            .unwrap()
            .push("<1.2".to_string());
        let plan = plan(&fixture.lock, &fixture.texts, &declared);
        assert!(plan.moves.is_empty());
        assert_eq!(
            plan.stays[0].why,
            Why::Outside(vec!["^1.0.0".into(), "<1.2".into()])
        );
    }

    /// `rwfw new`'s Stimulus is `dist/stimulus.js` of the package, and a Stimulus component imports
    /// the ESM build of that same file.
    fn stimulus(app_copy: &str) -> Fixture {
        Fixture::new()
            .file(
                "stimulus",
                "@hotwired/stimulus@3.2.2/dist/stimulus.js",
                "vendor/stimulus.min.js",
                app_copy,
            )
            .esm_of(
                "@hotwired/stimulus@3.2.2",
                "@hotwired/stimulus@3.2.2/+esm",
                "dist/stimulus.js",
                &[],
                true,
            )
            .esm(
                "@stimulus-components/clipboard",
                "@stimulus-components/clipboard@5.0.0/+esm",
                &["@hotwired/stimulus@3.2.2"],
                false,
            )
    }

    fn clipboard_asks() -> DeclaredBy {
        declared(&[(
            "@stimulus-components/clipboard",
            "5.0.0",
            &[("@hotwired/stimulus", "^3.0.0")],
        )])
    }

    #[test]
    fn a_stimulus_component_uses_the_apps_stimulus() {
        let mut fixture = stimulus("export class Controller {}\n");
        let plan = plan(&fixture.lock, &fixture.texts, &clipboard_asks());
        assert_eq!(
            plan.moves,
            [Move {
                importer: "@stimulus-components/clipboard".into(),
                from: "@hotwired/stimulus@3.2.2".into(),
                to: "stimulus".into(),
                ranges: vec!["^3.0.0".into()],
            }]
        );
        let rewritten = apply(&plan, &mut fixture.lock, &mut fixture.texts).unwrap();
        let text =
            std::str::from_utf8(&rewritten["vendor/@stimulus-components/clipboard@5.0.0.js"])
                .unwrap();
        assert!(
            text.ends_with("import\"/vendor/stimulus.min.js\";"),
            "{text}"
        );
        fixture.lock.collect_garbage();
        assert_eq!(
            fixture.lock.files(),
            BTreeSet::from([
                "vendor/@stimulus-components/clipboard@5.0.0.js".to_string(),
                "vendor/stimulus.min.js".to_string(),
            ])
        );
    }

    #[test]
    fn a_package_file_that_imports_by_name_does_not_stand_in() {
        let fixture = stimulus("import { x } from \"./helpers.js\";\n");
        assert!(wanted(&fixture.lock, &fixture.texts).is_empty());
        assert_eq!(
            plan(&fixture.lock, &fixture.texts, &clipboard_asks()),
            Plan::default()
        );
    }
}
