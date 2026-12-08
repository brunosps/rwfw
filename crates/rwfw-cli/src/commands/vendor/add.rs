//! `rwfw vendor add` and `rwfw vendor remove`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::dedupe::{self, DeclaredBy, Plan, Stay, Texts, Why};
use super::jsdelivr::{self, Cdn};
use super::lock::{self, Entry, Lock, Source, Target, integrity_of, is_module_path};
use super::range::{self, Range};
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
    // `(file, line)`: a line shows when its file is still in the lock at the end.
    let mut report: Vec<(String, String)> = Vec::new();
    // Upgraded under the same file name, and imported by other files: `(key, file)`.
    let mut in_place: Vec<(String, String)> = Vec::new();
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
            report.push((
                entry.file.clone(),
                format!(
                    "{package} {version} → {} (it was already here, imported by another package)",
                    shown(web, &entry.file)
                ),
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
        report.push((
            file.clone(),
            format!("{package} {from}{version} → {}", shown(web, &file)),
        ));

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
                report.push((
                    entry.file.clone(),
                    format!(
                        "  {} {} → {}",
                        module.source.package,
                        module.source.version,
                        shown(web, &entry.file)
                    ),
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
        // Files that imported the old copy keep it, as a dependency, until they move to the new
        // one by their range. Under the same name the old copy cannot stay: their ranges have to
        // take the new version.
        if let Some((old_key, old_entry, old_source)) = &old
            && !importers(&new_lock, old_key).is_empty()
        {
            if old_entry.file == file {
                in_place.push((old_key.clone(), file.clone()));
            } else {
                keep_for_importers(&mut new_lock, old_key, old_entry, old_source);
            }
        }
        writes.insert(file, bytes);
        new_lock.insert(&key, entry.clone());
        changes.push((old.map(|(_, entry, _)| entry), entry));
    }
    if changes.is_empty() {
        return Ok(());
    }

    // One copy of each module (R11a).
    merge_same_sources(&mut new_lock);
    let mut declared = DeclaredBy::new();
    for (key, file) in &in_place {
        check_in_place(&cdn, &mut declared, &new_lock, key, file).await?;
    }
    let mut texts = texts_of(web, &new_lock, &writes);
    fetch_declared(&cdn, &mut declared, dedupe::wanted(&new_lock, &texts)).await?;
    let plan = dedupe::plan(&new_lock, &texts, &declared);
    let before_moves = new_lock.clone();
    writes.extend(dedupe::apply(&plan, &mut new_lock, &mut texts)?);

    new_lock.collect_garbage();
    let kept = new_lock.files();
    writes.retain(|file, _| kept.contains(file));
    check_files_are_unique(&new_lock)?;
    let removed: Vec<String> = lock.files().difference(&kept).cloned().collect();

    // Everything is downloaded and checked: now write.
    for (file, bytes) in &writes {
        write_atomically(&web.join(file), bytes)?;
    }
    write_atomically(&lock_path, lock::render(&new_lock).as_bytes())?;
    for file in &removed {
        remove_vendored(web, file)?;
    }
    for (file, line) in &report {
        if kept.contains(file) {
            println!("{line}");
        }
    }
    report_moves(&plan, &before_moves, &new_lock);

    let files = refs::reference_files(&refs::web_roots(web));
    let mut replacements = Vec::new();
    for (old, new) in &changes {
        if let Some(old) = old {
            replacements.push((format!("/{}", old.file), format!("/{}", new.file)));
            replacements.push((old.integrity.clone(), new.integrity.clone()));
        }
    }
    // The app's own code follows the imports that moved, and the files they moved in.
    for step in &plan.moves {
        if let (Some(from), Some(to)) = (before_moves.get(&step.from), new_lock.get(&step.to))
            && !kept.contains(&from.file)
        {
            replacements.push((format!("/{}", from.file), format!("/{}", to.file)));
        }
        if let (Some(old), Some(new)) = (
            before_moves.get(&step.importer),
            new_lock.get(&step.importer),
        ) {
            replacements.push((old.integrity.clone(), new.integrity.clone()));
        }
    }
    for file in refs::replace_in(&files, &replacements)? {
        println!("Updated {}", file.display());
    }
    warn_twice(&new_lock, &dedupe::plan(&new_lock, &texts, &declared).stays);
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

/// The old copy of an upgraded entry stays, as a dependency, for the files that import it.
fn keep_for_importers(lock: &mut Lock, key: &str, entry: &Entry, source: &Source) {
    let dependency_key = source.dependency_key();
    for (other, other_entry) in &mut lock.entries {
        if other != key {
            for required in &mut other_entry.requires {
                if required == key {
                    *required = dependency_key.clone();
                }
            }
        }
    }
    let mut kept = entry.clone();
    kept.dependency = true;
    lock.insert(&dependency_key, kept);
}

/// A dependency with the same source as an entry the app asked for is that entry: what imported
/// it imports the asked one. It happens when the app asks for the version another package
/// imports.
fn merge_same_sources(lock: &mut Lock) {
    let asked: Vec<(String, String)> = lock
        .entries
        .iter()
        .filter(|(_, entry)| !entry.dependency)
        .map(|(key, entry)| (entry.source.clone(), key.clone()))
        .collect();
    let twins: Vec<(String, String)> = lock
        .entries
        .iter()
        .filter(|(_, entry)| entry.dependency)
        .filter_map(|(key, entry)| {
            let (_, asked_key) = asked.iter().find(|(source, _)| *source == entry.source)?;
            Some((key.clone(), asked_key.clone()))
        })
        .collect();
    for (twin, asked_key) in twins {
        lock.remove(&twin);
        for (_, entry) in &mut lock.entries {
            let mut requires = Vec::new();
            for key in entry.requires.drain(..) {
                let key = if key == twin { asked_key.clone() } else { key };
                if !requires.contains(&key) {
                    requires.push(key);
                }
            }
            entry.requires = requires;
        }
    }
}

/// The new version of a file upgraded in place (`stimulus.min.js`) has to be in the range of every
/// file that imports it, since the old copy is gone.
async fn check_in_place(
    cdn: &Cdn,
    declared: &mut DeclaredBy,
    lock: &Lock,
    key: &str,
    file: &str,
) -> Result<()> {
    let Some(entry) = lock.get(key) else {
        return Ok(());
    };
    let source = Source::from_url(&entry.source)?;
    let wanted: BTreeSet<(String, String)> = importers(lock, key)
        .iter()
        .filter_map(|importer| lock.get(importer))
        .filter_map(|importer| Source::from_url(&importer.source).ok())
        .map(|importer| (importer.package, importer.version))
        .collect();
    fetch_declared(cdn, declared, wanted.clone()).await?;
    let version = range::version(&source.version);
    for (importer, importer_version) in wanted {
        let ranges = declared
            .get(&(importer.clone(), importer_version.clone()))
            .and_then(|declared| declared.get(&source.package))
            .cloned()
            .unwrap_or_default();
        let parsed: Option<Vec<Range>> = if ranges.is_empty() {
            None
        } else {
            ranges.iter().map(|range| Range::parse(range)).collect()
        };
        let Some(parsed) = parsed else {
            bail!(
                "{importer} {importer_version} imports {file} and does not say which versions of \
                 {} it accepts; nothing was changed",
                source.package
            );
        };
        if !version
            .as_ref()
            .is_some_and(|version| parsed.iter().all(|range| range.accepts(version)))
        {
            bail!(
                "{importer} {importer_version} imports {file} and asks for {} {}, which {} is \
                 outside of; nothing was changed",
                source.package,
                ranges.join(" and "),
                source.version
            );
        }
    }
    Ok(())
}

/// Read the `package.json` of each `(package, version)` not read yet.
async fn fetch_declared(
    cdn: &Cdn,
    declared: &mut DeclaredBy,
    wanted: BTreeSet<(String, String)>,
) -> Result<()> {
    for (package, version) in wanted {
        if !declared.contains_key(&(package.clone(), version.clone())) {
            let found = cdn.declared(&package, &version).await?;
            declared.insert((package, version), found);
        }
    }
    Ok(())
}

/// The text of each JS module of `lock`: the new download, or the file on disk when it matches.
fn texts_of(web: &Path, lock: &Lock, writes: &BTreeMap<String, Vec<u8>>) -> Texts {
    let mut texts = Texts::new();
    for (_, entry) in &lock.entries {
        if !entry.is_module() || texts.contains_key(&entry.file) {
            continue;
        }
        let bytes = match writes.get(&entry.file) {
            Some(bytes) => Some(bytes.clone()),
            None => std::fs::read(web.join(&entry.file))
                .ok()
                .filter(|bytes| integrity_of(bytes) == entry.integrity),
        };
        if let Some(text) = bytes.and_then(|bytes| String::from_utf8(bytes).ok()) {
            texts.insert(entry.file.clone(), text);
        }
    }
    texts
}

/// `lit-element 4.2.2 imports lit-html 3.3.2, not 3.3.1 (it asks for ^3.3.0)`, for each move
/// whose importer is still there.
fn report_moves(plan: &Plan, before: &Lock, after: &Lock) {
    let source_of = |key: &str| {
        before
            .get(key)
            .and_then(|entry| Source::from_url(&entry.source).ok())
    };
    let mut lines = Vec::new();
    for step in &plan.moves {
        if after.get(&step.importer).is_none() {
            continue;
        }
        let (Some(importer), Some(from), Some(to), Some(to_entry)) = (
            source_of(&step.importer),
            source_of(&step.from),
            source_of(&step.to),
            before.get(&step.to),
        ) else {
            continue;
        };
        let mut line = format!(
            "  {} {} imports {} {}",
            importer.package, importer.version, to.package, to.version
        );
        if matches!(to.target, Target::File(_)) {
            line.push_str(&format!(" from {}", to_entry.file));
        }
        if from.version != to.version {
            line.push_str(&format!(", not {}", from.version));
        }
        line.push_str(&format!(" (it asks for {})", step.ranges.join(" and ")));
        lines.push(line);
    }
    if !lines.is_empty() {
        println!("One copy of each module:");
        for line in lines {
            println!("{line}");
        }
    }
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

/// Two versions of one package load two copies of it. After the moves, what is left has a reason:
/// an importer's range, an importer that does not say, or the app asking for the older one.
fn warn_twice(lock: &Lock, stays: &[Stay]) {
    let mut versions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (_, entry) in &lock.entries {
        if entry.is_module()
            && let Ok(source) = Source::from_url(&entry.source)
        {
            versions
                .entry(source.package)
                .or_default()
                .insert(source.version);
        }
    }
    let package_of = |key: &str| {
        lock.get(key)
            .and_then(|entry| Source::from_url(&entry.source).ok())
    };
    for (package, versions) in versions {
        if versions.len() < 2 {
            continue;
        }
        let mut list: Vec<String> = versions.into_iter().collect();
        list.sort_by_key(|version| range::version(version));
        let newest = list.last().cloned().unwrap_or_default();
        let mut reasons: Vec<String> = Vec::new();
        for stay in stays {
            let (Some(importer), Some(imported)) =
                (package_of(&stay.importer), package_of(&stay.imported))
            else {
                continue;
            };
            if imported.package != package {
                continue;
            }
            let reason = match &stay.why {
                Why::Outside(ranges) => format!(
                    "{} {} asks for {}",
                    importer.package,
                    importer.version,
                    ranges.join(" and ")
                ),
                Why::Unknown => format!(
                    "{} {} does not say which versions of {package} it accepts",
                    importer.package, importer.version
                ),
                Why::Changed => format!(
                    "{} does not match vendor.lock; run `rwfw vendor verify`",
                    lock.get(&stay.importer)
                        .map(|entry| entry.file.as_str())
                        .unwrap_or_default()
                ),
            };
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
        for (_, entry) in &lock.entries {
            if let Ok(source) = Source::from_url(&entry.source)
                && !entry.dependency
                && entry.is_module()
                && source.package == package
                && source.version != newest
            {
                let reason = format!(
                    "the app asked for {}; `rwfw vendor add {package}@{newest}` moves it",
                    source.version
                );
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
        }
        if reasons.is_empty() {
            reasons.push(
                "jsDelivr built the packages that import it against different versions".to_string(),
            );
        }
        let times = match list.len() {
            2 => "twice".to_string(),
            n => format!("{n} times"),
        };
        let (last, first) = list.split_last().expect("two versions or more");
        eprintln!(
            "  warning: {package} loads {times}, {} and {last}: {}",
            first.join(", "),
            reasons.join("; ")
        );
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
