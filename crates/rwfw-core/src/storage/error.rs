//! The storage's errors (`docs/specs/r27-storage.md`, "Mensagens").

use std::collections::HashMap;

use axum::http::StatusCode;

use crate::error::AppError;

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
    /// `direct_upload` on an S3 disk whose config does not have `direct_upload: true`.
    #[error(
        "storage disk `{0}` does not take direct uploads: set `direct_upload: true` on it and \
         the bucket's CORS (rwfw docs storage)"
    )]
    DirectUploadOff(String),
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

    /// The error as the form's field `name` shows it: a 422 kind is a validation error of the
    /// field, too many tickets a 429 with the field's message, the rest as `From` makes it.
    ///
    /// ```ignore
    /// let cover = state.storage.confirm(&scope, &form.cover).await.map_err(|e| e.field("cover"))?;
    /// ```
    pub fn field(self, name: &str) -> AppError {
        let errors = || HashMap::from([(name.to_string(), vec![self.field_message()])]);
        if self.is_field_error() {
            return AppError::Validation(errors());
        }
        if matches!(self, StorageError::TooManyTickets) {
            return AppError::TooManyRequests {
                retry_after: None,
                errors: errors(),
            };
        }
        AppError::from(self)
    }

    /// The sentence a form shows for this error: `rwfw.storage.*` for the 422 kinds and for too
    /// many tickets, in the request's language. Outside a request, and for the other kinds, the
    /// English `Display`.
    pub(crate) fn field_message(&self) -> String {
        let Some(locale) = crate::i18n::current() else {
            return self.to_string();
        };
        match self {
            StorageError::TooLarge { max } => {
                locale.t_with(crate::i18n::key!("rwfw.storage.too_large"), &[("max", max)])
            }
            StorageError::TypeNotAllowed(mime) => locale.t_with(
                crate::i18n::key!("rwfw.storage.type_not_allowed"),
                &[("type", mime)],
            ),
            StorageError::TypeMismatch(mime) => locale.t_with(
                crate::i18n::key!("rwfw.storage.type_mismatch"),
                &[("type", mime)],
            ),
            StorageError::Empty => locale.t(crate::i18n::key!("rwfw.storage.empty")),
            StorageError::NotPending => locale.t(crate::i18n::key!("rwfw.storage.not_pending")),
            StorageError::InvalidTicket => {
                locale.t(crate::i18n::key!("rwfw.storage.invalid_ticket"))
            }
            StorageError::UploadMissing => {
                locale.t(crate::i18n::key!("rwfw.storage.upload_missing"))
            }
            StorageError::UploadMismatch => {
                locale.t(crate::i18n::key!("rwfw.storage.upload_mismatch"))
            }
            StorageError::TooManyTickets => {
                locale.t(crate::i18n::key!("rwfw.storage.too_many_tickets"))
            }
            _ => self.to_string(),
        }
    }

    pub(crate) fn invalid_key(key: &str, reason: &'static str) -> Self {
        StorageError::InvalidKey {
            key: key.to_string(),
            reason,
        }
    }
}

/// The status of [`StorageError::status`]; the field errors on the field `file`, which the
/// ticket's route answers and `<x-upload>` shows. [`StorageError::field`] names another field.
impl From<StorageError> for AppError {
    fn from(error: StorageError) -> Self {
        match error.status() {
            StatusCode::UNPROCESSABLE_ENTITY | StatusCode::TOO_MANY_REQUESTS => error.field("file"),
            StatusCode::NOT_FOUND => AppError::NotFound(error.to_string()),
            StatusCode::CONFLICT => AppError::Conflict(error.to_string()),
            StatusCode::BAD_GATEWAY => AppError::BadGateway(error.to_string()),
            _ => AppError::Internal(anyhow::Error::new(error)),
        }
    }
}

impl From<sea_orm::DbErr> for StorageError {
    fn from(error: sea_orm::DbErr) -> Self {
        StorageError::Database(error.to_string())
    }
}

/// A field message of the storage that is not a [`StorageError`]: `key`'s text in the request's
/// language, or `english` outside a request.
pub(crate) fn field_text(key: &str, english: &str) -> String {
    crate::i18n::current().map_or_else(|| english.to_string(), |locale| locale.t(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_field_errors_go_on_the_field() {
        let (status, body, _) = AppError::from(StorageError::TooLarge { max: 5 }).parts();
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body,
            serde_json::json!({
                "errors": { "file": ["the file is larger than 5 bytes"] },
                "code": "validation"
            })
        );
        let (status, body, _) = StorageError::NotPending.field("cover").parts();
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body["errors"]["cover"][0],
            "the upload is no longer pending: send it again"
        );
        let (status, body, _) = StorageError::TooManyTickets.field("cover").parts();
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(body["errors"]["cover"][0].is_string(), "{body}");
    }

    #[test]
    fn the_rest_keeps_its_status() {
        let status = |error: StorageError| AppError::from(error).parts().0;
        assert_eq!(
            status(StorageError::NotFound("a".into())),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(StorageError::OtherTenant("a".into())),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(StorageError::Exists("a".into())),
            StatusCode::CONFLICT
        );
        assert_eq!(
            status(StorageError::Busy),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            status(StorageError::DirectUploadOff("media".into())),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let provider = StorageError::Provider {
            status: 503,
            code: "SlowDown".into(),
            message: "secret detail".into(),
        };
        let (status, body, _) = AppError::from(provider).parts();
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(
            body,
            serde_json::json!({ "error": "Bad gateway", "code": "bad_gateway" })
        );
        // A field error stays one through `field`; another error ignores the name.
        assert_eq!(
            StorageError::Exists("a".into()).field("cover").parts().0,
            StatusCode::CONFLICT
        );
    }
}
