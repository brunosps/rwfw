use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Unauthorized: {0}")]
    Unauthorized(String),

    #[error("Forbidden: {0}")]
    Forbidden(String),

    #[error("Validation error")]
    Validation(HashMap<String, Vec<String>>),

    #[error("Bad request: {0}")]
    BadRequest(String),

    #[error("Internal error: {0}")]
    Internal(#[from] anyhow::Error),
}

/// A database error is an internal one, so a handler can use `?` on `sql!` and sea-orm results.
/// Two have their own answer:
/// - a write that row-level security refused is a 404: the row's tenant is not the request's, so
///   for the request it does not exist, as a read would show. A warning names the table;
/// - a table the app's role has no grant on keeps the 500, with the way out in the message.
impl From<sea_orm::DbErr> for AppError {
    fn from(error: sea_orm::DbErr) -> Self {
        let message = error.to_string();
        if is_row_security_refusal(&message) {
            let table = quoted_table(&message).unwrap_or("?");
            let scope = message
                .rsplit_once("(scope: ")
                .map(|(_, rest)| rest.trim_end_matches(')'))
                .unwrap_or("not a request's");
            tracing::warn!(
                table,
                "write refused by row-level security on `{table}` (scope: {scope})"
            );
            return AppError::NotFound("Not found".into());
        }
        if message.contains("permission denied for table") {
            let table = quoted_table(&message).unwrap_or("?");
            return AppError::Internal(anyhow::anyhow!(
                "permission denied for table `{table}`: the app's role gets its grants at startup \
                 and on `rwfw migrate`; a table created outside the migrations needs one of them \
                 again ({message})"
            ));
        }
        AppError::Internal(error.into())
    }
}

/// A bus error from a handler's `?`: a database error takes the way of [`sea_orm::DbErr`], the
/// rest is an internal error.
impl From<crate::bus::BusError> for AppError {
    fn from(error: crate::bus::BusError) -> Self {
        match error {
            crate::bus::BusError::Database(error) => error.into(),
            other => AppError::Internal(other.into()),
        }
    }
}

/// A refused enqueue is a 500 with its message in the log, as any internal error; a database
/// error goes through `From<DbErr>`, as the bus's does.
impl From<crate::jobs::QueueError> for AppError {
    fn from(error: crate::jobs::QueueError) -> Self {
        match error {
            crate::jobs::QueueError::Database(error) => error.into(),
            other => AppError::Internal(other.into()),
        }
    }
}

/// A service the app never provided is a 500, with the type in the log.
impl From<crate::jobs::MissingService> for AppError {
    fn from(error: crate::jobs::MissingService) -> Self {
        AppError::Internal(error.into())
    }
}

/// Postgres's refusal of a row by a policy: "new row violates row-level security policy".
pub(crate) fn is_row_security_refusal(message: &str) -> bool {
    message.contains("violates row-level security policy")
}

/// The table in `… for table "items"` (or `… for table items`), as Postgres names it.
fn quoted_table(message: &str) -> Option<&str> {
    let rest = message.split_once("for table ")?.1;
    let rest = rest.trim_start_matches('"');
    let end = rest
        .find(|c: char| c == '"' || c.is_whitespace())
        .unwrap_or(rest.len());
    Some(&rest[..end]).filter(|table| !table.is_empty())
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, body) = match &self {
            AppError::NotFound(msg) => (StatusCode::NOT_FOUND, serde_json::json!({ "error": msg })),
            AppError::Unauthorized(msg) => (
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": msg }),
            ),
            AppError::Forbidden(msg) => {
                (StatusCode::FORBIDDEN, serde_json::json!({ "error": msg }))
            }
            AppError::Validation(errors) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({ "errors": errors }),
            ),
            AppError::BadRequest(msg) => {
                (StatusCode::BAD_REQUEST, serde_json::json!({ "error": msg }))
            }
            AppError::Internal(err) => {
                tracing::error!(error = %err, "Internal server error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "Internal server error" }),
                )
            }
        };

        let mut response = (status, axum::Json(body)).into_response();
        // The request's transaction rolls back (`crate::scope`).
        response.extensions_mut().insert(crate::scope::Rollback);
        if let AppError::Validation(errors) = self {
            response.extensions_mut().insert(ValidationFailed(errors));
        }
        response
    }
}

/// Response extension on the answer of [`AppError::Validation`]. For a form posted from a page,
/// the shared-props layer turns that answer into a redirect back, with `errors` and `old`
/// stored for the page ([`crate::flash`]); every other request keeps the 422 JSON.
#[derive(Debug, Clone)]
pub struct ValidationFailed(pub HashMap<String, Vec<String>>);

#[cfg(test)]
mod tests {
    use super::*;

    fn db_error(message: &str) -> sea_orm::DbErr {
        sea_orm::DbErr::Custom(message.to_string())
    }

    #[test]
    fn a_row_security_refusal_is_a_404() {
        let error = AppError::from(db_error(
            "Execution Error: error returned from database: new row violates row-level \
             security policy for table \"items\" (scope: tenant set, user unset)",
        ));
        assert!(matches!(error, AppError::NotFound(_)), "{error:?}");
        assert_eq!(
            quoted_table("new row violates row-level security policy for table \"items\""),
            Some("items")
        );
    }

    #[test]
    fn a_missing_grant_says_how_to_get_it() {
        let error = AppError::from(db_error(
            "error returned from database: permission denied for table things",
        ));
        let AppError::Internal(error) = error else {
            panic!("not internal: {error:?}");
        };
        let message = error.to_string();
        assert!(
            message.starts_with("permission denied for table `things`: the app's role"),
            "{message}"
        );
    }

    #[test]
    fn other_database_errors_stay_internal() {
        let error = AppError::from(db_error("duplicate key value violates unique constraint"));
        assert!(matches!(error, AppError::Internal(_)));
    }

    #[test]
    fn every_error_answer_rolls_the_request_back() {
        for error in [
            AppError::NotFound("x".into()),
            AppError::Validation(HashMap::new()),
            AppError::Internal(anyhow::anyhow!("x")),
        ] {
            let response = error.into_response();
            assert!(
                response
                    .extensions()
                    .get::<crate::scope::Rollback>()
                    .is_some()
            );
        }
    }
}
