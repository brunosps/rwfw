//! `put`, the [`Pending`] object and the [`StoredFile`] (section 3 of the spec).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::read::ByteStream;
use super::{Body, Shared, StorageConnection, StorageError};

/// What to write: [`Put::new`] under a new key, or [`Put::at`] a key that must be free.
#[derive(Debug)]
pub struct Put {
    pub(crate) target: Target,
    pub(crate) body: Body,
    pub(crate) content_type: Option<String>,
    pub(crate) filename: Option<String>,
    pub(crate) max_bytes: Option<u64>,
}

#[derive(Debug)]
pub(crate) enum Target {
    /// A new key under the folder.
    New(String),
    /// That key, written once.
    At(String),
}

impl Put {
    /// Write under a new key in `folder`: `<folder>/<UUIDv7 in hex>.<extension of the type>`.
    pub fn new(folder: &str, body: impl Into<Body>) -> Self {
        Self::with(Target::New(folder.to_string()), body.into())
    }

    /// Write at `key`, only if it is free: a key holding an object, or being written, is
    /// [`StorageError::Exists`]. Under `for_tenant`, the key is under the tenant's prefix.
    pub fn at(key: &str, body: impl Into<Body>) -> Self {
        Self::with(Target::At(key.to_string()), body.into())
    }

    fn with(target: Target, body: Body) -> Self {
        Self {
            target,
            body,
            content_type: None,
            filename: None,
            max_bytes: None,
        }
    }

    /// The type. With [`Put::new`] it picks the key's extension; with [`Put::at`] it must be
    /// the type of the key's extension ([`StorageError::TypeMismatch`] otherwise), and
    /// `application/octet-stream` for a key without one. Without it, the key's extension says.
    pub fn content_type(mut self, mime: &str) -> Self {
        self.content_type = Some(mime.to_string());
        self
    }

    /// The name the client gave, kept cleaned as metadata for the app: it never goes into the
    /// key.
    pub fn filename(mut self, name: &str) -> Self {
        self.filename = Some(name.to_string());
        self
    }

    /// The limit, in bytes; `storage.max_file_mb` by default.
    pub fn max_bytes(mut self, max: u64) -> Self {
        self.max_bytes = Some(max);
        self
    }
}

/// A file the storage keeps: what the app saves of it is [`locator`](Self::locator).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredFile {
    pub(crate) disk: String,
    pub(crate) key: String,
    pub(crate) size: u64,
    pub(crate) content_type: String,
    pub(crate) sha256: Option<String>,
    pub(crate) filename: Option<String>,
}

impl StoredFile {
    pub fn disk(&self) -> &str {
        &self.disk
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// `<disk>:<key>`: what the app keeps, so a change of the default disk does not lose it.
    /// Every call that takes a key takes it too.
    pub fn locator(&self) -> String {
        super::key::locator(&self.disk, &self.key)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// The type given to the `put`, normalized (the key's extension's when none was given).
    pub fn content_type(&self) -> &str {
        &self.content_type
    }

    /// The SHA-256 of the bytes, in hex: `None` for a direct upload.
    pub fn sha256(&self) -> Option<&str> {
        self.sha256.as_deref()
    }

    /// The name the client gave, cleaned.
    pub fn filename(&self) -> Option<&str> {
        self.filename.as_deref()
    }
}

/// An object written and not yet the app's: [`claim_in`](Self::claim_in) makes it so, in the
/// transaction that keeps its reference. Dropped without a claim, it is deleted in the
/// background, and the maintenance deletes what that misses.
#[must_use = "a pending object is deleted unless the app claims it: call claim_in"]
pub struct Pending {
    pub(crate) inner: Option<Inner>,
}

pub(crate) struct Inner {
    pub(crate) shared: Arc<Shared>,
    pub(crate) id: Uuid,
    pub(crate) file: StoredFile,
    /// The `put`'s delete when dropped; a confirmed ticket keeps its upload for the form sent
    /// again.
    pub(crate) discard_on_drop: bool,
}

impl Pending {
    fn file(&self) -> &StoredFile {
        &self
            .inner
            .as_ref()
            .expect("a pending object is used before its end")
            .file
    }

    pub fn disk(&self) -> &str {
        &self.file().disk
    }

    pub fn key(&self) -> &str {
        &self.file().key
    }

    pub fn locator(&self) -> String {
        self.file().locator()
    }

    pub fn size(&self) -> u64 {
        self.file().size
    }

    pub fn content_type(&self) -> &str {
        &self.file().content_type
    }

    pub fn sha256(&self) -> Option<&str> {
        self.file().sha256.as_deref()
    }

    pub fn filename(&self) -> Option<&str> {
        self.file().filename.as_deref()
    }

    /// Make the object the app's, in the caller's connection: in a transaction, the claim
    /// rolls back with it. [`StorageError::NotPending`] when the object was claimed, expired or
    /// is being swept: then the app must not keep the reference.
    ///
    /// Outside a transaction (the pool, or the `ScopedDb` on SQLite, which commits each
    /// statement) the claim commits at once: an insert of the app that fails after it leaves the
    /// object with no row, bytes lost in the disk, never a file of the app deleted.
    pub async fn claim_in<C: StorageConnection>(
        mut self,
        conn: &C,
    ) -> Result<StoredFile, StorageError> {
        let inner = self.inner.take().expect("a pending object is claimed once");
        if inner
            .shared
            .table
            .claim(conn.__connection(), inner.id)
            .await?
        {
            Ok(inner.file)
        } else {
            Err(StorageError::NotPending)
        }
    }

    /// Delete the object and its row now: for the validation that failed after the write.
    pub async fn discard(mut self) -> Result<(), StorageError> {
        let inner = self
            .inner
            .take()
            .expect("a pending object is discarded once");
        discard(&inner).await
    }
}

async fn discard(inner: &Inner) -> Result<(), StorageError> {
    let driver = inner.shared.driver(&inner.file.disk)?;
    driver.delete(&inner.file.key).await?;
    inner.shared.table.remove(inner.id).await
}

impl Drop for Pending {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        if !inner.discard_on_drop {
            return;
        }
        // Without a runtime, the maintenance deletes it when the row expires.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Err(error) = discard(&inner).await {
                    tracing::debug!(
                        target: super::TARGET,
                        "a pending object dropped without a claim was not deleted now ({error}); \
                         the maintenance deletes it when its row expires"
                    );
                }
            });
        }
    }
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.inner {
            Some(inner) => f.debug_tuple("Pending").field(&inner.file).finish(),
            None => f.write_str("Pending(ended)"),
        }
    }
}

/// What a write counted, once its stream ended.
#[derive(Debug, Default)]
pub(crate) struct Meter {
    pub size: u64,
    pub hasher: Sha256,
    pub over: bool,
    /// The first bytes, for the check of an inline type.
    pub head: Vec<u8>,
}

/// The bytes the check of a type reads.
pub(crate) const SNIFF_BYTES: usize = 4096;

/// `stream` counted and hashed: past `max` bytes it ends with [`StorageError::TooLarge`]; with
/// `idle`, a stream silent that long ends with an error too.
pub(crate) fn metered(
    stream: ByteStream,
    max: u64,
    idle: Option<Duration>,
) -> (ByteStream, Arc<Mutex<Meter>>) {
    let meter = Arc::new(Mutex::new(Meter::default()));
    let counted = meter.clone();
    let stream: ByteStream = match idle {
        Some(idle) => Box::pin(idle_limited(stream, idle)),
        None => stream,
    };
    let stream = stream.map(move |item: Result<Bytes, StorageError>| {
        let chunk = item?;
        let mut meter = counted.lock().unwrap_or_else(|e| e.into_inner());
        if meter.over {
            return Err(StorageError::TooLarge { max });
        }
        meter.size += chunk.len() as u64;
        if meter.size > max {
            meter.over = true;
            return Err(StorageError::TooLarge { max });
        }
        meter.hasher.update(&chunk);
        if meter.head.len() < SNIFF_BYTES {
            let take = (SNIFF_BYTES - meter.head.len()).min(chunk.len());
            meter.head.extend_from_slice(&chunk[..take]);
        }
        Ok(chunk)
    });
    (Box::pin(stream), meter)
}

fn idle_limited(
    stream: ByteStream,
    idle: Duration,
) -> impl futures_util::Stream<Item = Result<Bytes, StorageError>> {
    futures_util::stream::unfold(Some(stream), move |state| async move {
        let mut stream = state?;
        match tokio::time::timeout(idle, stream.next()).await {
            Ok(Some(item)) => Some((item, Some(stream))),
            Ok(None) => None,
            Err(_) => Some((
                Err(StorageError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("the upload stopped for {}s", idle.as_secs()),
                ))),
                None,
            )),
        }
    })
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
