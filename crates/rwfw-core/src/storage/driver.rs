//! The disks' common contract, inside the framework: `local`, `memory` and, with the `s3`
//! feature, `s3`. The key reaching a driver is already checked (section 2 of the spec), and the
//! byte stream already counts its size against the limit.

use std::time::Duration;

use super::StorageError;
use super::read::{ByteRange, ByteStream, Listing, Metadata, Object};

/// The most entries one `list` call gives.
pub(crate) const LIST_LIMIT: usize = 1000;

/// What a write asks of the driver besides the bytes.
#[derive(Clone, Debug)]
pub(crate) struct Write {
    /// The served type, already normalized and matching the key's extension.
    pub content_type: String,
    /// Whether the object is stored with `Content-Disposition: attachment` (the S3 driver writes
    /// the header; the others serve by the type at read time).
    pub attachment: bool,
}

#[async_trait::async_trait]
pub(crate) trait Driver: Send + Sync + std::fmt::Debug {
    /// Write `body` at `key`, only if `key` holds nothing: a taken key is
    /// [`StorageError::Exists`], and nothing is written. The object appears whole or not at all.
    /// An error of the stream (a [`StorageError::TooLarge`] from the meter, a client that went
    /// away) aborts the write, removes what was written, and is returned as it came.
    async fn create(&self, key: &str, body: ByteStream, write: &Write) -> Result<(), StorageError>;

    /// The object's metadata, `None` when it does not exist.
    async fn head(&self, key: &str) -> Result<Option<Metadata>, StorageError>;

    /// The object, or the part of it in `range`. [`StorageError::NotFound`] when it does not
    /// exist. A range that covers no byte reads the whole object, with `range()` at `None`.
    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Object, StorageError>;

    /// Up to `limit` keys starting with `prefix`, in the byte order of the keys, after `after`.
    async fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Listing, StorageError>;

    /// Delete the object. `Ok(false)` when it did not exist.
    async fn delete(&self, key: &str) -> Result<bool, StorageError>;

    /// The maintenance's part of an S3 disk: abort the multipart upload `upload_id` of `key`,
    /// or, without one, every upload in progress of `key` (a process may have died between
    /// starting one and noting its id). Nothing elsewhere.
    async fn abort_uploads(
        &self,
        _key: &str,
        _upload_id: Option<&str>,
    ) -> Result<(), StorageError> {
        Ok(())
    }

    /// The maintenance's part of the driver: on the local disk, the files of `.rwfw-tmp` older
    /// than `older_than`. Nothing elsewhere.
    async fn sweep_temporary(&self, _older_than: Duration) -> Result<(), StorageError> {
        Ok(())
    }
}
