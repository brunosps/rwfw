//! Live validation in Laravel's Precognition protocol: a form with
//! `data-controller="precognition"` sends itself with `Precognition: true` as the user leaves a
//! field, and the `#[input]` of the route answers with the validation alone. The handler never
//! runs. See `docs/FRONTEND.md`, "Live validation".
//!
//! - **Request:** `Precognition: true`, and `Precognition-Validate-Only: title,body` to validate
//!   only those fields (the ones the user touched).
//! - **Valid:** `204 No Content` with `Precognition-Success: true`.
//! - **Invalid:** `422` with `{"errors": {"field": ["message"]}}`, the errors of any 422,
//!   without its `code`.
//! - **Every answer:** `Precognition: true`, `Vary: Precognition` and `Cache-Control: no-store`.
//!
//! [`precognition_middleware`] keeps the body of a precognitive request away from every
//! extractor but `#[input]`: it moves the body to the [`Precognitive`] extension and leaves the
//! request empty, with a `Content-Type` that axum's `Form` and `Json` refuse (415) before their
//! handler runs. A route without `#[input]` answers without `Precognition: true`, and the layer
//! logs it.

use std::collections::HashMap;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, VARY};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// The request header that asks for validation only, and the response header that says the
/// route answered that way.
pub const PRECOGNITION: &str = "precognition";
/// The fields to validate, separated by commas.
pub const VALIDATE_ONLY: &str = "precognition-validate-only";
/// On the `204` of a valid request.
pub const SUCCESS: &str = "precognition-success";
/// The `Content-Type` a precognitive request carries past [`precognition_middleware`].
pub const HIDDEN_BODY: &str = "application/x-rwfw-precognition";

/// The body of a precognitive request, taken out of it by [`precognition_middleware`]. Only
/// `#[input]` reads it.
#[derive(Clone, Debug)]
pub struct Precognitive {
    pub(crate) body: Bytes,
    pub(crate) content_type: Option<String>,
}

/// Whether the request asks for validation only (`Precognition: true`).
pub fn is_precognitive(headers: &HeaderMap) -> bool {
    headers
        .get(PRECOGNITION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
}

/// The fields of `Precognition-Validate-Only`, in order and without repeats. `None` when the
/// header is missing: then every field is validated. An empty header validates nothing, as in
/// Laravel.
pub fn validate_only(headers: &HeaderMap) -> Option<Vec<String>> {
    let value = headers.get(VALIDATE_ONLY)?.to_str().ok()?;
    let mut fields: Vec<String> = Vec::new();
    for field in value.split(',').map(str::trim).filter(|f| !f.is_empty()) {
        if !fields.iter().any(|known| known == field) {
            fields.push(field.to_string());
        }
    }
    Some(fields)
}

/// Whether an error of `field` answers a request for `name`: the same name, or a field inside
/// it (`author` covers `author.name` and `tags` covers `tags[0]`).
pub(crate) fn covers(name: &str, field: &str) -> bool {
    field == name
        || field
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
}

/// The errors of the requested fields; all of them when `only` is `None`.
pub(crate) fn keep(
    errors: HashMap<String, Vec<String>>,
    only: Option<&[String]>,
) -> HashMap<String, Vec<String>> {
    match only {
        None => errors,
        Some(only) => errors
            .into_iter()
            .filter(|(field, _)| only.iter().any(|name| covers(name, field)))
            .collect(),
    }
}

/// The headers of every precognitive answer.
pub(crate) fn answer(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(PRECOGNITION, HeaderValue::from_static("true"));
    headers.append(VARY, HeaderValue::from_static("Precognition"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The answer to a valid precognitive request: `204` with `Precognition-Success: true`.
pub(crate) fn success() -> Response {
    let mut response = answer(StatusCode::NO_CONTENT.into_response());
    response
        .headers_mut()
        .insert(SUCCESS, HeaderValue::from_static("true"));
    response
}

/// The answer to an invalid precognitive request: the `422` of `AppError::Validation`, without
/// its `code` and without the mark that sends a form back to its page.
pub(crate) fn failed(errors: HashMap<String, Vec<String>>) -> Response {
    answer(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            axum::Json(serde_json::json!({ "errors": errors })),
        )
            .into_response(),
    )
}

/// Middleware: in a precognitive `POST`, `PUT`, `PATCH` or `DELETE`, moves the body to the
/// [`Precognitive`] extension and gives the request an empty body with
/// `Content-Type: application/x-rwfw-precognition`. `#[input]` reads the extension; `Form` and
/// `Json` refuse the request with 415, so a handler that would write never runs. A body over
/// 2 MiB gets `413`.
///
/// On the way back, an answer without `Precognition: true` that the handler may have given (a
/// success, a redirect other than to the login page, or the 415) is logged: the route does not
/// take an `#[input]`, and its form should not have `data-controller="precognition"`.
///
/// `RwfwApp::build` puts it inside the CSRF check, which reads the body before this does.
pub async fn precognition_middleware(request: Request, next: Next) -> Response {
    let has_body = matches!(
        *request.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if !has_body || !is_precognitive(request.headers()) {
        return next.run(request).await;
    }
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let (mut parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, crate::csrf::FORM_FIELD_LIMIT).await else {
        return crate::error::ErrorInfo::framework(StatusCode::PAYLOAD_TOO_LARGE, "too_large")
            .mark(StatusCode::PAYLOAD_TOO_LARGE.into_response());
    };
    let content_type = crate::flash::content_type(&parts.headers);
    parts.extensions.insert(Precognitive { body, content_type });
    parts
        .headers
        .insert(CONTENT_TYPE, HeaderValue::from_static(HIDDEN_BODY));
    parts.headers.remove(CONTENT_LENGTH);

    let response = next.run(Request::from_parts(parts, Body::empty())).await;
    if !response.headers().contains_key(PRECOGNITION) && reached_the_handler(&response) {
        tracing::error!(
            %method,
            %path,
            status = response.status().as_u16(),
            "A precognitive request reached a route that does not answer it: the route does \
             not take an #[input], so its form should not have data-controller=\"precognition\""
        );
    }
    response
}

/// An answer the handler may have given, or the 415 of `Form` or `Json`. A redirect to the
/// login page (`CurrentUser` without a session) or to the confirmation's page (a pending user),
/// a 401/403 or an error page is not.
fn reached_the_handler(response: &Response) -> bool {
    let status = response.status();
    if status == StatusCode::UNSUPPORTED_MEDIA_TYPE || status.is_success() {
        return true;
    }
    status.is_redirection()
        && !response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|location| {
                location.starts_with("/auth/login")
                    || location.starts_with(crate::auth::PENDING_PATH)
                    || location.starts_with(crate::auth::CONFIRM_PATH)
                    || location.starts_with("/auth/second-factor")
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::extract::Form;
    use axum::routing::post;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt as _;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn the_request_header_is_true_in_any_case() {
        assert!(is_precognitive(&headers(&[("precognition", "true")])));
        assert!(is_precognitive(&headers(&[("precognition", " True ")])));
        assert!(!is_precognitive(&headers(&[("precognition", "false")])));
        assert!(!is_precognitive(&headers(&[])));
    }

    #[test]
    fn validate_only_reads_the_list_without_spaces_or_repeats() {
        assert_eq!(validate_only(&headers(&[])), None);
        assert_eq!(
            validate_only(&headers(&[(VALIDATE_ONLY, "title, body,title,,")])),
            Some(vec!["title".to_string(), "body".to_string()])
        );
        assert_eq!(
            validate_only(&headers(&[(VALIDATE_ONLY, "")])),
            Some(vec![])
        );
    }

    #[test]
    fn keep_takes_the_field_and_what_is_inside_it() {
        let errors = HashMap::from([
            ("title".to_string(), vec!["a".to_string()]),
            ("titles".to_string(), vec!["b".to_string()]),
            ("author.name".to_string(), vec!["c".to_string()]),
            ("tags[0]".to_string(), vec!["d".to_string()]),
        ]);
        let only = [
            "title".to_string(),
            "author".to_string(),
            "tags".to_string(),
        ];
        let mut kept: Vec<_> = keep(errors.clone(), Some(&only)).into_keys().collect();
        kept.sort();
        assert_eq!(kept, ["author.name", "tags[0]", "title"]);
        assert_eq!(keep(errors.clone(), None).len(), 4);
        assert!(keep(errors, Some(&[])).is_empty());
    }

    #[test]
    fn the_answers_carry_the_protocol_headers() {
        let ok = success();
        assert_eq!(ok.status(), StatusCode::NO_CONTENT);
        for (name, value) in [
            (PRECOGNITION, "true"),
            (SUCCESS, "true"),
            ("vary", "Precognition"),
            ("cache-control", "no-store"),
        ] {
            assert_eq!(ok.headers()[name], value, "{name}");
        }

        let bad = failed(HashMap::from([(
            "title".to_string(),
            vec!["Title is required".to_string()],
        )]));
        assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(bad.headers()[PRECOGNITION], "true");
        assert!(bad.headers().get(SUCCESS).is_none());
        assert!(
            bad.extensions()
                .get::<crate::error::ValidationFailed>()
                .is_none()
        );
    }

    /// A route with `Form<T>` behind the layer, counting the times its handler ran, and one
    /// that reads what the layer kept.
    fn app(ran: Arc<AtomicUsize>) -> Router {
        #[derive(serde::Deserialize)]
        struct Post {
            #[allow(dead_code)]
            title: Option<String>,
        }
        Router::new()
            .route(
                "/posts",
                post(move |Form(_): Form<Post>| async move {
                    ran.fetch_add(1, Ordering::SeqCst);
                    "created"
                }),
            )
            .route(
                "/kept",
                post(|request: Request| async move {
                    let kept = request.extensions().get::<Precognitive>().cloned();
                    let content_type = request.headers()[CONTENT_TYPE].clone();
                    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
                        .await
                        .unwrap();
                    let kept = kept.unwrap();
                    format!(
                        "{}|{}|{}|{}",
                        content_type.to_str().unwrap(),
                        body.len(),
                        kept.content_type.unwrap_or_default(),
                        String::from_utf8_lossy(&kept.body)
                    )
                }),
            )
            .layer(axum::middleware::from_fn(precognition_middleware))
    }

    async fn send(router: &Router, uri: &str, precognitive: bool, body: Body) -> (u16, String) {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        if precognitive {
            request = request.header(PRECOGNITION, "true");
        }
        let response = router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn the_layer_hides_the_body_from_form_and_keeps_it_for_input() {
        let ran = Arc::new(AtomicUsize::new(0));
        let router = app(ran.clone());

        let (status, _) = send(&router, "/posts", true, Body::from("title=Hi")).await;
        assert_eq!(status, 415);
        assert_eq!(ran.load(Ordering::SeqCst), 0, "the handler never runs");

        let (status, out) = send(&router, "/kept", true, Body::from("title=Hi")).await;
        assert_eq!(status, 200);
        assert_eq!(
            out,
            format!("{HIDDEN_BODY}|0|application/x-www-form-urlencoded|title=Hi")
        );

        // Without the header the layer does nothing.
        let (status, _) = send(&router, "/posts", false, Body::from("title=Hi")).await;
        assert_eq!(status, 200);
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_body_past_the_limit_is_refused() {
        let router = app(Arc::new(AtomicUsize::new(0)));
        let big = "a".repeat(crate::csrf::FORM_FIELD_LIMIT + 1);
        let (status, _) = send(&router, "/posts", true, Body::from(big)).await;
        assert_eq!(status, 413);
    }

    #[test]
    fn the_log_skips_the_login_redirect_and_refusals() {
        let to = |location: &'static str| {
            let mut response = StatusCode::SEE_OTHER.into_response();
            response
                .headers_mut()
                .insert(LOCATION, HeaderValue::from_static(location));
            response
        };
        assert!(reached_the_handler(&to("/blog/posts/1")));
        assert!(!reached_the_handler(&to("/auth/login?return_to=%2F")));
        assert!(reached_the_handler(
            &StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response()
        ));
        assert!(reached_the_handler(&StatusCode::OK.into_response()));
        assert!(!reached_the_handler(&StatusCode::FORBIDDEN.into_response()));
        assert!(!reached_the_handler(
            &StatusCode::INTERNAL_SERVER_ERROR.into_response()
        ));
    }
}
