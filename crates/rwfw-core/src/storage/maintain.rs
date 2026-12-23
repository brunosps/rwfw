//! The storage's maintenance (section 4 of the spec), in the worker's loop next to the mail's
//! and the notifications', and in the tests' `app.jobs().maintain()`: it deletes the objects not
//! claimed in time and the ones the app asked to delete.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use futures_util::StreamExt;

use super::driver::{Driver, LIST_LIMIT};
use super::pending::{Due, Kind};
use super::{Shared, Storage, StorageError, TARGET};

/// The rows one statement marks.
const BATCH: u32 = 100;
/// The rows processed at once.
const CONCURRENCY: usize = 8;
/// The deadline of each call to a disk, with no retry: the row comes back in 10 minutes.
const CALL: Duration = Duration::from_secs(5);
/// The longest a round goes on marking batches.
const BUDGET: Duration = Duration::from_secs(10);

/// What a round did on a disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    /// Objects deleted.
    pub deleted: u64,
    /// Objects that were not there: done too.
    pub missing: u64,
    /// Rows whose work failed; they come back in 10 minutes.
    pub failed: u64,
}

/// What a round did, by disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Round {
    pub disks: BTreeMap<String, Tally>,
}

impl Round {
    pub(crate) fn total(&self) -> Tally {
        self.disks
            .values()
            .fold(Tally::default(), |sum, tally| Tally {
                deleted: sum.deleted + tally.deleted,
                missing: sum.missing + tally.missing,
                failed: sum.failed + tally.failed,
            })
    }
}

enum Outcome {
    /// The row's work is done: it goes.
    Done {
        deleted: u64,
        missing: u64,
    },
    /// A batch of a prefix is done: the row goes on from `cursor`.
    More {
        cursor: String,
        deleted: u64,
        missing: u64,
    },
    Failed(String),
    /// The disk left the config.
    UnknownDisk,
    /// The round had no time for it.
    Skipped,
}

/// One round. Without the section, or without the table, nothing.
pub(crate) async fn maintain(storage: &Storage) -> Round {
    let mut round = Round::default();
    let Ok(shared) = storage.shared() else {
        return round;
    };
    if !shared.table_seen.load(Ordering::Relaxed) {
        if !shared.table.present().await {
            // The boot said it; `put` says it too.
            return round;
        }
        shared.table_seen.store(true, Ordering::Relaxed);
    }
    let started = Instant::now();
    let mut gone = BTreeSet::new();
    while started.elapsed() < BUDGET {
        let due = match shared.table.mark(BATCH).await {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(target: TARGET, "the storage's maintenance could not mark its rows: {error}");
                break;
            }
        };
        if due.is_empty() {
            break;
        }
        let full = due.len() == BATCH as usize;
        let outcomes: Vec<(Due, Outcome)> = futures_util::stream::iter(due)
            .map(|row| async move {
                let outcome = process(shared, &row, started).await;
                (row, outcome)
            })
            .buffer_unordered(CONCURRENCY)
            .collect()
            .await;
        let mut more = false;
        for (row, outcome) in outcomes {
            let tally = round.disks.entry(row.disk.clone()).or_default();
            let updated = match outcome {
                Outcome::Done { deleted, missing } => {
                    tally.deleted += deleted;
                    tally.missing += missing;
                    shared.table.done(row.id).await
                }
                Outcome::More {
                    cursor,
                    deleted,
                    missing,
                } => {
                    tally.deleted += deleted;
                    tally.missing += missing;
                    more = true;
                    shared.table.advance(row.id, &cursor).await
                }
                Outcome::Failed(error) => {
                    tally.failed += 1;
                    shared.note_error(&row.disk, &error);
                    shared.table.failed(row.id, &error).await
                }
                Outcome::UnknownDisk => {
                    tally.failed += 1;
                    if gone.insert(row.disk.clone()) {
                        tracing::warn!(
                            target: TARGET,
                            "rwfw_storage_pending has rows of the disk `{}`, which is not in the \
                             config: they wait until it comes back",
                            row.disk
                        );
                    }
                    shared
                        .table
                        .failed(row.id, "the disk is not in the config")
                        .await
                }
                Outcome::Skipped => shared.table.unmark(row.id).await,
            };
            if let Err(error) = updated {
                tracing::warn!(target: TARGET, "the storage's maintenance could not update its row \
                    of `{}:{}` ({error}); it comes back in 10 minutes", row.disk, row.key);
            }
        }
        if !full && !more {
            break;
        }
    }
    let older_than = Duration::from_secs(u64::from(shared.config.pending_hours) * 3600);
    for (name, driver) in &shared.disks {
        if let Err(error) = call(driver.sweep_temporary(older_than)).await {
            tracing::warn!(target: TARGET, disk = %name,
                "the storage's maintenance could not sweep the disk's temporary files: {error}");
        }
    }
    for (disk, tally) in &round.disks {
        if *tally != Tally::default() {
            tracing::info!(target: TARGET, disk = %disk, deleted = tally.deleted,
                missing = tally.missing, failed = tally.failed, "the storage's maintenance");
        }
    }
    round
}

async fn process(shared: &Shared, row: &Due, started: Instant) -> Outcome {
    if started.elapsed() >= BUDGET {
        return Outcome::Skipped;
    }
    let Ok(driver) = shared.driver(&row.disk) else {
        return Outcome::UnknownDisk;
    };
    let driver: &dyn Driver = driver.as_ref();
    match row.kind {
        Kind::Put => {
            if let Err(error) = call(driver.abort_uploads(&row.key, row.upload_id.as_deref())).await
            {
                return Outcome::Failed(error.to_string());
            }
            delete_one(driver, &row.key).await
        }
        Kind::Ticket | Kind::Delete => delete_one(driver, &row.key).await,
        Kind::DeletePrefix => delete_batch(driver, row, started).await,
    }
}

async fn delete_one(driver: &dyn Driver, key: &str) -> Outcome {
    match call(driver.delete(key)).await {
        Ok(true) => Outcome::Done {
            deleted: 1,
            missing: 0,
        },
        Ok(false) => Outcome::Done {
            deleted: 0,
            missing: 1,
        },
        Err(error) => Outcome::Failed(error.to_string()),
    }
}

/// Up to 1000 keys of the prefix after the cursor; the row goes when the listing comes back
/// empty.
async fn delete_batch(driver: &dyn Driver, row: &Due, started: Instant) -> Outcome {
    let listing = match call(driver.list(&row.key, row.cursor.as_deref(), LIST_LIMIT)).await {
        Ok(listing) => listing,
        Err(error) => return Outcome::Failed(error.to_string()),
    };
    if listing.entries.is_empty() {
        return match listing.next {
            // A listing cut by its deadline before any key.
            Some(cursor) => Outcome::More {
                cursor,
                deleted: 0,
                missing: 0,
            },
            None => Outcome::Done {
                deleted: 0,
                missing: 0,
            },
        };
    }
    let (mut deleted, mut missing, mut last) = (0, 0, None);
    for entry in &listing.entries {
        if started.elapsed() >= BUDGET {
            break;
        }
        match call(driver.delete(&entry.key)).await {
            Ok(true) => deleted += 1,
            Ok(false) => missing += 1,
            // The keys deleted stay deleted; the next try lists them again as gone.
            Err(error) => return Outcome::Failed(error.to_string()),
        }
        last = Some(entry.key.clone());
    }
    match last {
        Some(cursor) => Outcome::More {
            cursor,
            deleted,
            missing,
        },
        None => Outcome::Skipped,
    }
}

/// A call to a disk, within [`CALL`].
async fn call<T>(future: impl Future<Output = Result<T, StorageError>>) -> Result<T, StorageError> {
    match tokio::time::timeout(CALL, future).await {
        Ok(result) => result,
        Err(_) => Err(StorageError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("the disk did not answer in {}s", CALL.as_secs()),
        ))),
    }
}

/// The longest `/health` waits for the counts.
const HEALTH_WAIT: Duration = Duration::from_secs(2);

/// The `storage` of `/health`: `None` without the section.
pub(crate) async fn health(storage: &Storage) -> Option<serde_json::Value> {
    let shared = storage.shared().ok()?;
    let disks: serde_json::Map<String, serde_json::Value> = shared
        .config
        .disks
        .iter()
        .map(|(name, disk)| (name.clone(), serde_json::json!({ "driver": disk.driver() })))
        .collect();
    let errors: serde_json::Map<String, serde_json::Value> = shared
        .last_errors
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(disk, error)| {
            (
                disk.clone(),
                serde_json::json!({ "at": error.at.to_rfc3339(), "error": error.message }),
            )
        })
        .collect();
    let table = shared.table_seen.load(Ordering::Relaxed);
    let counts = if table {
        tokio::time::timeout(HEALTH_WAIT, shared.table.counts())
            .await
            .ok()
            .and_then(Result::ok)
    } else {
        None
    };
    let now = shared.table.clock().now();
    let age = |at: Option<chrono::DateTime<chrono::Utc>>| {
        at.map_or(0, |at| (now - at).num_seconds().max(0))
    };
    let (expired, oldest_expired, failing, oldest_failing, gone) = match counts {
        Some(counts) => {
            let gone: Vec<String> = counts
                .disks
                .iter()
                .filter(|disk| !shared.disks.contains_key(*disk))
                .cloned()
                .collect();
            (
                serde_json::json!(counts.expired),
                serde_json::json!(age(counts.oldest_expired)),
                serde_json::json!(counts.failing),
                serde_json::json!(age(counts.oldest_failing)),
                serde_json::json!(gone),
            )
        }
        None => (
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
        ),
    };
    Some(serde_json::json!({
        "table": table,
        "disks": disks,
        "expired": expired,
        "oldest_secs": oldest_expired,
        "failing": failing,
        "oldest_failing_secs": oldest_failing,
        "last_errors": errors,
        "gone_disks": gone,
    }))
}
