//! `rwfw agents sync`: the RWFW block in `AGENTS.md` and `CLAUDE.md`, and the
//! `rwfw-*` skills in `.agents/skills/` and `.claude/skills/`.
//!
//! The texts live in `crates/rwfw-cli/agent-files/`. They name no RWFW version:
//! what depends on the version is in the guides `rwfw docs` serves from the
//! pinned `rwfw-core`. Everything outside the block markers, and every skill that
//! is not ours, is left alone.

use anyhow::Context;
use std::fs;
use std::path::{Path, PathBuf};

pub const BLOCK_START: &str = "<!-- rwfw:start -->";
pub const BLOCK_END: &str = "<!-- rwfw:end -->";
/// Marks a skill file as written by `rwfw agents sync`, so it may be replaced
/// or removed. A `rwfw-*` skill without it belongs to the user.
pub const GENERATED_MARKER: &str = "<!-- rwfw:generated -->";

const BLOCK: &str = include_str!("../../agent-files/block.md");
const INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
const SKILL_DIRS: [&str; 2] = [".agents/skills", ".claude/skills"];
const SKILLS: &[(&str, &str)] = &[
    (
        "rwfw-auth",
        include_str!("../../agent-files/skills/rwfw-auth/SKILL.md"),
    ),
    (
        "rwfw-cache",
        include_str!("../../agent-files/skills/rwfw-cache/SKILL.md"),
    ),
    (
        "rwfw-events",
        include_str!("../../agent-files/skills/rwfw-events/SKILL.md"),
    ),
    (
        "rwfw-frontend",
        include_str!("../../agent-files/skills/rwfw-frontend/SKILL.md"),
    ),
    (
        "rwfw-jobs",
        include_str!("../../agent-files/skills/rwfw-jobs/SKILL.md"),
    ),
    (
        "rwfw-limits",
        include_str!("../../agent-files/skills/rwfw-limits/SKILL.md"),
    ),
    (
        "rwfw-mail",
        include_str!("../../agent-files/skills/rwfw-mail/SKILL.md"),
    ),
    (
        "rwfw-module",
        include_str!("../../agent-files/skills/rwfw-module/SKILL.md"),
    ),
    (
        "rwfw-notifications",
        include_str!("../../agent-files/skills/rwfw-notifications/SKILL.md"),
    ),
    (
        "rwfw-scaffold",
        include_str!("../../agent-files/skills/rwfw-scaffold/SKILL.md"),
    ),
    (
        "rwfw-schedule",
        include_str!("../../agent-files/skills/rwfw-schedule/SKILL.md"),
    ),
    (
        "rwfw-sockets",
        include_str!("../../agent-files/skills/rwfw-sockets/SKILL.md"),
    ),
    (
        "rwfw-storage",
        include_str!("../../agent-files/skills/rwfw-storage/SKILL.md"),
    ),
    (
        "rwfw-streams",
        include_str!("../../agent-files/skills/rwfw-streams/SKILL.md"),
    ),
    (
        "rwfw-testing",
        include_str!("../../agent-files/skills/rwfw-testing/SKILL.md"),
    ),
    (
        "rwfw-upgrade",
        include_str!("../../agent-files/skills/rwfw-upgrade/SKILL.md"),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Created,
    Updated,
    Unchanged,
    Removed,
    /// A `rwfw-*` skill with our name but without [`GENERATED_MARKER`].
    Skipped,
}

impl Outcome {
    fn label(self) -> &'static str {
        match self {
            Outcome::Created => "created",
            Outcome::Updated => "updated",
            Outcome::Unchanged => "unchanged",
            Outcome::Removed => "removed",
            Outcome::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Relative to the app root.
    pub path: PathBuf,
    pub outcome: Outcome,
}

pub fn run(dir: Option<&Path>) -> anyhow::Result<()> {
    let root = match dir {
        Some(dir) => {
            anyhow::ensure!(dir.is_dir(), "Not a folder: {}", dir.display());
            dir.to_path_buf()
        }
        None => find_app_root(&std::env::current_dir()?)?,
    };

    let changes = sync(&root)?;
    println!("RWFW agent files in {}", root.display());
    for change in &changes {
        let note = if change.outcome == Outcome::Skipped {
            " (no rwfw:generated marker: yours, left as is)"
        } else {
            ""
        };
        println!(
            "  {:<9} {}{note}",
            change.outcome.label(),
            change.path.display()
        );
    }
    Ok(())
}

/// The nearest folder, from `start` up, that holds `rwfw.toml`.
pub fn find_app_root(start: &Path) -> anyhow::Result<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join("rwfw.toml").is_file())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "No rwfw.toml in {} or above. Run this inside an RWFW app, or pass --dir <app root>.",
                start.display()
            )
        })
}

/// Write the block and the skills under `root`. Running it again changes nothing.
pub fn sync(root: &Path) -> anyhow::Result<Vec<Change>> {
    let mut changes = Vec::new();

    for file in INSTRUCTION_FILES {
        let path = root.join(file);
        let existing = read_if_exists(&path)?;
        let updated = with_block(existing.as_deref(), BLOCK)
            .with_context(|| format!("updating {}", path.display()))?;
        let outcome = write_if_changed(&path, existing.as_deref(), &updated)?;
        changes.push(Change {
            path: PathBuf::from(file),
            outcome,
        });
    }

    for dir in SKILL_DIRS {
        for (name, content) in SKILLS {
            let relative = Path::new(dir).join(name).join("SKILL.md");
            let path = root.join(&relative);
            let existing = read_if_exists(&path)?;
            let outcome = match existing.as_deref() {
                Some(text) if text != *content && !text.contains(GENERATED_MARKER) => {
                    Outcome::Skipped
                }
                existing => write_if_changed(&path, existing, content)?,
            };
            changes.push(Change {
                path: relative,
                outcome,
            });
        }
        changes.extend(remove_obsolete_skills(root, dir)?);
    }

    Ok(changes)
}

/// `existing` with the RWFW block in place: appended when there is none,
/// replaced between the markers when there is one.
pub fn with_block(existing: Option<&str>, block: &str) -> anyhow::Result<String> {
    let Some(text) = existing else {
        return Ok(block.to_string());
    };

    let starts = text.matches(BLOCK_START).count();
    let ends = text.matches(BLOCK_END).count();
    if starts == 0 && ends == 0 {
        let body = text.trim_end();
        return Ok(if body.is_empty() {
            block.to_string()
        } else {
            format!("{body}\n\n{block}")
        });
    }

    let start = text.find(BLOCK_START);
    let end = text.find(BLOCK_END);
    match (starts, ends, start, end) {
        (1, 1, Some(start), Some(end)) if start < end => {
            let end = end + BLOCK_END.len();
            Ok(format!(
                "{}{}{}",
                &text[..start],
                block.trim_end_matches('\n'),
                &text[end..]
            ))
        }
        _ => anyhow::bail!(
            "the RWFW block markers are broken: the file needs one `{BLOCK_START}` followed by one \
             `{BLOCK_END}`. Fix them by hand and run `rwfw agents sync` again."
        ),
    }
}

fn remove_obsolete_skills(root: &Path, dir: &str) -> anyhow::Result<Vec<Change>> {
    let skills_dir = root.join(dir);
    let entries = match fs::read_dir(&skills_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", skills_dir.display()));
        }
    };

    let mut obsolete = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("rwfw-") || SKILLS.iter().any(|(skill, _)| *skill == name) {
            continue;
        }
        let skill_file = entry.path().join("SKILL.md");
        let generated = fs::read_to_string(&skill_file)
            .map(|text| text.contains(GENERATED_MARKER))
            .unwrap_or(false);
        if generated {
            obsolete.push((name, skill_file));
        }
    }
    obsolete.sort();

    let mut changes = Vec::new();
    for (name, skill_file) in obsolete {
        fs::remove_file(&skill_file)
            .with_context(|| format!("removing {}", skill_file.display()))?;
        // Only the file is ours: a folder with anything else in it stays.
        let _ = fs::remove_dir(skill_file.parent().expect("skill folder"));
        changes.push(Change {
            path: Path::new(dir).join(name).join("SKILL.md"),
            outcome: Outcome::Removed,
        });
    }
    Ok(changes)
}

fn read_if_exists(path: &Path) -> anyhow::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn write_if_changed(path: &Path, existing: Option<&str>, content: &str) -> anyhow::Result<Outcome> {
    if existing == Some(content) {
        return Ok(Outcome::Unchanged);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(path, content).with_context(|| format!("writing {}", path.display()))?;
    Ok(if existing.is_some() {
        Outcome::Updated
    } else {
        Outcome::Created
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rwfw-agents-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn outcomes(changes: &[Change]) -> Vec<(String, Outcome)> {
        changes
            .iter()
            .map(|change| (change.path.display().to_string(), change.outcome))
            .collect()
    }

    /// Every file under `root`, with its bytes, for before/after comparisons.
    fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push((path.clone(), fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, &mut out);
        out.sort();
        out
    }

    #[test]
    fn embedded_texts_carry_their_markers() {
        assert!(BLOCK.starts_with(BLOCK_START), "{BLOCK}");
        assert!(BLOCK.trim_end().ends_with(BLOCK_END), "{BLOCK}");
        assert!(
            !BLOCK.contains("0.1.0"),
            "the block must not name a version"
        );
        for (name, content) in SKILLS {
            assert!(
                content.starts_with(&format!("---\nname: {name}\ndescription: ")),
                "{name}: SKILL.md must open with its frontmatter"
            );
            assert!(content.contains(GENERATED_MARKER), "{name}");
            assert!(
                content.contains("rwfw docs "),
                "{name}: point at the guides"
            );
            assert!(!content.contains("0.1.0"), "{name}: no version in skills");
        }
    }

    #[test]
    fn creates_everything_in_an_empty_app() {
        let root = scratch_dir("empty");
        let changes = sync(&root).unwrap();

        assert_eq!(changes.len(), 2 + 2 * SKILLS.len());
        assert!(
            changes.iter().all(|c| c.outcome == Outcome::Created),
            "{changes:?}"
        );
        for file in INSTRUCTION_FILES {
            assert_eq!(fs::read_to_string(root.join(file)).unwrap(), BLOCK);
        }
        for dir in SKILL_DIRS {
            for (name, content) in SKILLS {
                let path = root.join(dir).join(name).join("SKILL.md");
                assert_eq!(fs::read_to_string(path).unwrap(), *content);
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn second_run_changes_no_byte() {
        let root = scratch_dir("idempotent");
        fs::write(root.join("AGENTS.md"), "# Mine\n\nKeep this.\n").unwrap();
        sync(&root).unwrap();
        let before = snapshot(&root);

        let changes = sync(&root).unwrap();

        assert!(
            changes.iter().all(|c| c.outcome == Outcome::Unchanged),
            "{changes:?}"
        );
        assert_eq!(snapshot(&root), before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keeps_the_dev_workflow_block_and_text_outside_the_markers() {
        let root = scratch_dir("dev-workflow");
        let original = "<!-- dev-workflow:start -->\n# dev-workflow\nRoute things.\n<!-- dev-workflow:end -->\n\n## Project\n\nOur notes.\n";
        fs::write(root.join("CLAUDE.md"), original).unwrap();

        sync(&root).unwrap();

        let claude = fs::read_to_string(root.join("CLAUDE.md")).unwrap();
        assert_eq!(claude, format!("{}\n\n{BLOCK}", original.trim_end()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replaces_an_old_block_in_place() {
        let root = scratch_dir("old-block");
        let old = format!("# Top\n\n{BLOCK_START}\nold text\n{BLOCK_END}\n\n## After\n\nStays.\n");
        fs::write(root.join("AGENTS.md"), &old).unwrap();

        let changes = sync(&root).unwrap();

        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        assert_eq!(agents, format!("# Top\n\n{BLOCK}\n## After\n\nStays.\n"));
        assert_eq!(
            outcomes(&changes)[0],
            ("AGENTS.md".to_string(), Outcome::Updated)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_broken_markers() {
        for text in [
            format!("{BLOCK_START}\nno end\n"),
            format!("{BLOCK_END}\n{BLOCK_START}\n"),
            format!("{BLOCK_START}\n{BLOCK_END}\n{BLOCK_START}\n{BLOCK_END}\n"),
        ] {
            let error = with_block(Some(&text), BLOCK).unwrap_err().to_string();
            assert!(error.contains("markers are broken"), "{error}");
        }
    }

    #[test]
    fn leaves_other_skills_and_unmarked_rwfw_skills_alone() {
        let root = scratch_dir("foreign-skills");
        let dw = root.join(".claude/skills/dw-plan/SKILL.md");
        let own = root.join(".claude/skills/rwfw-module/SKILL.md");
        let custom = root.join(".agents/skills/rwfw-deploy/SKILL.md");
        for (path, text) in [
            (&dw, "---\nname: dw-plan\n---\nPlan.\n"),
            (&own, "---\nname: rwfw-module\n---\nMy own version.\n"),
            (&custom, "---\nname: rwfw-deploy\n---\nHow we deploy.\n"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        let changes = sync(&root).unwrap();

        assert_eq!(
            fs::read_to_string(&dw).unwrap(),
            "---\nname: dw-plan\n---\nPlan.\n"
        );
        assert_eq!(
            fs::read_to_string(&own).unwrap(),
            "---\nname: rwfw-module\n---\nMy own version.\n"
        );
        assert_eq!(
            fs::read_to_string(&custom).unwrap(),
            "---\nname: rwfw-deploy\n---\nHow we deploy.\n"
        );
        assert!(outcomes(&changes).contains(&(
            ".claude/skills/rwfw-module/SKILL.md".to_string(),
            Outcome::Skipped
        )));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removes_an_obsolete_generated_rwfw_skill() {
        let root = scratch_dir("obsolete");
        let gone = root.join(".agents/skills/rwfw-old/SKILL.md");
        let kept_dir = root.join(".claude/skills/rwfw-older");
        fs::create_dir_all(gone.parent().unwrap()).unwrap();
        fs::write(
            &gone,
            format!("---\nname: rwfw-old\n---\n{GENERATED_MARKER}\n"),
        )
        .unwrap();
        fs::create_dir_all(&kept_dir).unwrap();
        fs::write(
            kept_dir.join("SKILL.md"),
            format!("---\nname: rwfw-older\n---\n{GENERATED_MARKER}\n"),
        )
        .unwrap();
        fs::write(kept_dir.join("notes.md"), "added by hand\n").unwrap();

        let changes = sync(&root).unwrap();

        assert!(!gone.parent().unwrap().exists());
        assert!(!kept_dir.join("SKILL.md").exists());
        assert!(kept_dir.join("notes.md").exists(), "a hand-made file stays");
        let removed: Vec<_> = outcomes(&changes)
            .into_iter()
            .filter(|(_, outcome)| *outcome == Outcome::Removed)
            .map(|(path, _)| path)
            .collect();
        assert_eq!(
            removed,
            [
                ".agents/skills/rwfw-old/SKILL.md",
                ".claude/skills/rwfw-older/SKILL.md"
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_the_app_root_from_a_subfolder() {
        let root = scratch_dir("root");
        fs::write(root.join("rwfw.toml"), "app_package = \"x\"\n").unwrap();
        let nested = root.join("crates/modules/blog/src");
        fs::create_dir_all(&nested).unwrap();

        assert_eq!(find_app_root(&nested).unwrap(), root);
        let elsewhere = scratch_dir("no-root");
        assert!(
            find_app_root(&elsewhere)
                .unwrap_err()
                .to_string()
                .contains("--dir")
        );
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(elsewhere).unwrap();
    }
}
