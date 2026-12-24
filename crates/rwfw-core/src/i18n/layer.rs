//! The layers that give each request its [`Locale`], in two phases.
//!
//! - **First phase** ([`first_phase`]), just outside the CSRF check: it runs the resolver's
//!   `from_request` (a cookie, a header), puts the [`Locale`] extension on the request and runs
//!   the rest of the request inside [`current`](super::current). The CSRF 403 and every layer
//!   inside see it. `/assets`, `/vendor` and `/health` skip it, and so does `/__rwfw`, but the
//!   routes of it that show text to the user ([`FRAMEWORK_ROUTES`]).
//! - **Second phase** ([`second_phase`]), just inside the shared props, which load the
//!   `CurrentUser`: it runs the resolver's `for_user` when there is a user, replaces the
//!   extension and the scope with what it chose, and puts the `locale` prop on the
//!   [`SharedProps`] from the extension. It is always there: the prop comes from it, with or
//!   without a hook.
//! - **The framework's routes** skip the shared props, so the second phase sees no user in
//!   them: the bell and the reactive actions load their user and call [`refine`] themselves.
//!
//! What a hook returns goes through [`locale_tag`]; a tag that is not one, or a locale no
//! catalog has, is `app.locale`. A hook that panics is `None`, with an `error!`.
//!
//! On the way out both set `Content-Language` on a `text/html` response that has none, and put a
//! clone of the [`Locale`] in the extensions of a response with a status of 400 or more, which
//! the error pages read.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::header::{CONTENT_LANGUAGE, CONTENT_TYPE};
use axum::http::{Extensions, HeaderMap, HeaderValue, request::Parts};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::FutureExt;

use super::locale::{ForUser, ForUserFn, FromRequestFn, scope};
use super::{Locale, locale_tag};
use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::view::shared::SharedProps;

/// What the first phase chose, canonical, for the second phase's `ForUser::chosen`.
#[derive(Clone)]
struct Chosen(Option<String>);

/// The framework's routes under `/__rwfw` that show text to the user, and so take a locale.
/// What is not listed here has none: a new route of the framework stays out until it is.
const FRAMEWORK_ROUTES: [&str; 3] = [
    "/__rwfw/notifications/",
    "/__rwfw/reactive/",
    "/__rwfw/storage/",
];

/// The paths the first phase leaves alone.
fn skipped(path: &str) -> bool {
    if path.starts_with("/__rwfw/") {
        return !FRAMEWORK_ROUTES
            .iter()
            .any(|prefix| path.starts_with(prefix));
    }
    path.starts_with("/assets/") || path.starts_with("/vendor/") || path == "/health"
}

/// What the first phase chose for this request, canonical: the `chosen` of [`refine`].
pub(crate) fn chosen(extensions: &Extensions) -> Option<String> {
    extensions
        .get::<Chosen>()
        .and_then(|chosen| chosen.0.clone())
}

/// The locale of a signed-in `user`: what the resolver's `for_user` chooses, or `current`.
/// Without that hook it is `current`, and nothing is cloned.
pub(crate) async fn refine(
    state: &AppState,
    user: &CurrentUser,
    headers: &HeaderMap,
    current: Locale,
    chosen: Option<String>,
) -> Locale {
    let Some(hook) = &state.i18n.resolver.for_user else {
        return current;
    };
    let input = ForUser {
        user: user.clone(),
        chosen,
        headers: headers.clone(),
        state: state.clone(),
    };
    match for_user(hook, input).await {
        Some(tag) => state.i18n.locale_for(locale_tag(&tag).as_deref()),
        None => current,
    }
}

fn from_request(hook: &FromRequestFn, parts: &Parts) -> Option<String> {
    match std::panic::catch_unwind(AssertUnwindSafe(|| hook(parts))) {
        Ok(tag) => tag,
        Err(_) => {
            tracing::error!(
                target: "rwfw::i18n",
                "the `from_request` hook of the locale panicked; this request has app.locale"
            );
            None
        }
    }
}

async fn for_user(hook: &ForUserFn, user: ForUser) -> Option<String> {
    let future = match std::panic::catch_unwind(AssertUnwindSafe(|| hook(user))) {
        Ok(future) => future,
        Err(_) => {
            tracing::error!(
                target: "rwfw::i18n",
                "the `for_user` hook of the locale panicked; this request keeps its locale"
            );
            return None;
        }
    };
    match AssertUnwindSafe(future).catch_unwind().await {
        Ok(tag) => tag,
        Err(_) => {
            tracing::error!(
                target: "rwfw::i18n",
                "the `for_user` hook of the locale panicked; this request keeps its locale"
            );
            None
        }
    }
}

/// What `from_request` chooses for `parts`, canonical, and the locale it gives.
fn first_choice(state: &AppState, parts: &Parts) -> (Option<String>, Locale) {
    let chosen = state
        .i18n
        .resolver
        .from_request
        .as_ref()
        .and_then(|hook| from_request(hook, parts))
        .and_then(|tag| locale_tag(&tag));
    let locale = state.i18n.locale_for(chosen.as_deref());
    (chosen, locale)
}

/// The request of a refusal made outside the first phase, in the extensions of its response: the
/// error page chooses its language with it ([`locale_of_refusal`]).
#[derive(Clone)]
pub(crate) struct RefusedRequest(pub(crate) Arc<Parts>);

/// The locale of an error answer: the one the layers left on it, or what `from_request` chooses
/// for a [`RefusedRequest`], or `app.locale`.
pub(crate) fn locale_of_refusal(state: &AppState, answer: &Extensions) -> Locale {
    if let Some(locale) = answer.get::<Locale>() {
        return locale.clone();
    }
    match answer.get::<RefusedRequest>() {
        Some(refused) => first_choice(state, &refused.0).1,
        None => state.default_locale(),
    }
}

/// `Content-Language` on an HTML response that has none, and the locale on an error, for the
/// error pages. What is already there stays, so the innermost to say it wins.
pub(crate) fn finish(response: &mut Response, locale: &Locale) {
    let html = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("text/html")
        });
    if html
        && !response.headers().contains_key(CONTENT_LANGUAGE)
        && let Ok(value) = HeaderValue::from_str(locale.tag())
    {
        response.headers_mut().insert(CONTENT_LANGUAGE, value);
    }
    if response.status().as_u16() >= 400 && response.extensions().get::<Locale>().is_none() {
        response.extensions_mut().insert(locale.clone());
    }
}

/// The first phase: see the module's documentation.
pub(crate) async fn first_phase(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if skipped(path) {
        return next.run(request).await;
    }
    // A served file is the user's, in whatever language it is.
    let is_file = path.starts_with(crate::storage::serve::ROUTE_PREFIX);
    let (mut parts, body) = request.into_parts();
    let (chosen, locale) = first_choice(&state, &parts);
    parts.extensions.insert(Chosen(chosen));
    parts.extensions.insert(locale.clone());
    let request = Request::from_parts(parts, body);
    let mut response = scope(locale.clone(), next.run(request)).await;
    if !is_file {
        finish(&mut response, &locale);
    }
    response
}

/// The locale of a router of another host (`RwfwApp::host`): `app.locale`, for the messages of
/// an `#[input]` and `t()`. The resolver does not run there, and the answers say no language:
/// what that host serves may be the users'.
pub(crate) async fn host_phase(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    scope(state.default_locale(), next.run(request)).await
}

/// The second phase: see the module's documentation.
pub(crate) async fn second_phase(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(mut locale) = request.extensions().get::<Locale>().cloned() else {
        return next.run(request).await;
    };
    if state.i18n.resolver.for_user.is_some()
        && let Some(user) = request.extensions().get::<CurrentUser>().cloned()
    {
        let first = chosen(request.extensions());
        let headers = request.headers().clone();
        locale = refine(&state, &user, &headers, locale, first).await;
        request.extensions_mut().insert(locale.clone());
    }
    if let Some(props) = request.extensions_mut().get_mut::<SharedProps>()
        && let Some(object) = props.0.as_object_mut()
    {
        object.insert(
            "locale".to_string(),
            serde_json::Value::String(locale.tag().to_string()),
        );
    }
    let mut response = scope(locale.clone(), next.run(request)).await;
    finish(&mut response, &locale);
    response
}

/// An app middleware that changes only the `locale` prop, and not the [`Locale`], leaves the
/// template and Rust speaking two languages: say so once for the process. Called where a view
/// is made from the request.
pub(crate) fn warn_if_prop_differs(extensions: &axum::http::Extensions) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if let Some((prop, locale)) = prop_differs(extensions)
        && !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        tracing::warn!(
            target: "rwfw::i18n",
            prop,
            locale,
            "the `locale` prop differs from the request's Locale: a middleware changed only the \
             prop, and `t()` in Rust still speaks the Locale. Choose the locale with \
             RwfwApp::locale (docs/I18N.md)"
        );
    }
}

/// The prop and the locale tag, when they differ.
fn prop_differs(extensions: &axum::http::Extensions) -> Option<(String, String)> {
    let locale = extensions.get::<Locale>()?;
    let prop = extensions.get::<SharedProps>()?.0.get("locale")?.as_str()?;
    (prop != locale.tag()).then(|| (prop.to_string(), locale.tag().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[test]
    fn a_prop_that_differs_from_the_locale_is_noticed() {
        use crate::view::shared::SharedProps;
        let mut extensions = axum::http::Extensions::new();
        assert_eq!(prop_differs(&extensions), None);
        extensions.insert(Locale::fixed("pt-BR"));
        extensions.insert(SharedProps(serde_json::json!({ "locale": "en" })));
        assert_eq!(
            prop_differs(&extensions),
            Some(("en".to_string(), "pt-BR".to_string()))
        );
        extensions.insert(SharedProps(serde_json::json!({ "locale": "pt-BR" })));
        assert_eq!(prop_differs(&extensions), None);
        warn_if_prop_differs(&extensions);
    }

    #[test]
    fn the_static_and_internal_paths_are_skipped() {
        for path in [
            "/assets/app.css",
            "/vendor/x.js",
            "/__rwfw/mail",
            "/__rwfw/assets/bell.js",
            "/__rwfw/livereload",
            "/__rwfw/stream",
            "/__rwfw/a_route_to_come",
            "/health",
        ] {
            assert!(skipped(path), "{path}");
        }
        for path in [
            "/__rwfw/notifications/bell",
            "/__rwfw/reactive/actions",
            "/__rwfw/storage/media/a/b.png",
            "/",
            "/assets",
            "/healthz",
            "/blog/assets/x",
        ] {
            assert!(!skipped(path), "{path}");
        }
    }

    fn html(status: StatusCode, content_type: &str) -> Response {
        let mut response = Response::new(axum::body::Body::empty());
        *response.status_mut() = status;
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_str(content_type).unwrap());
        response
    }

    #[test]
    fn an_html_response_gets_its_language() {
        let locale = Locale::fixed("pt-BR");
        let mut response = html(StatusCode::OK, "text/html; charset=utf-8");
        finish(&mut response, &locale);
        assert_eq!(response.headers()[CONTENT_LANGUAGE], "pt-BR");
        assert!(response.extensions().get::<Locale>().is_none());

        let mut json = html(StatusCode::OK, "application/json");
        finish(&mut json, &locale);
        assert!(json.headers().get(CONTENT_LANGUAGE).is_none());
    }

    #[test]
    fn a_language_the_response_has_is_kept() {
        let mut response = html(StatusCode::OK, "text/html");
        response
            .headers_mut()
            .insert(CONTENT_LANGUAGE, HeaderValue::from_static("fr"));
        finish(&mut response, &Locale::fixed("pt-BR"));
        assert_eq!(response.headers()[CONTENT_LANGUAGE], "fr");
    }

    #[test]
    fn an_error_carries_the_locale_for_the_error_pages() {
        let mut response = html(StatusCode::FORBIDDEN, "text/plain");
        finish(&mut response, &Locale::fixed("pt-BR"));
        assert_eq!(
            response.extensions().get::<Locale>().unwrap().tag(),
            "pt-BR"
        );
        // The first to say it wins: the second phase's is the refined one.
        finish(&mut response, &Locale::fixed("en"));
        assert_eq!(
            response.extensions().get::<Locale>().unwrap().tag(),
            "pt-BR"
        );
    }
}
