//! Navigation policy middlewares: [`no_prefetch`] for routes a hover must not
//! run, and [`sensitive`] for pages that must not stay in the browser.
//!
//! Both are plain `axum::middleware::from_fn` functions, applied to a route or
//! to a module's router:
//!
//! ```ignore
//! routing::get(get).layer(axum::middleware::from_fn(rwfw_core::view::no_prefetch))
//! Router::new().route(..).layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
//! ```

use axum::extract::Request;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Header Turbo sends with a link prefetch (`X-Sec-Purpose: prefetch`).
pub const X_SEC_PURPOSE: HeaderName = HeaderName::from_static("x-sec-purpose");

/// Header the browser sends with its own prefetch or prerender
/// (`Sec-Purpose: prefetch`, `Sec-Purpose: prefetch;prerender`).
pub const SEC_PURPOSE: HeaderName = HeaderName::from_static("sec-purpose");

/// Request extension set by [`sensitive`]. The [`View`](super::View) passes
/// `sensitive: true` to the template when the request carries it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sensitive;

/// Whether the request is a prefetch: Turbo's `X-Sec-Purpose: prefetch` or the
/// browser's `Sec-Purpose: prefetch` (with or without parameters).
pub fn is_prefetch(headers: &HeaderMap) -> bool {
    [X_SEC_PURPOSE, SEC_PURPOSE].iter().any(|name| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|item| {
                item.split(';')
                    .next()
                    .is_some_and(|token| token.trim().eq_ignore_ascii_case("prefetch"))
            })
    })
}

/// Middleware for a GET route that is expensive or has a side effect: a
/// prefetch gets `204 No Content` with `Cache-Control: no-store`, and the
/// handler does not run.
///
/// Turbo prefetches a link after the pointer rests on it for 100 ms. On the
/// click it takes this answer, finds no HTML and reloads the URL, so the real
/// request arrives without the prefetch header and the page opens by a normal
/// navigation.
pub async fn no_prefetch(request: Request, next: Next) -> Response {
    if is_prefetch(request.headers()) {
        return (
            StatusCode::NO_CONTENT,
            [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        )
            .into_response();
    }
    next.run(request).await
}

/// Middleware for a route or module whose pages must not stay in the browser
/// after logout:
///
/// - every response (HTML, redirect, JSON) gets `Cache-Control: no-store`;
/// - the request is marked with [`Sensitive`], and the layout then emits
///   `<meta name="turbo-cache-control" content="no-cache">`, so Turbo keeps no
///   snapshot of the page to show as a preview.
pub async fn sensitive(mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(Sensitive);
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::header::LOCATION;
    use axum::response::Redirect;
    use axum::routing::get;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn prefetch_headers_are_recognised() {
        for pairs in [
            &[("x-sec-purpose", "prefetch")][..],
            &[("sec-purpose", "prefetch")],
            &[("sec-purpose", "prefetch;prerender")],
            &[("sec-purpose", " Prefetch ; anonymous-client-ip")],
            &[("sec-purpose", "other, prefetch")],
        ] {
            assert!(is_prefetch(&headers(pairs)), "{pairs:?}");
        }
        for pairs in [
            &[][..],
            &[("sec-purpose", "prerender")],
            &[("x-sec-purpose", "prefetching")],
            &[("purpose", "prefetch")],
        ] {
            assert!(!is_prefetch(&headers(pairs)), "{pairs:?}");
        }
    }

    fn counting_router(runs: Arc<AtomicUsize>) -> Router {
        Router::new().route(
            "/report",
            get(move || {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    "report"
                }
            })
            .layer(axum::middleware::from_fn(no_prefetch)),
        )
    }

    async fn send(router: &Router, request: axum::http::Request<Body>) -> Response {
        router.clone().oneshot(request).await.unwrap()
    }

    #[tokio::test]
    async fn no_prefetch_answers_a_prefetch_without_running_the_handler() {
        let runs = Arc::new(AtomicUsize::new(0));
        let router = counting_router(runs.clone());
        for header in ["x-sec-purpose", "sec-purpose"] {
            let request = axum::http::Request::get("/report")
                .header(header, "prefetch")
                .body(Body::empty())
                .unwrap();
            let response = send(&router, request).await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT, "{header}");
            assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
            assert!(response.headers().get("content-type").is_none());
        }
        assert_eq!(runs.load(Ordering::SeqCst), 0);

        let response = send(
            &router,
            axum::http::Request::get("/report")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(CACHE_CONTROL).is_none());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn sensitive_marks_the_request_and_forbids_storing_any_response() {
        let router = Router::new()
            .route(
                "/page",
                get(|request: Request| async move {
                    if request.extensions().get::<Sensitive>().is_some() {
                        "marked"
                    } else {
                        "unmarked"
                    }
                }),
            )
            .route("/go", get(|| async { Redirect::to("/page") }))
            .route(
                "/data",
                get(|| async { axum::Json(serde_json::json!({ "ok": true })) }),
            )
            .layer(axum::middleware::from_fn(sensitive));

        let page = send(
            &router,
            axum::http::Request::get("/page")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(page.headers()[CACHE_CONTROL], "no-store");
        let body = axum::body::to_bytes(page.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"marked");

        let redirect = send(
            &router,
            axum::http::Request::get("/go").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(redirect.status(), StatusCode::SEE_OTHER);
        assert_eq!(redirect.headers()[LOCATION], "/page");
        assert_eq!(redirect.headers()[CACHE_CONTROL], "no-store");

        let json = send(
            &router,
            axum::http::Request::get("/data")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(json.status(), StatusCode::OK);
        assert_eq!(json.headers()[CACHE_CONTROL], "no-store");
    }
}

// The whole chain on a real app: middleware, `View` extractor, template.
#[cfg(all(test, feature = "sqlite"))]
mod app_tests {
    use crate::app::{AppState, RwfwApp};
    use crate::config::AppConfig;
    use crate::module::Module;
    use crate::view::View;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use axum::http::header::CACHE_CONTROL;
    use axum::response::Response;
    use tower::ServiceExt;

    struct Probe {
        web_root: std::path::PathBuf,
    }

    async fn page(v: View) -> Response {
        v.render("probe/page", serde_json::json!({ "sensitive": false }))
    }

    #[async_trait::async_trait]
    impl Module for Probe {
        fn name(&self) -> &str {
            "probe"
        }
        fn routes(&self) -> Router<AppState> {
            Router::new()
                .route(
                    "/private",
                    axum::routing::get(page).layer(axum::middleware::from_fn(super::sensitive)),
                )
                .route("/public", axum::routing::get(page))
        }
        fn web_root(&self) -> Option<std::path::PathBuf> {
            Some(self.web_root.clone())
        }
    }

    #[tokio::test]
    async fn a_sensitive_route_reaches_the_template() {
        let web_root =
            std::env::temp_dir().join(format!("rwfw_sensitive_probe_{}", std::process::id()));
        std::fs::create_dir_all(web_root.join("templates")).unwrap();
        std::fs::write(
            web_root.join("templates/page.html.j2"),
            "{% if sensitive %}no-cache{% else %}cache{% endif %}",
        )
        .unwrap();
        let config = AppConfig::for_test("sqlite::memory:").unwrap();
        let router = RwfwApp::new(config)
            .module(Box::new(Probe { web_root }))
            .build()
            .await
            .unwrap();

        for (path, body, cache_control) in [
            ("/probe/private", "no-cache", Some("no-store")),
            ("/probe/public", "cache", None),
        ] {
            let response = router
                .clone()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), 200, "{path}");
            assert_eq!(
                response
                    .headers()
                    .get(CACHE_CONTROL)
                    .map(|value| value.to_str().unwrap()),
                cache_control,
                "{path}"
            );
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(std::str::from_utf8(&bytes).unwrap(), body, "{path}");
        }
    }
}
