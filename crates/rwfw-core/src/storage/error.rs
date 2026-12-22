//! The storage's errors (`docs/specs/r27-storage.md`, "Mensagens").

use axum::http::StatusCode;

/// What a storage call can fail with. [`StorageError::status`] is the HTTP status the error
/// answers with by default; `From<StorageError> for AppError` uses it.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StorageError {
    /// The config has no `storage:` section.
    #[error(
        "storage is not configured: add a `storage:` section to the config (rwfw docs storage)"
    )]
    NotConfigured,
    /// `storage.disk(name)`, or a locator, names a disk the config does not have.
    #[error("storage has no disk `{0}`")]
    UnknownDisk(String),
    /// The key is outside the format (section 2 of the spec).
    #[error("invalid storage key `{key}`: {reason}")]
    InvalidKey { key: String, reason: &'static str },
    /// On the local and the memory disks, the key is a folder of another key, or the other way.
    #[error("storage key `{0}` conflicts with a folder or a file of another key")]
    KeyConflict(String),
    /// `Put::at` on a key that holds an object, or that has a row in the pending table.
    #[error("storage key `{0}` is taken: a key is written once")]
    Exists(String),
    /// `delete_in` outside a transaction.
    #[error(
        "storage: delete_in needs a transaction (db.begin()): outside one, the delete would \
         commit before the app's own"
    )]
    NeedsTransaction,
    /// On SQLite, a write of the storage while a transaction of the caller holds the connection.
    #[error(
        "storage: on SQLite, store files before db.begin(): the transaction holds the connection"
    )]
    Busy,
    /// The key is outside the prefix of `for_tenant`.
    #[error("storage key `{0}` belongs to another tenant")]
    OtherTenant(String),
    /// The object does not exist.
    #[error("storage object `{0}` not found")]
    NotFound(String),
    /// `Serve::absolute()` without `app.url` in the config.
    #[error("storage: Serve::absolute() needs app.url in the config")]
    NoAppUrl,
    /// `public_url` on a disk without `public_url` in its config.
    #[error("storage disk `{0}` has no public_url")]
    NotPublic(String),
    /// Above the limit.
    #[error("the file is larger than {max} bytes")]
    TooLarge { max: u64 },
    /// The type is not in the list.
    #[error("files of type {0} are not accepted")]
    TypeNotAllowed(String),
    /// The bytes, or the key's extension, do not match the type.
    #[error("the file is not {0}")]
    TypeMismatch(String),
    /// The file is empty.
    #[error("the file is empty")]
    Empty,
    /// The pending object was already claimed, expired, or is being swept.
    #[error("the upload is no longer pending: send it again")]
    NotPending,
    /// The ticket's token does not verify, or belongs to another user or tenant.
    #[error("the upload ticket is invalid")]
    InvalidTicket,
    /// The confirmation did not find the object.
    #[error("the file was not uploaded")]
    UploadMissing,
    /// The uploaded object's size differs from the declared one.
    #[error("the uploaded file does not match what was declared")]
    UploadMismatch,
    /// The user has too many tickets not confirmed yet.
    #[error("too many uploads waiting: finish or discard the ones in progress")]
    TooManyTickets,
    /// The provider answered an error. The message never carries a signed URL.
    #[error("storage provider error {status} {code}: {message}")]
    Provider {
        status: u16,
        code: String,
        message: String,
    },
    /// The disk failed.
    #[error("storage I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The database failed, or the storage's tables are missing.
    #[error("storage database error: {0}")]
    Database(String),
}

impl StorageError {
    /// The status the error answers with: 404 for a missing object or another tenant's key,
    /// 409 for a taken key, 413 for a body over the limit, 422 for what a form field shows, 429
    /// for too many tickets, 502 for the provider, 500 for the rest.
    pub fn status(&self) -> StatusCode {
        match self {
            StorageError::NotFound(_) | StorageError::OtherTenant(_) => StatusCode::NOT_FOUND,
            StorageError::Exists(_) => StatusCode::CONFLICT,
            StorageError::TooLarge { .. }
            | StorageError::TypeNotAllowed(_)
            | StorageError::TypeMismatch(_)
            | StorageError::Empty
            | StorageError::NotPending
            | StorageError::InvalidTicket
            | StorageError::UploadMissing
            | StorageError::UploadMismatch => StatusCode::UNPROCESSABLE_ENTITY,
            StorageError::TooManyTickets => StatusCode::TOO_MANY_REQUESTS,
            StorageError::Provider { .. } => StatusCode::BAD_GATEWAY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Whether a form shows the error on its field (the 422 kinds).
    pub fn is_field_error(&self) -> bool {
        self.status() == StatusCode::UNPROCESSABLE_ENTITY
    }

    pub(crate) fn invalid_key(key: &str, reason: &'static str) -> Self {
        StorageError::InvalidKey {
            key: key.to_string(),
            reason,
        }
    }
}

impl From<sea_orm::DbErr> for StorageError {
    fn from(error: sea_orm::DbErr) -> Self {
        StorageError::Database(error.to_string())
    }
}
