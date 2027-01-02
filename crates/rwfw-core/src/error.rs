use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::borrow::Cow;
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

    /// Nobody is signed in (401 `Unauthenticated`), or a user still has to confirm the email
    /// (`pending`: 403 `email_not_confirmed`): the answers `#[input]` gives, which
    /// [`Authz`](crate::authz::Authz) gives too. A browser's request is sent on to the login or
    /// to the confirmation page by the shared-props layer, through [`crate::auth::SignInRequired`].
    #[error("Unauthenticated")]
    Unauthenticated { pending: bool },

    /// A 403 `confirmation_required`: the action asks the person to say again that it is them
    /// ([`Confirmed`](crate::auth::Confirmed)). The shared-props layer sends a browser to
    /// `/auth/confirm`, and back.
    #[error("Confirmation required")]
    ConfirmationRequired,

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

    /// An error the app names: a status, a stable code and, when the app gives them, a sentence
    /// and details for the user ([`AppError::public`]). The sentence and the details go to the
    /// JSON and to the error page; the other variants' strings never reach the page.
    #[error("{0}")]
    Public(Box<PublicError>),
}

/// What [`AppError::Public`] carries. Build it with [`AppError::public`],
/// [`AppError::message`] and [`AppError::details`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct PublicError {
    /// A 4xx or a 5xx.
    pub status: StatusCode,
    /// Stable, in `snake_case`: what a client matches on, and the key of the page's title and
    /// text in the catalog (`errors.<code>`).
    pub code: Cow<'static, str>,
    /// The sentence for the user, in the request's language: the app's own.
    pub message: Option<String>,
    /// More for the page and the JSON, such as the people to ask for access.
    pub details: Option<serde_json::Value>,
    /// The `Retry-After` of the answer.
    pub retry_after: Option<Duration>,
}

impl std::fmt::Display for PublicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.message {
            Some(message) => write!(f, "{} ({}): {message}", self.status.as_u16(), self.code),
            None => write!(f, "{} ({})", self.status.as_u16(), self.code),
        }
    }
}

/// A code of [`AppError::public`]: `[a-z][a-z0-9_]*`.
fn is_code(code: &str) -> bool {
    let mut chars = code.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl AppError {
    /// An error with the app's status and code, which the JSON carries as `code` and the error
    /// page looks up as `errors.<code>` in the catalog. Add the sentence for the user with
    /// [`message`](Self::message) and more for the page with [`details`](Self::details):
    ///
    /// ```ignore
    /// return Err(AppError::public(StatusCode::CONFLICT, "project_archived")
    ///     .message("The project is archived."));
    /// ```
    ///
    /// The code is `[a-z][a-z0-9_]*` and the status a 4xx or a 5xx; a debug build panics on
    /// another, a release build answers 500 with the code `internal`.
    pub fn public(status: StatusCode, code: impl Into<Cow<'static, str>>) -> Self {
        let code = code.into();
        let valid = is_code(&code) && (status.is_client_error() || status.is_server_error());
        debug_assert!(
            valid,
            "AppError::public({status}, {code:?}): the code is [a-z][a-z0-9_]* and the status a \
             4xx or a 5xx"
        );
        if !valid {
            return AppError::Internal(anyhow::anyhow!(
                "AppError::public({status}, {code:?}): the code is [a-z][a-z0-9_]* and the \
                 status a 4xx or a 5xx"
            ));
        }
        AppError::Public(Box::new(PublicError {
            status,
            code,
            message: None,
            details: None,
            retry_after: None,
        }))
    }

    /// The sentence the user reads, on the page and in the JSON's `error`. On a variant other
    /// than [`Public`](Self::Public) the error becomes a public one first, with the same status,
    /// code and `Retry-After`; a validation error's field errors are lost, so give those
    /// sentences in the map instead. [`Unauthenticated`](Self::Unauthenticated) stays as it is:
    /// its answer in a browser is the login page.
    pub fn message(self, text: impl Into<String>) -> Self {
        if matches!(
            self,
            AppError::Unauthenticated { .. } | AppError::ConfirmationRequired
        ) {
            return self;
        }
        let mut public = self.into_public();
        public.message = Some(text.into());
        AppError::Public(public)
    }

    /// More for the page and the JSON (`details`), as [`message`](Self::message) does.
    pub fn details(self, details: serde_json::Value) -> Self {
        if matches!(
            self,
            AppError::Unauthenticated { .. } | AppError::ConfirmationRequired
        ) {
            return self;
        }
        let mut public = self.into_public();
        public.details = Some(details);
        AppError::Public(public)
    }

    fn into_public(self) -> Box<PublicError> {
        if let AppError::Public(public) = self {
            return public;
        }
        // The cause does not go in the public error, so it goes to the log here.
        match &self {
            AppError::Internal(error) => tracing::error!(error = %error, "Internal server error"),
            AppError::BadGateway(error) => tracing::error!(error = %error, "Bad gateway"),
            _ => {}
        }
        let (status, _, retry_after) = self.parts();
        Box::new(PublicError {
            status,
            code: Cow::Owned(self.code().to_string()),
            message: None,
            details: None,
            retry_after,
        })
    }

    /// The stable code of the error: what a client matches on (the JSON's `code`), and the key
    /// of the error page's texts. The app's own with [`public`](Self::public).
    pub fn code(&self) -> &str {
        match self {
            AppError::NotFound(_) => "not_found",
            AppError::Unauthorized(_) => "unauthorized",
            AppError::Forbidden(_) => "forbidden",
            AppError::Unauthenticated { pending: false } => "unauthorized",
            AppError::Unauthenticated { pending: true } => "email_not_confirmed",
            AppError::ConfirmationRequired => "confirmation_required",
            AppError::Validation(_) => "validation",
            AppError::BadRequest(_) => "bad_request",
            AppError::Conflict(_) => "conflict",
            AppError::BadGateway(_) => "bad_gateway",
            AppError::PayloadTooLarge(_) => "too_large",
            AppError::Internal(_) => "internal",
            AppError::TooManyRequests { .. } => "rate_limited",
            AppError::Unavailable { .. } => "unavailable",
            AppError::Public(public) => &public.code,
        }
    }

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
        if crate::db_errors::sqlstate(&error).as_deref() == Some("57014") {
            tracing::error!(
                target: "rwfw::db",
                "a statement was cancelled (SQLSTATE 57014, query_canceled): \
                 `database.statement_timeout_ms` may be the cause"
            );
            return AppError::Unavailable { retry_after: None };
        }
        if crate::db_errors::is_row_security_refusal(&error) {
            // In another language the name is somewhere in the message.
            let table = quoted_table(&message).unwrap_or(&message);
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
        if crate::db_errors::is_grant_refusal(&error)
            && let Some(advice) = grant_advice(&message)
        {
            return AppError::Internal(anyhow::anyhow!(advice));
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

/// What to do about a refusal of Postgres for lack of a right: `None` when the text, in English,
/// names something `migrate` gives no grant on, or an owner's right. In another language it may be
/// any of them, and the advice says so.
fn grant_advice(message: &str) -> Option<String> {
    const GRANTS: &str = "the app's role gets its grants at startup and on `rwfw migrate`; a \
                          table created outside the migrations needs one of them again";
    if let Some(table) = quoted_table(message) {
        return Some(format!(
            "permission denied for table `{table}`: {GRANTS} ({message})"
        ));
    }
    let english = ["permission denied for ", "must be owner of "]
        .iter()
        .any(|text| message.contains(text));
    (!english).then(|| {
        format!(
            "the app's role has no right to do this. If it is a grant on a table: {GRANTS}. What \
             only the owner does goes in a migration ({message})"
        )
    })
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
        let (status, mut body, retry_after) = match self {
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
            AppError::Unauthenticated { pending: false } => (
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": "Unauthenticated" }),
                None,
            ),
            AppError::Unauthenticated { pending: true } => (
                StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "email_not_confirmed" }),
                None,
            ),
            AppError::ConfirmationRequired => (
                StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "confirmation_required" }),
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
            AppError::Public(public) => {
                let message = public
                    .message
                    .clone()
                    .unwrap_or_else(|| public.status.canonical_reason().unwrap_or("Error").into());
                let mut body = serde_json::json!({ "error": message, "code": public.code });
                if let Some(details) = &public.details {
                    body["details"] = details.clone();
                }
                (public.status, body, public.retry_after)
            }
        };
        // The stable code, next to the `error` that stays as it was.
        body["code"] = serde_json::Value::String(self.code().to_string());
        (status, body, retry_after)
    }
}

impl IntoResponse for AppError {
    fn into_response(mut self) -> Response {
        // The messages that are keys, in the request's language: the JSON, the flash and the
        // page get the sentences. A socket's reply (`parts`) is not translated.
        match &mut self {
            AppError::Validation(errors) | AppError::TooManyRequests { errors, .. } => {
                crate::i18n::translate_errors(errors)
            }
            _ => {}
        }
        match &self {
            AppError::Internal(err) => tracing::error!(error = %err, "Internal server error"),
            AppError::BadGateway(err) => tracing::error!(error = %err, "Bad gateway"),
            AppError::Public(public) if public.status.is_server_error() => {
                tracing::error!(code = %public.code, error = %public, "Server error")
            }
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
        // A refusal is not a route that forgot to check (`authz::VerifyAuthorized`).
        if status.is_client_error() {
            response.extensions_mut().insert(crate::authz::Refused);
        }
        // What the error page may show. Only the app's own error brings its sentence and
        // details: the string of another variant (`invalid_password`, `Missing permission: ..`)
        // is for the JSON, not for the page.
        let (message, details) = match &self {
            AppError::Public(public) => (public.message.clone(), public.details.clone()),
            _ => (None, None),
        };
        response.extensions_mut().insert(ErrorInfo {
            status,
            code: Cow::Owned(self.code().to_string()),
            message,
            details,
            retry_after,
        });
        match self {
            AppError::ConfirmationRequired => {
                response
                    .extensions_mut()
                    .insert(crate::auth::AskConfirmation);
            }
            AppError::Unauthenticated { pending } => {
                response
                    .extensions_mut()
                    .insert(crate::auth::SignInRequired { pending });
            }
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

/// Response extension on an error answer the error pages may render (`docs/I18N.md`): the
/// answer of an `AppError`, of the CSRF check, of the body limits and of `authz.verify: enforce`.
/// The layer of the error pages takes it out when it renders the page.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ErrorInfo {
    pub status: StatusCode,
    pub code: Cow<'static, str>,
    /// The app's sentence ([`AppError::message`]); `None` for the framework's own errors, whose
    /// strings never reach the page.
    pub message: Option<String>,
    pub details: Option<serde_json::Value>,
    pub retry_after: Option<Duration>,
}

impl ErrorInfo {
    /// The mark of an error the framework answers itself (the CSRF check, the body limits,
    /// `authz.verify: enforce`, `require_permission`, the 415 of `#[input]`): its own code, and no
    /// sentence, since the page says the catalog's.
    pub(crate) fn framework(status: StatusCode, code: &'static str) -> Self {
        ErrorInfo {
            status,
            code: Cow::Borrowed(code),
            message: None,
            details: None,
            retry_after: None,
        }
    }

    /// `response` with this mark, for the error pages to render ([`crate::view::error_pages`]).
    pub(crate) fn mark(self, mut response: Response) -> Response {
        response.extensions_mut().insert(self);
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
    fn a_refusal_that_is_not_of_a_table_gets_no_advice_it_cannot_use() {
        use crate::db_errors::answered;
        let said = |error| match AppError::from(error) {
            AppError::Internal(error) => error.to_string(),
            other => panic!("not internal: {other:?}"),
        };
        for text in [
            "permission denied for schema private",
            "must be owner of table things",
        ] {
            // Without the routine, which a fake answer has not, only the English text tells.
            assert!(!said(answered("42501", text)).contains("migrate"), "{text}");
            assert_eq!(grant_advice(text), None, "{text}");
        }
        let other = grant_advice("permissão negada para tabela things").unwrap();
        assert!(other.contains("rwfw migrate"), "{other}");
        assert!(other.contains("permissão negada"), "{other}");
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

    #[tokio::test]
    async fn a_public_error_carries_its_code_its_sentence_and_its_details() {
        let error = AppError::public(StatusCode::CONFLICT, "project_archived")
            .message("The project is archived.")
            .details(serde_json::json!({ "since": "2026-12-01" }));
        assert_eq!(error.code(), "project_archived");
        let (status, body, retry) = error.parts();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body,
            serde_json::json!({
                "error": "The project is archived.",
                "code": "project_archived",
                "details": { "since": "2026-12-01" },
            })
        );
        assert_eq!(retry, None);
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(
            response
                .extensions()
                .get::<crate::scope::Rollback>()
                .is_some()
        );

        // Without a sentence, the JSON's `error` is the status's.
        let (_, body, _) = AppError::public(StatusCode::FORBIDDEN, "not_a_manager").parts();
        assert_eq!(
            body,
            serde_json::json!({ "error": "Forbidden", "code": "not_a_manager" })
        );
    }

    #[test]
    fn a_sentence_on_another_variant_keeps_its_status_code_and_wait() {
        let error = AppError::Forbidden("Forbidden".into()).message("Ask a manager.");
        assert_eq!(error.code(), "forbidden");
        let (status, body, _) = error.parts();
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "Ask a manager.");

        let wait = Some(Duration::from_secs(30));
        let error = AppError::Unavailable { retry_after: wait }.message("Busy.");
        assert_eq!(error.code(), "unavailable");
        assert_eq!(error.parts().2, wait);
    }

    #[test]
    fn every_variant_has_its_code() {
        let codes = [
            (AppError::NotFound("x".into()), "not_found"),
            (AppError::Unauthorized("x".into()), "unauthorized"),
            (AppError::Forbidden("x".into()), "forbidden"),
            (AppError::Unauthenticated { pending: false }, "unauthorized"),
            (
                AppError::Unauthenticated { pending: true },
                "email_not_confirmed",
            ),
            (AppError::Validation(HashMap::new()), "validation"),
            (AppError::BadRequest("x".into()), "bad_request"),
            (AppError::Conflict("x".into()), "conflict"),
            (AppError::BadGateway("x".into()), "bad_gateway"),
            (AppError::PayloadTooLarge("x".into()), "too_large"),
            (AppError::Internal(anyhow::anyhow!("x")), "internal"),
            (AppError::too_many_requests(None), "rate_limited"),
            (AppError::Unavailable { retry_after: None }, "unavailable"),
        ];
        for (error, code) in codes {
            assert_eq!(error.code(), code, "{error:?}");
        }
    }

    /// The JSON's `error` is a contract with whoever reads it: the `code` is added beside it
    /// and the text stays what it was before the codes.
    #[test]
    fn the_error_text_of_every_variant_is_the_one_from_before_the_codes() {
        let wait = Some(Duration::from_millis(1500));
        let cases = [
            (AppError::NotFound("gone".into()), "gone", "not_found"),
            (AppError::Unauthorized("who".into()), "who", "unauthorized"),
            (AppError::Forbidden("no".into()), "no", "forbidden"),
            (
                AppError::Unauthenticated { pending: false },
                "Unauthenticated",
                "unauthorized",
            ),
            (
                AppError::Unauthenticated { pending: true },
                "email_not_confirmed",
                "email_not_confirmed",
            ),
            (AppError::BadRequest("bad".into()), "bad", "bad_request"),
            (AppError::Conflict("busy".into()), "busy", "conflict"),
            (
                AppError::BadGateway("secret".into()),
                "Bad gateway",
                "bad_gateway",
            ),
            (AppError::PayloadTooLarge("big".into()), "big", "too_large"),
            (
                AppError::Internal(anyhow::anyhow!("secret")),
                "Internal server error",
                "internal",
            ),
            (
                AppError::too_many_requests(wait),
                "Too many requests. Try again in 2 s.",
                "rate_limited",
            ),
            (
                AppError::too_many_requests(None),
                "Too many requests.",
                "rate_limited",
            ),
            (
                AppError::Unavailable { retry_after: wait },
                "The service is busy. Try again in 2 s.",
                "unavailable",
            ),
            (
                AppError::Unavailable { retry_after: None },
                "The service is busy. Try again later.",
                "unavailable",
            ),
        ];
        for (error, text, code) in cases {
            let (_, body, _) = error.parts();
            assert_eq!(
                body,
                serde_json::json!({ "error": text, "code": code }),
                "{error:?}"
            );
        }
        let errors = HashMap::from([("name".to_string(), vec!["required".to_string()])]);
        let (_, body, _) = AppError::Validation(errors.clone()).parts();
        assert_eq!(
            body,
            serde_json::json!({ "errors": { "name": ["required"] }, "code": "validation" })
        );
        let (_, body, _) = AppError::TooManyRequests {
            retry_after: None,
            errors,
        }
        .parts();
        assert_eq!(body["error"], "Too many requests.");
        assert_eq!(body["errors"]["name"][0], "required");
        assert_eq!(body["code"], "rate_limited");
    }

    #[test]
    fn a_code_is_snake_case() {
        assert!(is_code("project_archived"));
        assert!(is_code("e2"));
        for bad in [
            "",
            "Project",
            "2fa",
            "project-archived",
            "projeto arquivado",
        ] {
            assert!(!is_code(bad), "{bad:?}");
        }
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn a_bad_code_is_an_internal_error_in_release() {
        let error = AppError::public(StatusCode::CONFLICT, "Bad Code");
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
