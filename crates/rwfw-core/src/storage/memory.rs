//! The `memory` disk: the tests' (section 1 of the spec).

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Bytes;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};

use super::StorageError;
use super::driver::{Driver, Write};
use super::read::{ByteRange, ByteStream, Entry, Listing, Metadata, Object};
use super::types;

/// An object kept in memory.
#[derive(Debug)]
struct Stored {
    bytes: Bytes,
    metadata: Metadata,
}

/// The objects in memory, shared by the clones.
#[derive(Clone, Debug, Default)]
pub(crate) struct Memory {
    objects: Arc<Mutex<BTreeMap<String, Stored>>>,
    /// The operations the tests asked to fail once (`app.storage().fail_next(..)`).
    failures: Arc<Mutex<Vec<Op>>>,
}

/// An operation of the disk, for [`Memory::fail_next`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Create,
    Head,
    Get,
    List,
    Delete,
}

impl Memory {
    /// The next `op` fails with a provider's 503, once.
    pub(crate) fn fail_next(&self, op: Op) {
        self.failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(op);
    }

    /// The failure asked for `op`, taken.
    fn failure(&self, op: Op) -> Result<(), StorageError> {
        let mut failures = self
            .failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match failures.iter().position(|failing| *failing == op) {
            Some(at) => {
                failures.remove(at);
                Err(StorageError::Provider {
                    status: 503,
                    code: "ServiceUnavailable".to_string(),
                    message: format!("the test asked {op:?} to fail"),
                })
            }
            None => Ok(()),
        }
    }

    /// The lock is never held across an await, so a poisoned one only means a test panicked.
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Stored>> {
        self.objects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Every object's key and metadata, sorted by key (for the test harness).
    pub(crate) fn entries(&self) -> Vec<(String, Metadata)> {
        self.lock()
            .iter()
            .map(|(key, stored)| (key.clone(), stored.metadata.clone()))
            .collect()
    }

    /// The bytes of an object (for the test harness).
    pub(crate) fn bytes(&self, key: &str) -> Option<Bytes> {
        self.lock().get(key).map(|stored| stored.bytes.clone())
    }
}

/// The first 32 lowercase hex characters of the SHA-256 of `bytes`.
fn etag_of(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[async_trait::async_trait]
impl Driver for Memory {
    async fn create(
        &self,
        key: &str,
        mut body: ByteStream,
        _write: &Write,
    ) -> Result<(), StorageError> {
        self.failure(Op::Create)?;
        let mut data = Vec::new();
        while let Some(chunk) = body.next().await {
            data.extend_from_slice(&chunk?);
        }
        let bytes = Bytes::from(data);
        let metadata = Metadata {
            size: bytes.len() as u64,
            content_type: types::served_type(&types::type_of_key(key)).to_string(),
            etag: etag_of(&bytes),
            last_modified: crate::clock::now(),
        };

        let mut objects = self.lock();
        if objects.contains_key(key) {
            return Err(StorageError::Exists(key.to_string()));
        }
        // `a/b` cannot be created when `a` or `a/b`'s other ancestors are objects.
        let ancestor_is_object = key
            .match_indices('/')
            .any(|(at, _)| objects.contains_key(&key[..at]));
        // `a` cannot be created when some `a/...` exists.
        let folder = format!("{key}/");
        let has_children = objects
            .range::<str, _>((Bound::Included(folder.as_str()), Bound::Unbounded))
            .next()
            .is_some_and(|(other, _)| other.starts_with(&folder));
        if ancestor_is_object || has_children {
            return Err(StorageError::KeyConflict(key.to_string()));
        }
        objects.insert(key.to_string(), Stored { bytes, metadata });
        Ok(())
    }

    async fn head(&self, key: &str) -> Result<Option<Metadata>, StorageError> {
        self.failure(Op::Head)?;
        Ok(self.lock().get(key).map(|stored| stored.metadata.clone()))
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Object, StorageError> {
        self.failure(Op::Get)?;
        let (metadata, bytes) = {
            let objects = self.lock();
            let stored = objects
                .get(key)
                .ok_or_else(|| StorageError::NotFound(key.to_string()))?;
            (stored.metadata.clone(), stored.bytes.clone())
        };
        let range = range.and_then(|range| range.resolve(metadata.size));
        let body = match &range {
            Some(range) => bytes.slice(range.start as usize..range.end as usize),
            None => bytes,
        };
        let stream = futures_util::stream::once(std::future::ready(Ok(body))).boxed();
        Ok(Object::new(metadata, range, stream))
    }

    async fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Listing, StorageError> {
        self.failure(Op::List)?;
        if limit == 0 {
            return Ok(Listing::default());
        }
        let objects = self.lock();
        // The first candidate: the prefix itself, or the key after `after` when it is later.
        let lower = match after {
            Some(after) if after >= prefix => Bound::Excluded(after),
            _ => Bound::Included(prefix),
        };
        let mut matching = objects
            .range::<str, _>((lower, Bound::Unbounded))
            .take_while(|(key, _)| key.starts_with(prefix));
        let entries: Vec<Entry> = matching
            .by_ref()
            .take(limit)
            .map(|(key, stored)| Entry {
                key: key.clone(),
                size: stored.metadata.size,
                last_modified: stored.metadata.last_modified,
            })
            .collect();
        let more = entries.len() == limit && matching.next().is_some();
        let next = more
            .then(|| entries.last().map(|entry| entry.key.clone()))
            .flatten();
        Ok(Listing { entries, next })
    }

    async fn delete(&self, key: &str) -> Result<bool, StorageError> {
        self.failure(Op::Delete)?;
        Ok(self.lock().remove(key).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write() -> Write {
        Write {
            content_type: "application/octet-stream".to_string(),
            attachment: false,
            exclusive: false,
            note: None,
        }
    }

    fn stream(chunks: &[&'static [u8]]) -> ByteStream {
        let items: Vec<Result<Bytes, StorageError>> = chunks
            .iter()
            .map(|chunk| Ok(Bytes::from_static(chunk)))
            .collect();
        futures_util::stream::iter(items).boxed()
    }

    async fn put(disk: &Memory, key: &str, data: &'static [u8]) -> Result<(), StorageError> {
        disk.create(key, stream(&[data]), &write()).await
    }

    async fn read(
        disk: &Memory,
        key: &str,
        range: Option<ByteRange>,
    ) -> (Option<std::ops::Range<u64>>, Bytes) {
        let object = disk.get(key, range).await.unwrap();
        let range = object.range();
        (range, object.bytes(u64::MAX).await.unwrap())
    }

    async fn keys(
        disk: &Memory,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> (Vec<String>, Option<String>) {
        let listing = disk.list(prefix, after, limit).await.unwrap();
        (
            listing.entries.into_iter().map(|e| e.key).collect(),
            listing.next,
        )
    }

    #[tokio::test]
    async fn create_then_head_and_get_the_whole_object() {
        let disk = Memory::default();
        disk.create("docs/a.png", stream(&[b"hel", b"lo"]), &write())
            .await
            .unwrap();
        let head = disk.head("docs/a.png").await.unwrap().unwrap();
        assert_eq!(head.size, 5);
        assert_eq!(head.content_type, "image/png");
        assert_eq!(head.etag.len(), 32);
        assert!(
            head.etag
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        let (range, bytes) = read(&disk, "docs/a.png", None).await;
        assert_eq!(range, None);
        assert_eq!(&bytes[..], b"hello");
        assert_eq!(
            disk.bytes("docs/a.png").unwrap(),
            Bytes::from_static(b"hello")
        );
        assert_eq!(disk.entries().len(), 1);
    }

    #[tokio::test]
    async fn head_of_a_missing_key_is_none_and_get_is_not_found() {
        let disk = Memory::default();
        assert!(disk.head("nope").await.unwrap().is_none());
        assert!(matches!(
            disk.get("nope", None).await,
            Err(StorageError::NotFound(key)) if key == "nope"
        ));
    }

    #[tokio::test]
    async fn get_reads_each_form_of_range() {
        let disk = Memory::default();
        put(&disk, "r", b"0123456789").await.unwrap();
        let (range, bytes) = read(&disk, "r", Some(ByteRange::FromTo(2, 4))).await;
        assert_eq!((range, &bytes[..]), (Some(2..5), &b"234"[..]));
        let (range, bytes) = read(&disk, "r", Some(ByteRange::From(7))).await;
        assert_eq!((range, &bytes[..]), (Some(7..10), &b"789"[..]));
        let (range, bytes) = read(&disk, "r", Some(ByteRange::Last(2))).await;
        assert_eq!((range, &bytes[..]), (Some(8..10), &b"89"[..]));
        let (range, bytes) = read(&disk, "r", Some(ByteRange::FromTo(8, 100))).await;
        assert_eq!((range, &bytes[..]), (Some(8..10), &b"89"[..]));
    }

    #[tokio::test]
    async fn a_range_covering_no_byte_reads_the_whole_object() {
        let disk = Memory::default();
        put(&disk, "r", b"0123456789").await.unwrap();
        let (range, bytes) = read(&disk, "r", Some(ByteRange::From(10))).await;
        assert_eq!((range, &bytes[..]), (None, &b"0123456789"[..]));
        let (range, bytes) = read(&disk, "r", Some(ByteRange::Last(0))).await;
        assert_eq!((range, &bytes[..]), (None, &b"0123456789"[..]));
    }

    #[tokio::test]
    async fn create_twice_is_exists_and_keeps_the_first_content() {
        let disk = Memory::default();
        put(&disk, "k", b"first").await.unwrap();
        assert!(matches!(
            put(&disk, "k", b"second").await,
            Err(StorageError::Exists(key)) if key == "k"
        ));
        assert_eq!(&disk.bytes("k").unwrap()[..], b"first");
    }

    #[tokio::test]
    async fn a_key_cannot_be_inside_an_object() {
        let disk = Memory::default();
        put(&disk, "a", b"x").await.unwrap();
        assert!(matches!(
            put(&disk, "a/b", b"y").await,
            Err(StorageError::KeyConflict(key)) if key == "a/b"
        ));
        assert!(matches!(
            put(&disk, "a/b/c", b"y").await,
            Err(StorageError::KeyConflict(_))
        ));
        assert_eq!(disk.entries().len(), 1);
    }

    #[tokio::test]
    async fn a_key_cannot_be_a_folder_of_another_key() {
        let disk = Memory::default();
        put(&disk, "a/b", b"x").await.unwrap();
        assert!(matches!(
            put(&disk, "a", b"y").await,
            Err(StorageError::KeyConflict(key)) if key == "a"
        ));
        // A sibling that only shares the text prefix is not a conflict.
        put(&disk, "a.c", b"z").await.unwrap();
        put(&disk, "a-b/c", b"z").await.unwrap();
    }

    #[tokio::test]
    async fn a_stream_error_aborts_and_leaves_nothing() {
        let disk = Memory::default();
        let items: Vec<Result<Bytes, StorageError>> = vec![
            Ok(Bytes::from_static(b"abc")),
            Err(StorageError::TooLarge { max: 3 }),
        ];
        let result = disk
            .create("k", futures_util::stream::iter(items).boxed(), &write())
            .await;
        assert!(matches!(result, Err(StorageError::TooLarge { max: 3 })));
        assert!(disk.head("k").await.unwrap().is_none());
        assert!(disk.entries().is_empty());
    }

    #[tokio::test]
    async fn list_follows_the_byte_order_of_the_keys() {
        let disk = Memory::default();
        for key in ["a0", "a/b", "a-b", "a.c"] {
            put(&disk, key, b"x").await.unwrap();
        }
        let (found, next) = keys(&disk, "", None, 100).await;
        assert_eq!(found, ["a-b", "a.c", "a/b", "a0"]);
        assert_eq!(next, None);
    }

    #[tokio::test]
    async fn list_filters_by_prefix_after_and_limit() {
        let disk = Memory::default();
        for key in ["a/1", "a/2", "a/3", "ab", "b/1"] {
            put(&disk, key, b"x").await.unwrap();
        }
        let (found, next) = keys(&disk, "a/", None, 100).await;
        assert_eq!(found, ["a/1", "a/2", "a/3"]);
        assert_eq!(next, None);

        // A plain string prefix, not segment-aware.
        let (found, _) = keys(&disk, "a", None, 100).await;
        assert_eq!(found, ["a/1", "a/2", "a/3", "ab"]);

        let (found, next) = keys(&disk, "a/", None, 2).await;
        assert_eq!(found, ["a/1", "a/2"]);
        assert_eq!(next.as_deref(), Some("a/2"));

        let (found, next) = keys(&disk, "a/", next.as_deref(), 2).await;
        assert_eq!(found, ["a/3"]);
        assert_eq!(next, None);

        // Exactly `limit` entries left: nothing more, so no `next`.
        let (found, next) = keys(&disk, "a/", Some("a/1"), 2).await;
        assert_eq!(found, ["a/2", "a/3"]);
        assert_eq!(next, None);

        // `after` before the prefix does not widen the listing.
        let (found, _) = keys(&disk, "b/", Some("a"), 100).await;
        assert_eq!(found, ["b/1"]);
    }

    #[tokio::test]
    async fn delete_says_whether_there_was_an_object() {
        let disk = Memory::default();
        put(&disk, "k", b"x").await.unwrap();
        assert!(disk.delete("k").await.unwrap());
        assert!(!disk.delete("k").await.unwrap());
        assert!(disk.head("k").await.unwrap().is_none());
        // The key is free again, also as a folder.
        put(&disk, "k/x", b"y").await.unwrap();
    }

    #[tokio::test]
    async fn content_type_comes_from_the_key_extension() {
        let disk = Memory::default();
        for key in ["x.png", "x.svg", "x"] {
            put(&disk, key, b"x").await.unwrap();
        }
        let kind = |key: &'static str| {
            let disk = disk.clone();
            async move { disk.head(key).await.unwrap().unwrap().content_type }
        };
        assert_eq!(kind("x.png").await, "image/png");
        assert_eq!(kind("x.svg").await, "application/octet-stream");
        assert_eq!(kind("x").await, "application/octet-stream");
    }

    #[tokio::test]
    async fn clones_share_the_objects() {
        let disk = Memory::default();
        let other = disk.clone();
        put(&disk, "k", b"x").await.unwrap();
        assert!(other.head("k").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn two_concurrent_creates_of_the_same_key_give_one_ok_and_one_exists() {
        let disk = Memory::default();
        let spawn = |data: &'static [u8]| {
            let disk = disk.clone();
            tokio::spawn(async move { put(&disk, "k", data).await })
        };
        let (first, second) = (spawn(b"one"), spawn(b"two"));
        let results = [first.await.unwrap(), second.await.unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(StorageError::Exists(_))))
                .count(),
            1
        );
    }
}
