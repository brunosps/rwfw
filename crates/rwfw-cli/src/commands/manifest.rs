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
    fs::write(path, with_dependency(&content, line))
        .with_context(|| format!("writing {}", path.display()))
}

fn with_dependency(manifest: &str, line: &str) -> String {
    let lines: Vec<&str> = manifest.split_inclusive('\n').collect();
    let Some(header) = lines
        .iter()
        .position(|text| text.trim() == "[dependencies]")
    else {
        let mut out = manifest.to_string();
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
        }
        out.push_str("[dependencies]\n");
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
    use super::with_dependency;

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
}
