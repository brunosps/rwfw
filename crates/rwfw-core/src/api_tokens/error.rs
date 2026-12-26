//! Why a token was not created, rotated or revoked.

use std::collections::HashMap;

use axum::http::StatusCode;

use crate::error::AppError;
use crate::i18n::key;

/// What creating, rotating or revoking a token refuses. With `?` in a handler it answers by
/// itself: the first five as an error of the form's field, the rest by their status.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TokenError {
    /// A token of the same owner on the resource has the name. Field `name`.
    #[error("another token on this resource has this name")]
    NameTaken,
    /// The name is blank or has more than 100 characters. Field `name`.
    #[error("the name must have 1 to 100 characters")]
    NameInvalid,
    /// Whoever asks may not give this role to a token. Field `role`.
    #[error("you may not give this role to a token")]
    RoleNotAllowed,
    /// Field `days`.
    #[error("the validity must be 1 to {max} days")]
    DaysOutOfRange { max: u32 },
    /// Field `overlap`.
    #[error("the old value may last 1 to {max} more hours")]
    OverlapOutOfRange { max: u32 },
    /// 409 `too_many_tokens`: revoke one first.
    #[error("there are already {max} live tokens")]
    TooMany { max: u64 },
    /// 409 `already_rotated`: the value changed since the page was read.
    #[error("the token was already rotated")]
    AlreadyRotated,
    /// 409 `ended`: it expired or was revoked, so create another.
    #[error("the token has ended")]
    Ended,
    /// 403 `not_yours`: only its owner rotates a personal token, since the value shows.
    #[error("the token belongs to another person")]
    NotYours,
    /// 404.
    #[error("no such token")]
    NotFound,
    /// 401: the session ended while the request ran.
    #[error("the session ended")]
    SessionEnded,
    /// 403 `session_required`: only a person signed in creates, rotates and revokes. An API token,
    /// a guest, a job and a user the code built are none.
    #[error("a person signed in is needed")]
    SessionRequired,
    #[error(transparent)]
    Other(#[from] AppError),
}

impl TokenError {
    pub fn code(&self) -> &'static str {
        match self {
            TokenError::NameTaken => "name_taken",
            TokenError::NameInvalid => "name_invalid",
            TokenError::RoleNotAllowed => "role_not_allowed",
            TokenError::DaysOutOfRange { .. } => "days_out_of_range",
            TokenError::OverlapOutOfRange { .. } => "overlap_out_of_range",
            TokenError::TooMany { .. } => "too_many_tokens",
            TokenError::AlreadyRotated => "already_rotated",
            TokenError::Ended => "ended",
            TokenError::NotYours => "not_yours",
            TokenError::NotFound => "not_found",
            TokenError::SessionEnded => "session_ended",
            TokenError::SessionRequired => "session_required",
            TokenError::Other(_) => "error",
        }
    }

    /// The field of the form the error belongs to.
    pub fn field(&self) -> Option<&'static str> {
        match self {
            TokenError::NameTaken | TokenError::NameInvalid => Some("name"),
            TokenError::RoleNotAllowed => Some("role"),
            TokenError::DaysOutOfRange { .. } => Some("days"),
            TokenError::OverlapOutOfRange { .. } => Some("overlap"),
            _ => None,
        }
    }

    /// The sentence for the person, in the request's language (`rwfw.api_tokens.*`).
    pub fn text(&self) -> String {
        let Some(locale) = crate::i18n::current() else {
            return self.to_string();
        };
        match self {
            TokenError::NameTaken => locale.t(key!("rwfw.api_tokens.name_taken")),
            TokenError::NameInvalid => locale.t(key!("rwfw.api_tokens.name_invalid")),
            TokenError::RoleNotAllowed => locale.t(key!("rwfw.api_tokens.role_not_allowed")),
            TokenError::DaysOutOfRange { max } => {
                locale.t_with(key!("rwfw.api_tokens.days_out_of_range"), &[("max", max)])
            }
            TokenError::OverlapOutOfRange { max } => locale.t_with(
                key!("rwfw.api_tokens.overlap_out_of_range"),
                &[("max", max)],
            ),
            TokenError::TooMany { max } => {
                locale.t_with(key!("rwfw.api_tokens.too_many"), &[("max", max)])
            }
            TokenError::AlreadyRotated => locale.t(key!("rwfw.api_tokens.already_rotated")),
            TokenError::Ended => locale.t(key!("rwfw.api_tokens.ended")),
            TokenError::NotYours => locale.t(key!("rwfw.api_tokens.not_yours")),
            TokenError::SessionRequired => locale.t(key!("rwfw.api_tokens.session_required")),
            _ => self.to_string(),
        }
    }
}

impl From<sea_orm::DbErr> for TokenError {
    fn from(error: sea_orm::DbErr) -> Self {
        TokenError::Other(error.into())
    }
}

impl From<TokenError> for AppError {
    fn from(error: TokenError) -> Self {
        if let Some(field) = error.field() {
            return AppError::Validation(HashMap::from([(field.to_string(), vec![error.text()])]));
        }
        let status = match error {
            TokenError::Other(error) => return error,
            TokenError::NotFound => return AppError::NotFound("Not found".into()),
            TokenError::SessionEnded => return AppError::Unauthenticated { pending: false },
            TokenError::NotYours | TokenError::SessionRequired => StatusCode::FORBIDDEN,
            _ => StatusCode::CONFLICT,
        };
        AppError::public(status, error.code()).message(error.text())
    }
}
