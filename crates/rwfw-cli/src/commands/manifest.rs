//! Edits of a crate's `Cargo.toml` that the generators share.

use anyhow::Context;
use std::fs;
use std::path::Path;

/// Adds `line` (`name = { .. }\n`) to the `[dependencies]` table of the manifest, after its
/// last entry, so a `[dev-dependencies]` or any other table after it keeps its lines. A
/// manifest without the table gets one at the end. A line already there is left alone.
pub(crate) fn add_dependency(path: &Path, line: &str) -> anyhow::Result<()> {
    let content =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if content.contains(line) {
        return Ok(());
    }
    fs::write(path, with_entry(&content, "dependencies", line))
        .with_context(|| format!("writing {}", path.display()))
}

/// Adds `line` to `[dev-dependencies]` unless that table already names `name`.
pub(crate) fn add_dev_dependency(path: &Path, name: &str, line: &str) -> anyhow::Result<()> {
    add_keyed(path, "dev-dependencies", name, line)
}

/// Adds `line` to `[features]` unless that table already has the feature `name`.
pub(crate) fn add_feature(path: &Path, name: &str, line: &str) -> anyhow::Result<()> {
    add_keyed(path, "features", name, line)
}

fn add_keyed(path: &Path, table: &str, key: &str, line: &str) -> anyhow::Result<()> {
    let content =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if has_key(&content, table, key) {
        return Ok(());
    }
    fs::write(path, with_entry(&content, table, line))
        .with_context(|| format!("writing {}", path.display()))
}

/// Whether `[table]` has an entry `key = ...`.
fn has_key(manifest: &str, table: &str, key: &str) -> bool {
    let header = format!("[{table}]");
    let mut inside = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            inside = line == header;
            continue;
        }
        if inside
            && line
                .split_once('=')
                .is_some_and(|(name, _)| name.trim().trim_matches('"') == key)
        {
            return true;
        }
    }
    false
}

/// `line` at the end of `[table]`, before the blank lines that end it; a manifest without the
/// table gets it at the end.
fn with_entry(manifest: &str, table: &str, line: &str) -> String {
    let header = format!("[{table}]");
    let lines: Vec<&str> = manifest.split_inclusive('\n').collect();
    let Some(header) = lines.iter().position(|text| text.trim() == header) else {
        let mut out = manifest.to_string();
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
        }
        out.push_str(&format!("[{table}]\n"));
        out.push_str(line);
        return out;
    };
    let next_table = lines[header + 1..]
        .iter()
        .position(|text| text.trim_start().starts_with('['))
        .map_or(lines.len(), |offset| header + 1 + offset);
    let mut at = next_table;
    while at > header + 1 && lines[at - 1].trim().is_empty() {
        at -= 1;
    }

    let mut out: String = lines[..at].concat();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(line);
    out.push_str(&lines[at..].concat());
    out
}

#[cfg(test)]
mod tests {
    use super::{has_key, with_entry};

    fn with_dependency(manifest: &str, line: &str) -> String {
        with_entry(manifest, "dependencies", line)
    }

    const LINE: &str = "mod-billing = { path = \"../modules/billing\" }\n";

    #[test]
    fn the_line_goes_in_the_dependencies_table_before_the_dev_dependencies() {
        let manifest = "[package]\nname = \"app\"\n\n[dependencies]\ntokio = \"1\"\n\n\
                        [dev-dependencies]\n# for tests\nrwfw-core = \"1\"\n";
        assert_eq!(
            with_dependency(manifest, LINE),
            "[package]\nname = \"app\"\n\n[dependencies]\ntokio = \"1\"\n\
             mod-billing = { path = \"../modules/billing\" }\n\n\
             [dev-dependencies]\n# for tests\nrwfw-core = \"1\"\n"
        );
    }

    #[test]
    fn a_last_table_gets_the_line_at_the_end() {
        assert_eq!(
            with_dependency("[dependencies]\ntokio = \"1\"", LINE),
            "[dependencies]\ntokio = \"1\"\nmod-billing = { path = \"../modules/billing\" }\n"
        );
        assert_eq!(
            with_dependency("[dependencies]\n", LINE),
            "[dependencies]\nmod-billing = { path = \"../modules/billing\" }\n"
        );
    }

    #[test]
    fn a_manifest_without_the_table_gets_one() {
        assert_eq!(
            with_dependency("[package]\nname = \"app\"\n", LINE),
            "[package]\nname = \"app\"\n\n[dependencies]\n\
             mod-billing = { path = \"../modules/billing\" }\n"
        );
    }

    #[test]
    fn a_feature_and_a_dev_dependency_go_in_their_tables() {
        let manifest = "[package]\nname = \"mod-blog\"\n\n[dependencies]\nrwfw-core = \"1\"\n";
        let with_feature = with_entry(manifest, "features", "testing = [\"rwfw-core/testing\"]\n");
        assert_eq!(
            with_feature,
            "[package]\nname = \"mod-blog\"\n\n[dependencies]\nrwfw-core = \"1\"\n\n\
             [features]\ntesting = [\"rwfw-core/testing\"]\n"
        );
        assert!(has_key(&with_feature, "features", "testing"));
        assert!(!has_key(&with_feature, "dependencies", "testing"));

        let app = "[dependencies]\nmod-blog = { path = \"../modules/blog\" }\n\n\
                   [dev-dependencies]\nrwfw-core = { version = \"1\", features = [\"testing\"] }\n";
        assert!(!has_key(app, "dev-dependencies", "mod-blog"));
        let line = "mod-blog = { path = \"../modules/blog\", features = [\"testing\"] }\n";
        let with_dev = with_entry(app, "dev-dependencies", line);
        assert!(with_dev.ends_with(line), "{with_dev}");
        assert!(has_key(&with_dev, "dev-dependencies", "mod-blog"));
    }
}
