//! Method spoofing: a form-encoded `POST` with `_method=put`, `patch` or `delete`
//! reaches the handler of that method. HTML forms only send GET and POST, and
//! without Turbo a `<form method="put">` becomes a GET; with this a form keeps
//! `method="post"` and works with Turbo, without it and with `data-turbo="false"`.
//! See `docs/FRONTEND.md`, "PUT, PATCH and DELETE from a form".
//!
//! The change has to happen before routing: a middleware added with
//! `Router::layer` runs after the router picked the handler for the method.
//! [`around`] wraps the whole app in an outer router for that, and
//! `RwfwApp::build` uses it.

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Name of the hidden form field that carries the method.
pub const METHOD_FIELD: &str = "_method";

/// Middleware: in a `POST` whose body is `application/x-www-form-urlencoded`, the
/// `_method` field (`put`, `patch` or `delete`, any case) becomes the request's
/// method. Any other value leaves the request a POST; it never becomes a GET,
/// which would skip the CSRF check. The body reaches the handler whole,
/// `_method` included. A path exempt from CSRF (`/api/`, `/auth/sso/`) keeps its method,
/// so every changed request still passes the CSRF check. A body over 2 MiB gets
/// `413 Payload Too Large`.
///
/// It must run before routing: use [`around`], or wrap a router in it with
/// `axum::middleware::from_fn`, not `Router::layer`.
pub async fn method_override(request: Request, next: Next) -> Response {
    if request.method() != Method::POST
        || !crate::csrf::is_form_urlencoded(request.headers())
        || !crate::csrf::requires_csrf(request.uri().path(), request.headers())
    {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, crate::csrf::FORM_FIELD_LIMIT).await else {
        let mut refused =
            crate::error::ErrorInfo::framework(StatusCode::PAYLOAD_TOO_LARGE, "too_large")
                .mark(StatusCode::PAYLOAD_TOO_LARGE.into_response());
        // The layer that chooses the locale is inside this one: the error page chooses it.
        refused
            .extensions_mut()
            .insert(crate::i18n::RefusedRequest(std::sync::Arc::new(parts)));
        return refused;
    };
    if let Some(method) = spoofed_method(&bytes) {
        parts.method = method;
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

/// `app` inside an outer router that runs [`method_override`] before `app`
/// routes the request. The outer router has `app` as its fallback: routes,
/// merges and layers added to it afterwards work, but a `.fallback(..)` on it
/// replaces `app`. Put the app's 404 handler in `app` (`RwfwApp::fallback`).
pub fn around(app: Router) -> Router {
    use tower::Layer as _;
    Router::new().fallback_service(axum::middleware::from_fn(method_override).layer(app))
}

fn spoofed_method(body: &[u8]) -> Option<Method> {
    let pairs = serde_urlencoded::from_bytes::<Vec<(String, String)>>(body).ok()?;
    let value = pairs
        .into_iter()
        .find_map(|(key, value)| (key == METHOD_FIELD).then_some(value))?;
    match value.trim().to_ascii_uppercase().as_str() {
        "PUT" => Some(Method::PUT),
        "PATCH" => Some(Method::PATCH),
        "DELETE" => Some(Method::DELETE),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::CONTENT_TYPE;
    use axum::routing::{get, post, put};
    use tower::ServiceExt as _;

    const FORM: &str = "application/x-www-form-urlencoded";

    /// Each handler answers with its method and the body it got.
    async fn echo(request: Request) -> String {
        let method = request.method().clone();
        let body = axum::body::to_bytes(request.into_body(), usize::MAX)
            .await
            .unwrap();
        format!("{method} {}", String::from_utf8_lossy(&body))
    }

    fn app() -> Router {
        around(
            Router::new()
                .route("/posts/{id}", get(echo).put(echo).patch(echo).delete(echo))
                .route("/only-put", put(echo))
                .route("/both", post(echo).delete(echo))
                .route("/api/things/{id}", post(echo).delete(echo))
                .route("/o/{org}/p/sso/{id}", post(echo).delete(echo))
                .route("/auth/sso/{id}", post(echo).delete(echo)),
        )
    }

    async fn send(
        method: Method,
        uri: &str,
        content_type: Option<&str>,
        body: &str,
    ) -> (u16, String) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(content_type) = content_type {
            request = request.header(CONTENT_TYPE, content_type);
        }
        let response = app()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    async fn post_form(uri: &str, body: &str) -> (u16, String) {
        send(Method::POST, uri, Some(FORM), body).await
    }

    #[tokio::test]
    async fn the_field_picks_the_handler_and_the_body_arrives_whole() {
        for (value, method) in [("put", "PUT"), ("PATCH", "PATCH"), (" Delete ", "DELETE")] {
            let body = format!("title=Hi&_method={value}&_csrf=t");
            let (status, out) = post_form("/posts/7", &body).await;
            assert_eq!(status, 200, "{value}");
            assert_eq!(out, format!("{method} {body}"));
        }
    }

    #[tokio::test]
    async fn it_happens_before_routing() {
        // The route has no POST handler: without the change this is a 405.
        let (status, out) = post_form("/only-put", "_method=put").await;
        assert_eq!((status, out.as_str()), (200, "PUT _method=put"));
        let (status, _) = post_form("/only-put", "a=1").await;
        assert_eq!(status, 405);

        let (_, out) = post_form("/both", "_method=delete").await;
        assert!(out.starts_with("DELETE "), "{out}");
        let (_, out) = post_form("/both", "a=1").await;
        assert!(out.starts_with("POST "), "{out}");
    }

    #[tokio::test]
    async fn other_values_leave_a_post() {
        for value in ["get", "post", "head", "options", "pacth", ""] {
            let (_, out) = post_form("/both", &format!("_method={value}")).await;
            assert!(out.starts_with("POST "), "{value}: {out}");
        }
    }

    #[tokio::test]
    async fn only_a_form_encoded_post_is_read() {
        // GET: the query string is not read.
        let (_, out) = send(Method::GET, "/posts/7?_method=delete", None, "").await;
        assert!(out.starts_with("GET "), "{out}");
        // PUT stays PUT whatever the body says.
        let (_, out) = send(Method::PUT, "/posts/7", Some(FORM), "_method=delete").await;
        assert!(out.starts_with("PUT "), "{out}");
        // JSON and multipart are left alone.
        let (status, _) = send(
            Method::POST,
            "/posts/7",
            Some("application/json"),
            r#"{"_method":"put"}"#,
        )
        .await;
        assert_eq!(status, 405);
        let multipart =
            "--x\r\nContent-Disposition: form-data; name=\"_method\"\r\n\r\nput\r\n--x--\r\n";
        let (status, _) = send(
            Method::POST,
            "/posts/7",
            Some("multipart/form-data; boundary=x"),
            multipart,
        )
        .await;
        assert_eq!(status, 405);
        // The query string of a POST is not read either.
        let (status, _) = post_form("/posts/7?_method=put", "a=1").await;
        assert_eq!(status, 405);
    }

    #[tokio::test]
    async fn a_path_exempt_from_csrf_keeps_its_method() {
        let (_, out) = post_form("/api/things/1", "_method=delete").await;
        assert!(out.starts_with("POST "), "{out}");
    }

    #[tokio::test]
    async fn the_field_works_on_a_path_with_an_sso_segment() {
        let (_, out) = post_form("/o/acme/p/sso/1", "_method=delete").await;
        assert!(out.starts_with("DELETE "), "{out}");
        // mod-auth's own SSO prefix stays exempt and keeps its method.
        let (_, out) = post_form("/auth/sso/1", "_method=delete").await;
        assert!(out.starts_with("POST "), "{out}");
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_refused() {
        let body = format!(
            "_method=put&big={}",
            "a".repeat(crate::csrf::FORM_FIELD_LIMIT)
        );
        let (status, _) = post_form("/posts/7", &body).await;
        assert_eq!(status, 413);
    }

    #[tokio::test]
    async fn the_outer_router_takes_more_routes_and_layers() {
        let app =
            app()
                .route("/extra", get(|| async { "extra" }))
                .layer(axum::middleware::from_fn(
                    |request: Request, next: Next| async move {
                        let mut response = next.run(request).await;
                        response
                            .headers_mut()
                            .insert("x-outer", "1".parse().unwrap());
                        response
                    },
                ));
        for (uri, expected) in [("/extra", "extra"), ("/posts/1", "GET ")] {
            let response = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.headers()["x-outer"], "1", "{uri}");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&body), expected, "{uri}");
        }
    }
}
