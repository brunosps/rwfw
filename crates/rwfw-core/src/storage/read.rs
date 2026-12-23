//! What reading gives back: [`Metadata`], [`Object`], [`Listing`] (section 5 of the spec).

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;

use super::StorageError;

/// A stream of an object's bytes.
pub type ByteStream = BoxStream<'static, Result<Bytes, StorageError>>;

/// What the disk knows of an object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// The size in bytes.
    pub size: u64,
    /// The served type: on the local and memory disks, the one of the key's extension.
    pub content_type: String,
    /// An opaque tag that changes with the content (on the local disk: size, mtime and inode).
    pub etag: String,
    pub last_modified: DateTime<Utc>,
}

/// A byte range of a read, as the `Range` header writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// `bytes=a-b`: from `a` to `b`, both included.
    FromTo(u64, u64),
    /// `bytes=a-`: from `a` to the end.
    From(u64),
    /// `bytes=-n`: the last `n` bytes.
    Last(u64),
}

impl ByteRange {
    /// The bytes `start..end` the range covers in an object of `size` bytes; `None` when it
    /// covers none (a 416).
    pub fn resolve(self, size: u64) -> Option<std::ops::Range<u64>> {
        let range = match self {
            ByteRange::FromTo(start, end) => start..end.saturating_add(1).min(size),
            ByteRange::From(start) => start..size,
            ByteRange::Last(count) => size.saturating_sub(count)..size,
        };
        (range.start < range.end).then_some(range)
    }
}

/// An object being read: its metadata, the range read when one was asked, and the bytes.
pub struct Object {
    pub(crate) metadata: Metadata,
    pub(crate) range: Option<std::ops::Range<u64>>,
    pub(crate) body: ByteStream,
}

impl Object {
    pub(crate) fn new(
        metadata: Metadata,
        range: Option<std::ops::Range<u64>>,
        body: ByteStream,
    ) -> Self {
        Self {
            metadata,
            range,
            body,
        }
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    /// The bytes read, `start..end`, of a `get_range`.
    pub fn range(&self) -> Option<std::ops::Range<u64>> {
        self.range.clone()
    }

    pub fn into_stream(self) -> ByteStream {
        self.body
    }

    /// All the bytes, refused with [`StorageError::TooLarge`] past `max`.
    pub async fn bytes(self, max: u64) -> Result<Bytes, StorageError> {
        let length = self
            .range
            .as_ref()
            .map_or(self.metadata.size, |r| r.end - r.start);
        if length > max {
            return Err(StorageError::TooLarge { max });
        }
        let mut body = self.body;
        let mut out = Vec::with_capacity(length as usize);
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            if (out.len() + chunk.len()) as u64 > max {
                return Err(StorageError::TooLarge { max });
            }
            out.extend_from_slice(&chunk);
        }
        Ok(Bytes::from(out))
    }
}

impl std::fmt::Debug for Object {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Object")
            .field("metadata", &self.metadata)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

/// An entry of a [`Listing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub size: u64,
    pub last_modified: DateTime<Utc>,
}

/// Up to 1000 entries in the byte order of the keys, and the key to go on from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// `Some` when there may be more: pass it as `after`.
    pub next: Option<String>,
}
