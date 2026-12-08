//! `rwfw vendor verify`: the vendored files, the lock and the `integrity` in the templates agree.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Result, bail};

use super::add::read_lock;
use super::jsdelivr::{self, Cdn};
use super::lock::{CDN_ORIGIN, Source, integrity_of};
use super::refs;

struct Problem {
    location: String,
    problem: String,
}

pub async fn verify(web: &Path, remote: bool) -> Result<()> {
    let lock_path = web.join("vendor.lock");
    if !lock_path.is_file() {
        bail!("there is no {}", lock_path.display());
    }
    let lock = read_lock(&lock_path)?;
    let mut problems = Vec::new();
    let mut notes = Vec::new();
    let keys: BTreeSet<&str> = lock.entries.iter().map(|(key, _)| key.as_str()).collect();
    let files = lock.files();
    let shown_lock = lock_path.display().to_string();

    for (key, entry) in &lock.entries {
        let at_entry = format!("{shown_lock} [{key}]");
        if Source::from_url(&entry.source).is_err() {
            problems.push(Problem {
                location: at_entry.clone(),
                problem: format!("source {} is not a {CDN_ORIGIN}/npm/ URL", entry.source),
            });
        }
        if !entry.file.starts_with("vendor/")
            || entry
                .file
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == "..")
        {
            problems.push(Problem {
                location: at_entry.clone(),
                problem: format!("file {} is not a path under vendor/", entry.file),
            });
            continue;
        }
        let path = web.join(&entry.file);
        match std::fs::read(&path) {
            Err(_) => problems.push(Problem {
                location: path.display().to_string(),
                problem: format!("missing; vendor.lock lists it as [{key}]"),
            }),
            Ok(bytes) => {
                let actual = integrity_of(&bytes);
                if actual != entry.integrity {
                    problems.push(Problem {
                        location: path.display().to_string(),
                        problem: format!(
                            "its sha384 is {}, vendor.lock says {}",
                            short(&actual),
                            short(&entry.integrity)
                        ),
                    });
                }
                // An ESM build imports the other vendored files by their path: each one has to
                // be there.
                let is_esm = Source::from_url(&entry.source).is_ok_and(|source| source.is_esm());
                if is_esm && let Ok(text) = std::str::from_utf8(&bytes) {
                    for import in jsdelivr::vendor_imports(text) {
                        if !files.contains(import.trim_start_matches('/')) {
                            problems.push(Problem {
                                location: path.display().to_string(),
                                problem: format!("imports {import}, which is not in vendor.lock"),
                            });
                        }
                    }
                }
            }
        }
        for required in &entry.requires {
            if !keys.contains(required.as_str()) {
                problems.push(Problem {
                    location: at_entry.clone(),
                    problem: format!("requires [{required}], which is not in vendor.lock"),
                });
            }
        }
    }

    // The integrity the templates give the browser is the lock's.
    for template in refs::reference_files(&refs::web_roots(web)) {
        if template.extension().and_then(|e| e.to_str()) != Some("j2") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&template) else {
            continue;
        };
        for found in refs::integrity_refs(&text) {
            let location = format!("{}:{}  {}", template.display(), found.line, found.url);
            match refs::vendored_file(&found.url, &files) {
                Some(file) => {
                    let locked = lock
                        .entries
                        .iter()
                        .find(|(_, entry)| entry.file == file)
                        .map(|(_, entry)| entry.integrity.as_str())
                        .unwrap_or_default();
                    if found.integrity != locked {
                        problems.push(Problem {
                            location,
                            problem: format!(
                                "integrity {}, vendor.lock says {}",
                                short(&found.integrity),
                                short(locked)
                            ),
                        });
                    }
                }
                None if refs::names_vendor(&found.url) => problems.push(Problem {
                    location,
                    problem: "has an integrity, but the file is not in vendor.lock".to_string(),
                }),
                None => {}
            }
        }
    }

    // Files nobody locked: a note, since an app may keep its own build output there.
    for untracked in untracked(web, &files) {
        notes.push(format!("not in vendor.lock: {}", untracked));
    }

    if remote {
        let cdn = Cdn::from_env()?;
        let mut skipped = 0;
        for (key, entry) in &lock.entries {
            let Ok(source) = Source::from_url(&entry.source) else {
                continue;
            };
            if source.is_esm() {
                skipped += 1;
                continue;
            }
            match cdn.download(&source.npm_path()).await {
                Ok(bytes) => {
                    let served = integrity_of(&bytes);
                    if served != entry.integrity {
                        problems.push(Problem {
                            location: format!("{shown_lock} [{key}]"),
                            problem: format!(
                                "{} serves {}, vendor.lock says {}",
                                entry.source,
                                short(&served),
                                short(&entry.integrity)
                            ),
                        });
                    }
                }
                Err(error) => problems.push(Problem {
                    location: format!("{shown_lock} [{key}]"),
                    problem: format!("{error:#}"),
                }),
            }
        }
        if skipped > 0 {
            notes.push(format!(
                "{skipped} ESM {} not compared with jsDelivr, which builds them on request; \
                 the copy in the repository is the reference",
                if skipped == 1 { "build" } else { "builds" }
            ));
        }
    }

    for note in &notes {
        println!("Note: {note}");
    }
    if problems.is_empty() {
        let count = lock.entries.len();
        println!(
            "{shown_lock}: {count} {} checked{}.",
            if count == 1 { "file" } else { "files" },
            if remote { ", against jsDelivr too" } else { "" }
        );
        return Ok(());
    }
    let count = problems.len();
    let mut message = format!(
        "vendor check failed: {count} {} to fix",
        if count == 1 { "problem" } else { "problems" }
    );
    for problem in problems {
        message.push_str(&format!(
            "\n  {}\n      {}",
            problem.location, problem.problem
        ));
    }
    bail!(message)
}

/// `sha384-NI8CHsRk…`: enough to tell two values apart.
fn short(integrity: &str) -> String {
    match integrity.char_indices().nth(15) {
        Some((at, _)) => format!("{}…", &integrity[..at]),
        None => integrity.to_string(),
    }
}

/// The files under `web/vendor` the lock does not list. A folder with no locked file in it is
/// one line.
fn untracked(web: &Path, locked: &BTreeSet<String>) -> Vec<String> {
    let vendor = web.join("vendor");
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&vendor) else {
        return out;
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let rel = format!("vendor/{name}");
        if path.is_dir() {
            let mut inside = Vec::new();
            collect_files(&path, &rel, &mut inside);
            let tracked = inside.iter().any(|file| locked.contains(file));
            if !tracked && !inside.is_empty() {
                out.push(format!(
                    "{}/ ({} {})",
                    web.join(&rel).display(),
                    inside.len(),
                    if inside.len() == 1 { "file" } else { "files" }
                ));
            } else {
                out.extend(
                    inside
                        .into_iter()
                        .filter(|file| !locked.contains(file))
                        .map(|file| web.join(file).display().to_string()),
                );
            }
        } else if !locked.contains(&rel) {
            out.push(web.join(&rel).display().to_string());
        }
    }
    out
}

fn collect_files(dir: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let child = format!("{rel}/{name}");
        if path.is_dir() {
            collect_files(&path, &child, out);
        } else {
            out.push(child);
        }
    }
}
