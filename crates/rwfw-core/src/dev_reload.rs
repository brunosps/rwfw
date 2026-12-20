use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// When this process started serving, for the generation.
static STARTED: LazyLock<u64> = LazyLock::new(crate::streams::now_ms);
/// The changes the watcher announced.
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// What the open pages were rendered against: the process's start and the changes since, as
/// `<ms>-<n>`. The livereload stream sends it at the opening and with each change, and a tab that
/// comes back reloads only when it differs (`dev-livereload.js`).
pub(crate) fn generation() -> String {
    format!("{}-{}", *STARTED, CHANGES.load(Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Snapshot {
    any: Option<SystemTime>,
    css: Option<SystemTime>,
}

pub fn spawn_watcher(roots: Vec<PathBuf>, tx: tokio::sync::broadcast::Sender<String>) {
    LazyLock::force(&STARTED);
    if roots.is_empty() {
        return;
    }

    tokio::spawn(async move {
        let mut last = snapshot_roots(&roots);
        let mut interval = tokio::time::interval(Duration::from_millis(700));

        loop {
            interval.tick().await;
            let current = snapshot_roots(&roots);
            if current == last {
                continue;
            }

            let token = if current.css != last.css {
                "css"
            } else {
                "reload"
            };
            CHANGES.fetch_add(1, Ordering::Relaxed);
            let _ = tx.send(token.to_string());
            last = current;
        }
    });
}

fn snapshot_roots(roots: &[PathBuf]) -> Snapshot {
    let mut snapshot = Snapshot::default();
    for root in roots {
        visit(root, &mut snapshot);
    }
    snapshot
}

fn visit(path: &Path, snapshot: &mut Snapshot) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };

    if metadata.is_file() {
        if let Ok(modified) = metadata.modified() {
            update_latest(&mut snapshot.any, modified);
            if path.extension().is_some_and(|extension| extension == "css") {
                update_latest(&mut snapshot.css, modified);
            }
        }
        return;
    }

    if !metadata.is_dir() {
        return;
    }

    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, ".git" | "target" | "node_modules"))
        {
            continue;
        }
        visit(&path, snapshot);
    }
}

fn update_latest(slot: &mut Option<SystemTime>, candidate: SystemTime) {
    if slot.is_none_or(|current| candidate > current) {
        *slot = Some(candidate);
    }
}
