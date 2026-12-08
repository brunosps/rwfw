//! `rwfw vendor add` and `rwfw vendor remove`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::jsdelivr::{self, Cdn};
use super::lock::{self, Entry, Lock, Source, Target, integrity_of, is_module_path};
use super::refs;

/// An entry the app asked for: its key in the lock, the entry and its parsed `source`.
type AskedEntry = (String, Entry, Source);

pub async fn add(spec: &str, file: Option<&str>, web: &Path) -> Result<()> {
    let (package, specifier) = jsdelivr::parse_spec(spec)?;
    let asked = jsdelivr::asked_target(file)?;
    let lock_path = web.join("vendor.lock");
    let lock = read_lock(&lock_path)?;

    // The entries of this package the app asked for before: an upgrade keeps their kind and path
    // inside the package.
    let existing: Vec<AskedEntry> = lock
        .entries
        .iter()
        .filter(|(_, entry)| !entry.dependency)
        .filter_map(|(key, entry)| {
            let source = Source::from_url(&entry.source).ok()?;
            (source.package == package).then(|| (key.clone(), entry.clone(), source))
        })
        .collect();
    let targets: Vec<(Option<AskedEntry>, Target)> = match &asked {
        Target::File(_) => {
            let old = existing
                .into_iter()
                .find(|(_, _, source)| source.target == asked);
            vec![(old, asked.clone())]
        }
        Target::Esm(_) if existing.is_empty() => vec![(None, asked.clone())],
        Target::Esm(_) => existing
            .into_iter()
            .map(|(key, entry, source)| {
                let target = source.target.clone();
                (Some((key, entry, source)), target)
            })
            .collect(),
    };

    let cdn = Cdn::from_env()?;
    let version = cdn.resolve(&package, &specifier).await?;

    let mut new_lock = lock.clone();
    let mut writes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    // (old entry, new entry) of what the app asked for, to update the references.
    let mut changes: Vec<(Option<Entry>, Entry)> = Vec::new();
    let mut report = Vec::new();
    for (old, target) in targets {
        let source = Source {
            package: package.clone(),
            version: version.clone(),
            target,
        };
        if let Some((_, entry, _)) = &old
            && entry.version == version
            && file_matches(web, entry)
        {
            println!(
                "{package} {version} is already vendored: {}",
                shown(web, &entry.file)
            );
            continue;
        }

        // Already here as another package's import: it becomes one the app asked for.
        if old.is_none()
            && let Some(dependency_key) = lock.key_of_source(&source.url())
            && let Some(entry) = lock.get(dependency_key)
            && file_matches(web, entry)
        {
            let key = source.asked_key();
            new_lock.rename(dependency_key, &key);
            let mut promoted = entry.clone();
            promoted.dependency = false;
            new_lock.insert(&key, promoted.clone());
            report.push(format!(
                "{package} {version} → {} (it was already here, imported by another package)",
                shown(web, &entry.file)
            ));
            changes.push((None, promoted));
            continue;
        }

        let key = old
            .as_ref()
            .map_or_else(|| source.asked_key(), |(key, _, _)| key.clone());
        // A file with the version in its name moves with the version; a fixed name
        // (`vendor/turbo.min.js`, which boot.js imports) stays.
        let file = match &old {
            Some((_, entry, old_source)) if entry.file != old_source.default_file() => {
                entry.file.clone()
            }
            _ => source.default_file(),
        };
        let from = old
            .as_ref()
            .map(|(_, entry, _)| format!("{} → ", entry.version))
            .unwrap_or_default();
        report.push(format!("{package} {from}{version} → {}", shown(web, &file)));

        let (bytes, requires) = if source.is_esm() {
            let known = |import: &Source| {
                lock.key_of_source(&import.url())
                    .and_then(|key| lock.get(key))
                    .is_some_and(|entry| file_matches(web, entry))
            };
            let mut modules = jsdelivr::esm_graph(&cdn, &source, known).await?;
            let root = modules.remove(0);
            for module in modules {
                let dependency_key = key_for(&new_lock, &module.source);
                let requires = module
                    .imports
                    .iter()
                    .map(|import| key_for(&new_lock, import))
                    .collect();
                let entry = Entry {
                    version: module.source.version.clone(),
                    file: module.source.default_file(),
                    source: module.source.url(),
                    integrity: integrity_of(&module.bytes),
                    requires,
                    dependency: new_lock
                        .get(&dependency_key)
                        .is_none_or(|entry| entry.dependency),
                    extra: Vec::new(),
                };
                report.push(format!(
                    "  {} {} → {}",
                    module.source.package,
                    module.source.version,
                    shown(web, &entry.file)
                ));
                writes.insert(entry.file.clone(), module.bytes);
                new_lock.insert(&dependency_key, entry);
            }
            let requires = root
                .imports
                .iter()
                .map(|import| key_for(&new_lock, import))
                .collect();
            (root.bytes, requires)
        } else {
            let bytes = cdn.download(&source.npm_path()).await?;
            if is_module_path(&file) {
                let unresolved = jsdelivr::unresolved_imports(&String::from_utf8_lossy(&bytes));
                if !unresolved.is_empty() {
                    eprintln!(
                        "  warning: {} imports {}, which will not load from /vendor; \
                         the ESM build (without --file) brings its imports along",
                        source.url(),
                        unresolved.join(", ")
                    );
                }
            }
            (bytes, Vec::new())
        };
        let entry = Entry {
            version: version.clone(),
            file: file.clone(),
            source: source.url(),
            integrity: integrity_of(&bytes),
            requires,
            dependency: false,
            extra: old
                .as_ref()
                .map(|(_, entry, _)| entry.extra.clone())
                .unwrap_or_default(),
        };
        writes.insert(file, bytes);
        new_lock.insert(&key, entry.clone());
        changes.push((old.map(|(_, entry, _)| entry), entry));
    }
    if changes.is_empty() {
        return Ok(());
    }

    new_lock.collect_garbage();
    check_files_are_unique(&new_lock)?;
    let removed: Vec<String> = lock
        .files()
        .difference(&new_lock.files())
        .cloned()
        .collect();

    // Everything is downloaded and checked: now write.
    for (file, bytes) in &writes {
        write_atomically(&web.join(file), bytes)?;
    }
    write_atomically(&lock_path, lock::render(&new_lock).as_bytes())?;
    for file in &removed {
        remove_vendored(web, file)?;
    }
    for line in &report {
        println!("{line}");
    }

    let files = refs::reference_files(&refs::web_roots(web));
    let mut replacements = Vec::new();
    for (old, new) in &changes {
        if let Some(old) = old {
            replacements.push((format!("/{}", old.file), format!("/{}", new.file)));
            replacements.push((old.integrity.clone(), new.integrity.clone()));
        }
    }
    for file in refs::replace_in(&files, &replacements)? {
        println!("Updated {}", file.display());
    }
    warn_twice(&new_lock);
    warn_still_named(&files, &removed);
    if let Some((_, new)) = changes.iter().find(|(old, _)| old.is_none()) {
        let name = refs::uses_import_map(&files)
            .then(|| import_name(&new_lock, new))
            .flatten();
        match name {
            Some(name) => println!("\nImport it as \"{name}\"."),
            None if is_module_path(&new.file) => println!("\nImport it from \"/{}\".", new.file),
            None => println!("\nLink it as \"/{}\".", new.file),
        }
    }
    Ok(())
}

/// The shortest name the import map gives `entry`: `chart.js`, `@hotwired/turbo`.
fn import_name(lock: &Lock, entry: &Entry) -> Option<String> {
    let key = lock.key_of_source(&entry.source)?;
    lock.import_names()
        .into_iter()
        .filter(|(_, named)| named == key)
        .map(|(name, _)| name)
        .min_by_key(|name| name.len())
}

pub fn remove(spec: &str, web: &Path) -> Result<()> {
    let (package, _) = jsdelivr::parse_spec(spec)?;
    let lock_path = web.join("vendor.lock");
    let lock = read_lock(&lock_path)?;
    let mut new_lock = lock.clone();
    let mut asked = Vec::new();
    let mut imported_by = BTreeSet::new();
    for (key, entry) in &lock.entries {
        let Ok(source) = Source::from_url(&entry.source) else {
            continue;
        };
        if source.package != package {
            continue;
        }
        if entry.dependency {
            imported_by.extend(importers(&lock, key));
        } else {
            asked.push((key.clone(), source));
        }
    }
    if asked.is_empty() {
        if imported_by.is_empty() {
            bail!("{package} is not in {}", lock_path.display());
        }
        let others: Vec<String> = imported_by.into_iter().collect();
        bail!(
            "{package} is not vendored on its own: {} imports it",
            others.join(", ")
        );
    }
    let mut kept = Vec::new();
    for (key, source) in &asked {
        let importers = importers(&new_lock, key);
        if importers.is_empty() {
            new_lock.remove(key);
        } else {
            // Another package imports it: it stays, as that package's dependency.
            let dependency_key = source.dependency_key();
            new_lock.rename(key, &dependency_key);
            if let Some((_, entry)) = new_lock
                .entries
                .iter_mut()
                .find(|(k, _)| *k == dependency_key)
            {
                entry.dependency = true;
            }
            kept.push(format!("{key} (imported by {})", importers.join(", ")));
        }
    }
    new_lock.collect_garbage();
    let removed: Vec<String> = lock
        .files()
        .difference(&new_lock.files())
        .cloned()
        .collect();
    write_atomically(&lock_path, lock::render(&new_lock).as_bytes())?;
    for file in &removed {
        remove_vendored(web, file)?;
    }
    if !removed.is_empty() {
        let shown_files: Vec<String> = removed.iter().map(|file| shown(web, file)).collect();
        println!("Removed {package}: {}", shown_files.join(", "));
    }
    for line in kept {
        println!("Kept {line}");
    }
    let files = refs::reference_files(&refs::web_roots(web));
    warn_still_named(&files, &removed);
    Ok(())
}

pub fn read_lock(path: &Path) -> Result<Lock> {
    match std::fs::read_to_string(path) {
        Ok(text) => Lock::parse(&text).with_context(|| format!("in {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Lock::default()),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

/// The keys of the entries that import `key`.
fn importers(lock: &Lock, key: &str) -> Vec<String> {
    lock.entries
        .iter()
        .filter(|(other, entry)| other != key && entry.requires.iter().any(|r| r == key))
        .map(|(other, _)| other.clone())
        .collect()
}

/// The key an import is locked under: the entry with that source, or a new dependency key.
fn key_for(lock: &Lock, import: &Source) -> String {
    lock.key_of_source(&import.url())
        .map(str::to_string)
        .unwrap_or_else(|| import.dependency_key())
}

/// Whether `entry`'s file is there with the locked SHA-384.
fn file_matches(web: &Path, entry: &Entry) -> bool {
    std::fs::read(web.join(&entry.file)).is_ok_and(|bytes| integrity_of(&bytes) == entry.integrity)
}

fn check_files_are_unique(lock: &Lock) -> Result<()> {
    let mut owners: BTreeMap<&str, &str> = BTreeMap::new();
    for (key, entry) in &lock.entries {
        if let Some(other) = owners.insert(&entry.file, key) {
            bail!(
                "[{other}] and [{key}] would both write {}; nothing was changed",
                entry.file
            );
        }
    }
    Ok(())
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(".rwfw-tmp");
    let temp = PathBuf::from(temp);
    std::fs::write(&temp, bytes).with_context(|| format!("could not write {}", temp.display()))?;
    std::fs::rename(&temp, path).with_context(|| format!("could not write {}", path.display()))
}

/// Delete a vendored file, and the folders under `vendor/` it leaves empty.
fn remove_vendored(web: &Path, file: &str) -> Result<()> {
    if !file.starts_with("vendor/") || file.split('/').any(|s| s == "..") {
        return Ok(());
    }
    let path = web.join(file);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("could not delete {}", path.display()));
        }
    }
    let vendor = web.join("vendor");
    let mut dir = path.parent();
    while let Some(current) = dir {
        if current == vendor
            || !current.starts_with(&vendor)
            || std::fs::remove_dir(current).is_err()
        {
            break;
        }
        dir = current.parent();
    }
    Ok(())
}

/// `crates/app/web/vendor/chart.js@4.4.9.js`
fn shown(web: &Path, file: &str) -> String {
    web.join(file).display().to_string()
}

/// Two versions of one package among the ESM builds load two copies of it. jsDelivr resolves each
/// build's dependency ranges when it builds it, so packages built at different times import different
/// versions, and the app cannot change what a build imports.
fn warn_twice(lock: &Lock) {
    let mut versions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (_, entry) in &lock.entries {
        if let Ok(source) = Source::from_url(&entry.source)
            && source.is_esm()
        {
            versions
                .entry(source.package)
                .or_default()
                .insert(source.version);
        }
    }
    for (package, versions) in versions {
        if versions.len() > 1 {
            let list: Vec<String> = versions.into_iter().collect();
            eprintln!(
                "  warning: {package} loads twice, {}: jsDelivr built the packages that import it \
                 against different versions, so the page downloads both",
                list.join(" and ")
            );
        }
    }
}

fn warn_still_named(files: &[PathBuf], removed: &[String]) {
    let needles: Vec<String> = removed.iter().map(|file| format!("/{file}")).collect();
    let found = refs::mentions(files, &needles);
    if found.is_empty() {
        return;
    }
    eprintln!("  warning: these still name a file that is gone:");
    for (file, needle) in found {
        eprintln!("    {}: {needle}", file.display());
    }
}
