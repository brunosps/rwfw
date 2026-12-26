//! `verify_authorized`: a route that answered without checking.
//!
//! `.verify_authorized()` on a `Router<AppState>` covers the routes added before it. The layer
//! puts a [`Marker`] in the request's extensions; every check of the request's
//! [`Authz`](super::Authz) sets it (`find`, `require`, `require_id`, `can`, `filter`, `skip`, and
//! the `#[input]` with `anyone`, `can("x")` or `can_on`). After the handler, an answer that
//! checked nothing is a route that forgot: a 500 that names it in the test harness, an `error!` of
//! target `rwfw::authz` elsewhere, and with `authz.verify: enforce` also a 500 like any other,
//! which does not name it.
//!
//! Not a forgetting: an answer of status 400 or above, or with [`Refused`] (the `AppError` 4xx,
//! the login redirect, the pending user's refusal), a 101 or a 304, a HEAD or an OPTIONS, the
//! answer of a live validation (`docs/FRONTEND.md`), which comes before the handler, and the
//! framework's own routes (`/__rwfw`, `/assets`, `/vendor`, `/health`).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};

use crate::app::AppState;
use crate::config::AppConfig;
use crate::error::ErrorInfo;

/// The routes the log names, at most: a route past it is still checked, but not logged again.
const MAX_ROUTES_LOGGED: usize = 1000;

/// The framework's own routes, which answer without authorizing anything.
const EXEMPT: [&str; 4] = ["/__rwfw", "/assets", "/vendor", "/health"];

/// Request extension the layer of `verify_authorized` puts: every check of the request's
/// [`Authz`](super::Authz) sets it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Marker(pub(crate) std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Marker {
    pub(crate) fn mark(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn is_marked(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Response extension of an answer that refused (an `AppError` 4xx, the login redirect, the
/// pending user's refusal): not a route that forgot to check.
#[derive(Clone, Copy, Debug)]
pub struct Refused;

/// How the layer answers a route that forgot, a request extension that `RwfwApp::build` puts
/// (the module's router has no state to read the config from).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VerifyMode {
    /// The test harness: the answer becomes a 500.
    pub(crate) test: bool,
    /// `authz.verify: enforce`: the answer becomes a 500 in production too.
    pub(crate) enforce: bool,
}

impl VerifyMode {
    pub(crate) fn of(config: &AppConfig) -> Self {
        Self {
            test: config.is_test_harness(),
            enforce: config.authz_verify_enforced(),
        }
    }
}

/// `.verify_authorized()` on a group of routes: it covers the routes added before it.
pub trait VerifyAuthorized {
    fn verify_authorized(self) -> Self;
}

impl VerifyAuthorized for Router<AppState> {
    fn verify_authorized(self) -> Self {
        verify(self)
    }
}

/// The layer, for a router of any state: it reads nothing from the state.
fn verify<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router.layer(from_fn_with_state(
        Arc::new(Logged::default()),
        verify_middleware,
    ))
}

/// The routes already named in the log, so a route that forgets on every request is one line.
#[derive(Default)]
pub(crate) struct Logged(Mutex<HashSet<String>>);

impl Logged {
    /// Whether `route` was not logged yet (and there is room for it).
    pub(crate) fn first(&self, route: &str) -> bool {
        let mut seen = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        seen.len() < MAX_ROUTES_LOGGED && seen.insert(route.to_string())
    }

    /// Whether to log a forgotten check of `route`. Outside the tests, which name it in the
    /// answer: every time when it is a 500, which does not say why, else once per route.
    fn wants(&self, mode: VerifyMode, route: &str) -> bool {
        !mode.test && (mode.enforce || self.first(route))
    }
}

async fn verify_middleware(
    State(logged): State<Arc<Logged>>,
    mut request: Request,
    next: Next,
) -> Response {
    // A group inside a group shares the marker: a check marks both.
    let marker = request
        .extensions()
        .get::<Marker>()
        .cloned()
        .unwrap_or_default();
    request.extensions_mut().insert(marker.clone());
    let mode = request
        .extensions()
        .get::<VerifyMode>()
        .copied()
        .unwrap_or_default();
    let method = request.method().clone();
    let route = route_of(&request);

    let response = next.run(request).await;
    if marker.is_marked() || !forgot(&method, &route, &response) {
        return response;
    }
    if logged.wants(mode, &format!("{method} {route}")) {
        tracing::error!(
            target: "rwfw::authz",
            %method,
            route = %route,
            "the route answered without authorizing (verify_authorized): check with \
             `authz.find`, `authz.require`, `authz.filter` or `#[input(authorize = can_on(..))]`, \
             or say why it needs none with `authz.skip(\"reason\")`"
        );
    }
    if mode.test || mode.enforce {
        let text = format!("{method} {route} answered without authorizing (verify_authorized)");
        return broken(mode, &text);
    }
    response
}

/// The route of `request` as declared, or its path where none matched.
pub(crate) fn route_of(request: &Request) -> String {
    request
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| matched.as_str().to_string())
        .unwrap_or_else(|| request.uri().path().to_string())
}

/// The 500 of a mistake in the app's code. Only the tests read `text` in it: elsewhere it is in the
/// log, and a browser gets the error page.
pub(crate) fn broken(mode: VerifyMode, text: &str) -> Response {
    let status = StatusCode::INTERNAL_SERVER_ERROR;
    if mode.test {
        return (status, format!("rwfw: {text}")).into_response();
    }
    let body = serde_json::json!({ "error": "Internal server error", "code": "internal" });
    ErrorInfo::framework(status, "internal").mark((status, axum::Json(body)).into_response())
}

/// Whether `response` to `method` `route` is an answer that should have checked something.
pub(crate) fn forgot(method: &Method, route: &str, response: &Response) -> bool {
    if method == Method::HEAD || method == Method::OPTIONS {
        return false;
    }
    let status = response.status();
    if status.as_u16() >= 400
        || status == StatusCode::SWITCHING_PROTOCOLS
        || status == StatusCode::NOT_MODIFIED
    {
        return false;
    }
    if response.extensions().get::<Refused>().is_some() {
        return false;
    }
    // Live validation answers before the handler runs, so the check in it did not run either.
    if response
        .headers()
        .contains_key(crate::precognition::PRECOGNITION)
    {
        return false;
    }
    !EXEMPT.iter().any(|exempt| {
        route == *exempt
            || route
                .strip_prefix(exempt)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AppError;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::routing::{get, post};
    use tower::ServiceExt;

    fn response(status: u16) -> Response {
        Response::builder()
            .status(status)
            .body(Body::empty())
            .unwrap()
    }

    #[test]
    fn an_answer_without_a_check_is_a_forgetting() {
        assert!(forgot(&Method::GET, "/projects", &response(200)));
        assert!(forgot(&Method::POST, "/projects", &response(303)));
        assert!(forgot(&Method::DELETE, "/projects/{id}", &response(204)));
    }

    #[test]
    fn a_refusal_is_not() {
        for status in [400, 401, 403, 404, 409, 422, 429, 500, 503] {
            assert!(!forgot(&Method::GET, "/p", &response(status)), "{status}");
        }
        let mut redirect = response(303);
        redirect.extensions_mut().insert(Refused);
        assert!(!forgot(&Method::GET, "/p", &redirect));
    }

    #[test]
    fn a_live_validation_is_not() {
        let mut valid = response(204);
        valid
            .headers_mut()
            .insert(crate::precognition::PRECOGNITION, "true".parse().unwrap());
        assert!(!forgot(&Method::POST, "/p", &valid));
    }

    #[test]
    fn an_upgrade_a_not_modified_head_and_options_are_not() {
        assert!(!forgot(&Method::GET, "/p", &response(101)));
        assert!(!forgot(&Method::GET, "/p", &response(304)));
        assert!(!forgot(&Method::HEAD, "/p", &response(200)));
        assert!(!forgot(&Method::OPTIONS, "/p", &response(204)));
    }

    #[test]
    fn the_frameworks_own_routes_are_not() {
        for route in [
            "/__rwfw/livereload",
            "/assets/{*path}",
            "/vendor/x.js",
            "/health",
            "/health/ready",
        ] {
            assert!(!forgot(&Method::GET, route, &response(200)), "{route}");
        }
        // Only whole segments.
        for route in ["/healthy", "/assetsx/a", "/vendors", "/__rwfwx"] {
            assert!(forgot(&Method::GET, route, &response(200)), "{route}");
        }
    }

    #[test]
    fn the_log_names_a_route_once_and_stops_at_a_thousand() {
        let logged = Logged::default();
        assert!(logged.first("GET /a"));
        assert!(!logged.first("GET /a"));
        for n in 1..MAX_ROUTES_LOGGED {
            assert!(logged.first(&format!("GET /r{n}")), "{n}");
        }
        assert!(!logged.first("GET /one-too-many"));
    }

    #[test]
    fn the_mode_reads_the_harness_and_the_config() {
        let config = AppConfig::for_test("sqlite::memory:").unwrap();
        assert_eq!(
            VerifyMode::of(&config),
            VerifyMode {
                test: true,
                enforce: false
            }
        );
        let enforced = config.with_override("authz.verify", "enforce").unwrap();
        assert!(VerifyMode::of(&enforced).enforce);
    }

    /// The layer on a router of plain handlers: a handler that checks marks through the
    /// extension the way `Authz::mark` does.
    fn router(mode: VerifyMode) -> Router {
        async fn checks(request: Request) -> &'static str {
            request.extensions().get::<Marker>().unwrap().mark();
            "checked"
        }
        async fn forgets() -> &'static str {
            "forgot"
        }
        async fn refuses() -> Response {
            let mut response = response(303);
            response.extensions_mut().insert(Refused);
            response
        }
        verify(
            Router::new()
                .route("/checks", get(checks))
                .route("/forgets", get(forgets).post(forgets))
                .route("/refuses", get(refuses))
                .route("/health", get(forgets)),
        )
        .layer(axum::Extension(mode))
    }

    async fn call(app: &Router, method: Method, path: &str) -> (StatusCode, String) {
        let response = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn the_harness_turns_a_route_that_forgets_into_a_500_that_names_it() {
        let app = router(VerifyMode {
            test: true,
            enforce: false,
        });
        let (status, body) = call(&app, Method::GET, "/forgets").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            body,
            "rwfw: GET /forgets answered without authorizing (verify_authorized)"
        );
        let (status, body) = call(&app, Method::POST, "/forgets").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.starts_with("rwfw: POST /forgets"), "{body}");
    }

    #[tokio::test]
    async fn a_check_a_refusal_head_and_the_health_route_pass() {
        let app = router(VerifyMode {
            test: true,
            enforce: false,
        });
        assert_eq!(call(&app, Method::GET, "/checks").await.0, StatusCode::OK);
        assert_eq!(
            call(&app, Method::GET, "/refuses").await.0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(call(&app, Method::GET, "/health").await.0, StatusCode::OK);
        assert_eq!(call(&app, Method::HEAD, "/forgets").await.0, StatusCode::OK);
        assert_eq!(
            call(&app, Method::GET, "/missing").await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn a_500_is_logged_every_time_and_the_rest_once() {
        let mode = |test, enforce| VerifyMode { test, enforce };
        let logged = Logged::default();
        assert!(logged.wants(mode(false, false), "GET /a"));
        assert!(!logged.wants(mode(false, false), "GET /a"));
        assert!(logged.wants(mode(false, true), "GET /a"));
        assert!(logged.wants(mode(false, true), "GET /a"));
        assert!(!logged.wants(mode(true, true), "GET /b"));
    }

    #[tokio::test]
    async fn production_logs_and_answers_unless_it_enforces() {
        let lenient = router(VerifyMode::default());
        let (status, body) = call(&lenient, Method::GET, "/forgets").await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "forgot"));

        let strict = router(VerifyMode {
            test: false,
            enforce: true,
        });
        let (status, body) = call(&strict, Method::GET, "/forgets").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        // The body of an internal error, without the route.
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            AppError::Internal(anyhow::anyhow!("x")).parts().1
        );
    }

    #[tokio::test]
    async fn the_500_of_enforce_may_become_a_page_and_the_one_of_the_harness_may_not() {
        for (test, code) in [(false, Some("internal")), (true, None)] {
            let app = router(VerifyMode {
                test,
                enforce: true,
            });
            let request = HttpRequest::get("/forgets").body(Body::empty()).unwrap();
            let response = app.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let info = response.extensions().get::<ErrorInfo>();
            assert_eq!(info.map(|info| &*info.code), code, "test: {test}");
        }
    }

    #[tokio::test]
    async fn a_group_inside_a_group_shares_the_marker() {
        let inner = verify(Router::new().route(
            "/deep",
            post(|request: Request| async move {
                request.extensions().get::<Marker>().unwrap().mark();
                "ok"
            }),
        ));
        let app = verify(Router::new().merge(inner)).layer(axum::Extension(VerifyMode {
            test: true,
            enforce: false,
        }));
        assert_eq!(call(&app, Method::POST, "/deep").await.0, StatusCode::OK);
    }
}
