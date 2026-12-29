//! `rwfw docs`: the guides of the RWFW version the app is pinned to.
//!
//! The guides ship inside the `rwfw-core` package (`crates/rwfw-core/docs/`), so
//! `cargo metadata` finds the exact copy `Cargo.lock` resolved, whatever the
//! source (crates.io, Git or a local path) and whatever `rwfw-cli` binary runs.

use anyhow::Context;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

/// Releases before the guides moved into the crate: read them from the checkout.
const CHECKOUT_DOCS_EXCLUDED: [&str; 2] = ["ROADMAP.md", "FRONTEND_NPM_FREE.md"];
const CHECKOUT_ROOT_GUIDES: [&str; 2] = ["UPGRADING.md", "CHANGELOG.md"];
const REPOSITORY_URL: &str = "https://github.com/brunosps/rwfw";

#[derive(Debug, Clone, Deserialize)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub source: Option<String>,
    pub manifest_path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    CratesIo,
    Git(String),
    Path(PathBuf),
    Registry(String),
}

impl std::fmt::Display for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Origin::CratesIo => write!(f, "crates.io"),
            Origin::Git(url) => write!(f, "git {url}"),
            Origin::Path(dir) => write!(f, "path {}", dir.display()),
            Origin::Registry(source) => write!(f, "{source}"),
        }
    }
}

impl Package {
    fn dir(&self) -> &Path {
        self.manifest_path.parent().unwrap_or(Path::new("."))
    }

    pub fn origin(&self) -> Origin {
        match self.source.as_deref() {
            None => Origin::Path(self.dir().to_path_buf()),
            Some(source)
                if source == "registry+https://github.com/rust-lang/crates.io-index"
                    || source == "sparse+https://index.crates.io/" =>
            {
                Origin::CratesIo
            }
            Some(source) => match source.strip_prefix("git+") {
                Some(url) => Origin::Git(url.split('#').next().unwrap_or(url).to_string()),
                None => Origin::Registry(source.to_string()),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topic {
    pub name: String,
    pub title: String,
    pub path: PathBuf,
}

#[derive(Debug)]
pub struct DocSet {
    pub version: String,
    pub origin: Origin,
    /// The folder `rwfw docs --path` prints.
    pub dir: PathBuf,
    pub topics: Vec<Topic>,
}

impl DocSet {
    pub fn find(&self, query: &str) -> anyhow::Result<&Topic> {
        let wanted = topic_name(query);
        self.topics
            .iter()
            .find(|topic| topic.name == wanted)
            .ok_or_else(|| {
                let names = self
                    .topics
                    .iter()
                    .map(|topic| topic.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                anyhow::anyhow!("No RWFW guide called `{query}`. Topics: {names}.")
            })
    }
}

pub fn run(topic: Option<&str>, path: bool) -> anyhow::Result<()> {
    let metadata = cargo_metadata()?;
    let core = select_core(rwfw_core_packages(&metadata)?)?;
    let docs = load_docs(&core)?;

    if path {
        println!("{}", docs.dir.display());
    } else if let Some(topic) = topic {
        let topic = docs.find(topic)?;
        let text = fs::read_to_string(&topic.path)
            .with_context(|| format!("reading {}", topic.path.display()))?;
        print!("{text}");
    } else {
        print!("{}", listing(&docs));
    }
    Ok(())
}

fn cargo_metadata() -> anyhow::Result<String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let output = std::process::Command::new(cargo)
        .args(["metadata", "--format-version", "1"])
        .output()
        .context("running `cargo metadata`")?;
    if !output.status.success() {
        anyhow::bail!(
            "`cargo metadata` failed here, so the RWFW version is unknown. Run `rwfw docs` inside an \
             RWFW app.\n{}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    String::from_utf8(output.stdout).context("`cargo metadata` printed invalid UTF-8")
}

/// Every `rwfw-core` in the resolved dependency graph.
pub fn rwfw_core_packages(metadata_json: &str) -> anyhow::Result<Vec<Package>> {
    let metadata: Metadata =
        serde_json::from_str(metadata_json).context("reading `cargo metadata` output")?;
    Ok(metadata
        .packages
        .into_iter()
        .filter(|package| package.name == "rwfw-core")
        .collect())
}

pub fn select_core(mut packages: Vec<Package>) -> anyhow::Result<Package> {
    match packages.len() {
        0 => anyhow::bail!(
            "No rwfw-core among this project's dependencies: `rwfw docs` runs inside an RWFW app."
        ),
        1 => Ok(packages.remove(0)),
        _ => {
            let found = packages
                .iter()
                .map(|package| format!("  - rwfw-core {} ({})", package.version, package.origin()))
                .collect::<Vec<_>>()
                .join("\n");
            anyhow::bail!(
                "This app pulls more than one rwfw-core:\n{found}\nEvery RWFW crate, in every \
                 Cargo.toml, must use the same version from the same source. Align them, then run \
                 `cargo check`."
            )
        }
    }
}

pub fn load_docs(core: &Package) -> anyhow::Result<DocSet> {
    let origin = core.origin();
    let packaged = core.dir().join("docs");
    if packaged.is_dir() {
        let topics = topics_in(&packaged, &[])?;
        return Ok(DocSet {
            version: core.version.clone(),
            origin,
            dir: packaged,
            topics,
        });
    }

    // Up to 0.1.0-alpha.8 the crate carried no guides. A Git or path pin has the
    // whole checkout on disk (`<root>/crates/rwfw-core`), and the guides are there.
    let checkout = core.dir().parent().and_then(Path::parent);
    let checkout_docs = checkout.map(|root| root.join("docs"));
    match (&origin, checkout, checkout_docs) {
        (Origin::Git(_) | Origin::Path(_), Some(root), Some(docs)) if docs.is_dir() => {
            let mut topics = topics_in(&docs, &CHECKOUT_DOCS_EXCLUDED)?;
            for file in CHECKOUT_ROOT_GUIDES {
                let path = root.join(file);
                if path.is_file() {
                    topics.push(topic_from(&path)?);
                }
            }
            topics.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(DocSet {
                version: core.version.clone(),
                origin,
                dir: docs,
                topics,
            })
        }
        _ => anyhow::bail!(
            "RWFW {} ({origin}) does not ship its guides; they came with a later release. Read this \
             version's guides at {REPOSITORY_URL}/tree/v{}/docs",
            core.version,
            core.version
        ),
    }
}

fn topics_in(dir: &Path, excluded: &[&str]) -> anyhow::Result<Vec<Topic>> {
    let mut topics = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.ends_with(".md") || excluded.contains(&file_name) || !path.is_file() {
            continue;
        }
        topics.push(topic_from(&path)?);
    }
    topics.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(topics)
}

fn topic_from(path: &Path) -> anyhow::Result<Topic> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let name = topic_name(file_name);
    let title = text
        .lines()
        .find_map(|line| line.strip_prefix("# "))
        .map(|title| title.trim().to_string())
        .unwrap_or_else(|| name.clone());
    Ok(Topic {
        name,
        title,
        path: path.to_path_buf(),
    })
}

/// `CLI_CONTRACT.md`, `cli_contract` and `cli-contract` all name `cli-contract`.
pub fn topic_name(value: &str) -> String {
    let value = value.trim();
    value
        .strip_suffix(".md")
        .unwrap_or(value)
        .to_lowercase()
        .replace('_', "-")
}

pub fn listing(docs: &DocSet) -> String {
    let width = docs
        .topics
        .iter()
        .map(|topic| topic.name.len())
        .max()
        .unwrap_or(0);
    let mut out = format!("RWFW {} ({})\n\n", docs.version, docs.origin);
    for topic in &docs.topics {
        out.push_str(&format!("  {:<width$}  {}\n", topic.name, topic.title));
    }
    out.push_str(
        "\n`rwfw docs <topic>` prints a guide; `rwfw docs --path` prints the folder that holds them.\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rwfw-docs-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn package(version: &str, source: Option<&str>, manifest_path: &Path) -> Package {
        Package {
            name: "rwfw-core".to_string(),
            version: version.to_string(),
            source: source.map(str::to_string),
            manifest_path: manifest_path.to_path_buf(),
        }
    }

    fn metadata_json(packages: &[(&str, &str, Option<&str>)]) -> String {
        let packages = packages
            .iter()
            .map(|(name, version, source)| {
                serde_json::json!({
                    "name": name,
                    "version": version,
                    "id": format!("{name} {version}"),
                    "source": source,
                    "manifest_path": format!("/deps/{name}-{version}/Cargo.toml"),
                    "dependencies": [],
                })
            })
            .collect::<Vec<_>>();
        serde_json::json!({ "packages": packages, "workspace_members": [], "version": 1 })
            .to_string()
    }

    const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

    #[test]
    fn topic_names_are_lowercase_with_dashes() {
        assert_eq!(topic_name("CLI_CONTRACT.md"), "cli-contract");
        assert_eq!(topic_name("cli_contract"), "cli-contract");
        assert_eq!(topic_name(" Auth "), "auth");
        assert_eq!(topic_name("UPGRADING.md"), "upgrading");
    }

    #[test]
    fn finds_the_one_rwfw_core() {
        let json = metadata_json(&[
            ("axum", "0.8.4", Some(CRATES_IO)),
            ("rwfw-core", "0.1.0-alpha.9", Some(CRATES_IO)),
            ("rwfw-shared", "0.1.0-alpha.9", Some(CRATES_IO)),
        ]);
        let core = select_core(rwfw_core_packages(&json).unwrap()).unwrap();
        assert_eq!(core.version, "0.1.0-alpha.9");
        assert_eq!(core.origin(), Origin::CratesIo);
    }

    #[test]
    fn two_rwfw_cores_are_an_error_that_lists_them() {
        let json = metadata_json(&[
            (
                "rwfw-core",
                "0.1.0-alpha.8",
                Some("git+https://github.com/brunosps/rwfw?tag=v0.1.0-alpha.8#3e629a4"),
            ),
            ("rwfw-core", "0.1.0-alpha.9", Some(CRATES_IO)),
        ]);
        let error = select_core(rwfw_core_packages(&json).unwrap())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "rwfw-core 0.1.0-alpha.8 (git https://github.com/brunosps/rwfw?tag=v0.1.0-alpha.8)"
            ),
            "{error}"
        );
        assert!(
            error.contains("rwfw-core 0.1.0-alpha.9 (crates.io)"),
            "{error}"
        );
        assert!(
            error.contains("same version from the same source"),
            "{error}"
        );
    }

    #[test]
    fn no_rwfw_core_means_not_an_rwfw_app() {
        let json = metadata_json(&[("axum", "0.8.4", Some(CRATES_IO))]);
        let error = select_core(rwfw_core_packages(&json).unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains("inside an RWFW app"), "{error}");
    }

    #[test]
    fn reads_the_guides_packaged_in_the_crate() {
        let dir = scratch_dir("packaged");
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("docs/AUTH.md"), "# Auth Guide\n\nSessions.\n").unwrap();
        fs::write(dir.join("docs/CLI_CONTRACT.md"), "intro\n# CLI Contract\n").unwrap();
        fs::write(dir.join("docs/notes.txt"), "not a guide").unwrap();
        let core = package("0.1.0-alpha.9", Some(CRATES_IO), &dir.join("Cargo.toml"));

        let docs = load_docs(&core).unwrap();

        assert_eq!(docs.dir, dir.join("docs"));
        let topics: Vec<_> = docs
            .topics
            .iter()
            .map(|t| (t.name.as_str(), t.title.as_str()))
            .collect();
        assert_eq!(
            topics,
            [("auth", "Auth Guide"), ("cli-contract", "CLI Contract")]
        );
        assert_eq!(docs.find("CLI_CONTRACT").unwrap().name, "cli-contract");
        let error = docs.find("billing").unwrap_err().to_string();
        assert!(error.contains("Topics: auth, cli-contract."), "{error}");
        assert!(listing(&docs).starts_with("RWFW 0.1.0-alpha.9 (crates.io)\n"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn falls_back_to_the_checkout_for_older_git_and_path_pins() {
        let root = scratch_dir("checkout");
        let core_dir = root.join("crates/rwfw-core");
        fs::create_dir_all(&core_dir).unwrap();
        fs::create_dir_all(root.join("docs/specs")).unwrap();
        for (file, text) in [
            ("docs/AUTH.md", "# Auth\n"),
            ("docs/ROADMAP.md", "# Roadmap\n"),
            ("docs/FRONTEND_NPM_FREE.md", "# Decisão\n"),
            ("UPGRADING.md", "# Upgrading\n"),
            ("CHANGELOG.md", "# Changelog\n"),
        ] {
            fs::write(root.join(file), text).unwrap();
        }

        for source in [
            None,
            Some("git+https://github.com/brunosps/rwfw?tag=v0.1.0-alpha.8#3e629a4"),
        ] {
            let core = package("0.1.0-alpha.8", source, &core_dir.join("Cargo.toml"));
            let docs = load_docs(&core).unwrap();
            let names: Vec<_> = docs.topics.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(names, ["auth", "changelog", "upgrading"]);
            assert_eq!(docs.dir, root.join("docs"));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn older_crates_io_pins_point_at_the_tag() {
        let dir = scratch_dir("registry");
        let core = package("0.1.0-alpha.8", Some(CRATES_IO), &dir.join("Cargo.toml"));
        let error = load_docs(&core).unwrap_err().to_string();
        assert!(
            error.contains("https://github.com/brunosps/rwfw/tree/v0.1.0-alpha.8/docs"),
            "{error}"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    /// The real guides this workspace packages in rwfw-core: every link resolves
    /// to a non-empty guide with a title.
    #[test]
    fn rwfw_core_ships_its_guides() {
        let docs_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rwfw-core/docs");
        if !docs_dir.is_dir() {
            return; // the published rwfw-cli crate has no sibling rwfw-core
        }
        let topics = topics_in(&docs_dir, &[]).unwrap();
        let names: Vec<_> = topics.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "api-tokens",
                "architecture",
                "auth",
                "bus",
                "cache",
                "changelog",
                "cli-contract",
                "distribution",
                "events",
                "features",
                "frontend",
                "i18n",
                "jobs",
                "limits",
                "mail",
                "modules",
                "notifications",
                "reactive",
                "schedule",
                "second-factor",
                "sockets",
                "sql",
                "sso",
                "storage",
                "streams",
                "template-contract",
                "tenancy",
                "testing",
                "tracing",
                "upgrading",
            ]
        );
        for entry in fs::read_dir(&docs_dir).unwrap() {
            let path = entry.unwrap().path();
            let text = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("{} does not resolve: {error}", path.display()));
            assert!(!text.trim().is_empty(), "{} is empty", path.display());
        }
        for topic in &topics {
            assert_ne!(
                topic.title,
                topic.name,
                "{} has no `# ` title",
                topic.path.display()
            );
        }
    }
}
