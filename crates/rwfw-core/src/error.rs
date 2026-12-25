use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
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

    /// A 409: the resource is in another state (a storage key already written).
    #[error("Conflict: {0}")]
    Conflict(String),

    /// A 502: a service the app depends on answered an error (the S3 provider). The body says
    /// only `Bad gateway`; the error goes to the log.
    #[error("Bad gateway: {0}")]
    BadGateway(String),

    /// A 413: the body is over the limit (a `storage::Form` above `storage.form_max_mb`).
    #[error("Payload too large: {0}")]
    PayloadTooLarge(String),

    #[error("Internal error: {0}")]
    Internal(anyhow::Error),

    /// A 429 with `Retry-After`: a rate limit refused ([`crate::limits::Limited`]). With field
    /// errors, a form posted from a page goes back to it with them, as a validation error does.
    #[error("Too many requests")]
    TooManyRequests {
        retry_after: Option<Duration>,
        errors: HashMap<String, Vec<String>>,
    },

    /// A 503 with `Retry-After`: a budget refused ([`crate::budget::Refused`]), or a limit that
    /// fails closed while its database fails.
    #[error("Service unavailable")]
    Unavailable { retry_after: Option<Duration> },
}

impl AppError {
    /// A 429 that says when to come back.
    pub fn too_many_requests(retry_after: Option<Duration>) -> Self {
        AppError::TooManyRequests {
            retry_after,
            errors: HashMap::new(),
        }
    }
}

/// Any error is an internal one, but an `AppError` and a rate limit's or a budget's refusal found
/// in its chain, which keep their own answer: with `?` on an `anyhow::Result` the refusal is
/// still a 429 or a 503, not a 500.
impl From<anyhow::Error> for AppError {
    fn from(error: anyhow::Error) -> Self {
        let error = match error.downcast::<AppError>() {
            Ok(app) => return app,
            Err(error) => error,
        };
        for cause in error.chain() {
            if let Some(limited) = cause.downcast_ref::<crate::limits::Limited>() {
                return limited.clone().into();
            }
            if let Some(refused) = cause.downcast_ref::<crate::budget::Refused>() {
                return refused.clone().into();
            }
        }
        AppError::Internal(error)
    }
}

/// A refusal of a rate limit: 429 with `Retry-After`, or 503 when the limit fails closed and its
/// database fails.
impl From<crate::limits::Limited> for AppError {
    fn from(limited: crate::limits::Limited) -> Self {
        if limited.is_unavailable() {
            return AppError::Unavailable {
                retry_after: limited.retry_after(),
            };
        }
        AppError::too_many_requests(limited.retry_after())
    }
}

/// A refusal of a budget: 503 with `Retry-After` (without it when the database failed), or a
/// 500 when the call never passes, which is a programming error.
impl From<crate::budget::Refused> for AppError {
    fn from(refused: crate::budget::Refused) -> Self {
        match refused.reason() {
            crate::budget::Reason::Impossible => AppError::Internal(anyhow::Error::new(refused)),
            _ => AppError::Unavailable {
                retry_after: refused.wait_from(crate::clock::now()),
            },
        }
    }
}

/// A database error is an internal one, so a handler can use `?` on `sql!` and sea-orm results.
/// Two have their own answer:
/// - a write that row-level security refused is a 404: the row's tenant is not the request's, so
///   for the request it does not exist, as a read would show. A warning names the table;
/// - a table the app's role has no grant on keeps the 500, with the way out in the message.
impl From<sea_orm::DbErr> for AppError {
    fn from(error: sea_orm::DbErr) -> Self {
        let message = error.to_string();
        if crate::jobs::driver::sqlstate(&error).as_deref() == Some("57014") {
            tracing::error!(
                target: "rwfw::db",
                "a statement was cancelled (SQLSTATE 57014, query_canceled): \
                 `database.statement_timeout_ms` may be the cause"
            );
            return AppError::Unavailable { retry_after: None };
        }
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

/// A refused preference (an unknown name or channel, a `mandatory` notification) is a 400: the
/// name and the channel come from the user's form. A database, bus or queue error goes the way
/// of its own; the rest of the refusals of a send are a 500, with the message in the log.
impl From<crate::notifications::NotifyError> for AppError {
    fn from(error: crate::notifications::NotifyError) -> Self {
        use crate::notifications::NotifyError;
        match error {
            NotifyError::Database(error) => error.into(),
            NotifyError::Bus(error) => error.into(),
            NotifyError::Queue(error) => error.into(),
            error @ (NotifyError::Mandatory(_)
            | NotifyError::UnknownNotification(_)
            | NotifyError::UnknownPreferenceChannel(_)) => AppError::BadRequest(error.to_string()),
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

impl AppError {
    /// The answer of the error: its status, its JSON body and how long to wait before trying
    /// again (the `Retry-After` of a 429 or a 503). A route's response and a socket call's error
    /// reply both come from here. An internal error's body says only `Internal server error`;
    /// the error itself goes to the log, which this does not write.
    pub fn parts(&self) -> (StatusCode, serde_json::Value, Option<Duration>) {
        match self {
            AppError::NotFound(msg) => (
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": msg }),
                None,
            ),
            AppError::Unauthorized(msg) => (
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": msg }),
                None,
            ),
            AppError::Forbidden(msg) => (
                StatusCode::FORBIDDEN,
                serde_json::json!({ "error": msg }),
                None,
            ),
            AppError::Validation(errors) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({ "errors": errors }),
                None,
            ),
            AppError::BadRequest(msg) => (
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": msg }),
                None,
            ),
            AppError::Conflict(msg) => (
                StatusCode::CONFLICT,
                serde_json::json!({ "error": msg }),
                None,
            ),
            AppError::BadGateway(_) => (
                StatusCode::BAD_GATEWAY,
                serde_json::json!({ "error": "Bad gateway" }),
                None,
            ),
            AppError::PayloadTooLarge(msg) => (
                StatusCode::PAYLOAD_TOO_LARGE,
                serde_json::json!({ "error": msg }),
                None,
            ),
            AppError::Internal(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "Internal server error" }),
                None,
            ),
            AppError::TooManyRequests {
                retry_after,
                errors,
            } => {
                let message = match retry_after {
                    Some(wait) => format!(
                        "Too many requests. Try again in {} s.",
                        crate::limits::ceil_secs(*wait).max(1)
                    ),
                    None => "Too many requests.".to_string(),
                };
                let mut body = serde_json::json!({ "error": message });
                if !errors.is_empty() {
                    body["errors"] = serde_json::json!(errors);
                }
                (StatusCode::TOO_MANY_REQUESTS, body, *retry_after)
            }
            AppError::Unavailable { retry_after } => {
                let message = match retry_after {
                    Some(wait) => format!(
                        "The service is busy. Try again in {} s.",
                        crate::limits::ceil_secs(*wait).max(1)
                    ),
                    None => "The service is busy. Try again later.".to_string(),
                };
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({ "error": message }),
                    *retry_after,
                )
            }
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match &self {
            AppError::Internal(err) => tracing::error!(error = %err, "Internal server error"),
            AppError::BadGateway(err) => tracing::error!(error = %err, "Bad gateway"),
            _ => {}
        }
        let (status, body, retry_after) = self.parts();
        let mut response = (status, axum::Json(body)).into_response();
        if let Some(wait) = retry_after {
            let secs = crate::limits::ceil_secs(wait).max(1);
            response.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_str(&secs.to_string()).expect("digits"),
            );
        }
        // The request's transaction rolls back (`crate::scope`).
        response.extensions_mut().insert(crate::scope::Rollback);
        match self {
            AppError::Validation(errors) => {
                response.extensions_mut().insert(ValidationFailed(errors));
            }
            AppError::TooManyRequests { errors, .. } if !errors.is_empty() => {
                response.extensions_mut().insert(ValidationFailed(errors));
            }
            _ => {}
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

    #[tokio::test]
    async fn the_parts_are_the_response() {
        let errors: [fn() -> AppError; 8] = [
            || AppError::NotFound("gone".into()),
            || AppError::Unauthorized("who".into()),
            || AppError::Forbidden("no".into()),
            || AppError::BadRequest("bad".into()),
            || AppError::Internal(anyhow::anyhow!("secret detail")),
            || {
                AppError::Validation(HashMap::from([(
                    "name".to_string(),
                    vec!["required".to_string()],
                )]))
            },
            || AppError::too_many_requests(Some(Duration::from_millis(1500))),
            || AppError::Unavailable { retry_after: None },
        ];
        for error in errors {
            let (status, body, retry) = error().parts();
            let response = error().into_response();
            assert_eq!(response.status(), status);
            let retry_header = response
                .headers()
                .get(header::RETRY_AFTER)
                .map(|value| value.to_str().unwrap().to_string());
            assert_eq!(
                retry_header,
                retry.map(|wait| crate::limits::ceil_secs(wait).max(1).to_string())
            );
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let read: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(read, body);
            assert!(!body.to_string().contains("secret detail"));
        }
        let (_, _, retry) = AppError::too_many_requests(Some(Duration::from_millis(1500))).parts();
        assert_eq!(retry, Some(Duration::from_millis(1500)));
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
