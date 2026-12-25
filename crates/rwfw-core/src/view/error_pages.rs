//! The error pages (R38, `docs/I18N.md`): an error answer for a browser becomes an HTML page.
//!
//! [`layer`] wraps the app's router in `App::assembled()`, inside the host split, so what
//! `map_router` adds stays inside it and keeps receiving the JSON and the text of before. Of the
//! answers it sees, two kinds become a page:
//! - one with [`ErrorInfo`], which `AppError`, the CSRF check, the body limits,
//!   `authz.verify: enforce`, `require_permission` and the 415 of `#[input]` put on it;
//! - a 404 or a 405 the router made itself: no body and no `Content-Type`.
//!
//! An answer that is already `text/html` is never changed. The page comes from the app's
//! `errors/<status>.html.j2`, its `errors/default.html.j2`, or the framework's
//! `rwfw/errors/default.html.j2`, and it never goes back to the router: when it does not render, a
//! fixed page takes its place.

use std::sync::Arc;

use axum::body::{Body, HttpBody as _};
use axum::extract::{Request, State};
use axum::http::header::{
    ACCEPT, ACCEPT_RANGES, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LENGTH,
    CONTENT_RANGE, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, HOST, LAST_MODIFIED, REFERER,
    RETRY_AFTER, TRANSFER_ENCODING, VARY,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::Response;

use super::extractor::{RWFW_BLOCK, RWFW_REFRESH, TURBO_FRAME};
use super::shared::ErrorShared;
use crate::app::AppState;
use crate::assets::importmap::{RequestImportMap, add_csp};
use crate::config::SecurityConfig;
use crate::error::ErrorInfo;
use crate::i18n::Locale;

/// What the layer needs, built once with the app.
pub(crate) struct ErrorPages {
    state: AppState,
    /// The CSP that takes the import map's hash, when the config has one that can.
    hashed_csp: Option<String>,
    /// The configured CSP as it is, for a page whose render did not call `importmap()`.
    plain_csp: Option<HeaderValue>,
    /// A template calls `importmap()`: every page gets the hash.
    uses_import_map: bool,
}

impl ErrorPages {
    pub(crate) fn new(
        state: &AppState,
        security: &SecurityConfig,
        uses_import_map: bool,
    ) -> Arc<Self> {
        let csp = security
            .content_security_policy
            .as_ref()
            .filter(|_| security.headers_enabled);
        let plain_csp = csp.and_then(|csp| HeaderValue::from_str(csp).ok());
        let hashed_csp = csp
            .filter(|csp| {
                HeaderValue::from_str(csp).is_ok()
                    && crate::assets::csp_with_source(csp, "'sha256-'").is_some()
            })
            .cloned();
        Arc::new(Self {
            state: state.clone(),
            hashed_csp,
            plain_csp,
            uses_import_map,
        })
    }
}

/// The request, as far as the page needs it.
struct Asked {
    head: bool,
    /// Only a GET or a HEAD that failed by its own URL loses its `back`.
    reads: bool,
    path_and_query: String,
    host: Option<String>,
    referer: Option<String>,
}

impl Asked {
    /// `None` when the request does not get a page: JSON, a fragment, a precognition or an
    /// asset.
    fn of(request: &Request) -> Option<Self> {
        let path = request.uri().path();
        let headers = request.headers();
        if !wants_page(path, headers) {
            return None;
        }
        let text = |name: axum::http::HeaderName| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        Some(Self {
            head: request.method() == Method::HEAD,
            reads: matches!(*request.method(), Method::GET | Method::HEAD),
            path_and_query: request
                .uri()
                .path_and_query()
                .map_or_else(|| path.to_string(), |path| path.as_str().to_string()),
            host: text(HOST),
            referer: text(REFERER),
        })
    }

    /// The `Referer`, when it is a page of this same site and, for a GET or a HEAD, not the URL
    /// that has just failed: a button back to it would only fail again.
    fn back(&self) -> Option<String> {
        let back = same_site_path(self.referer.as_deref()?, self.host.as_deref()?)?;
        (!(self.reads && back == self.path_and_query)).then_some(back)
    }
}

/// Whether no request for `path` gets a page.
fn is_skipped(path: &str) -> bool {
    ["/assets", "/vendor", "/__rwfw", "/health"]
        .iter()
        .any(|prefix| {
            path == *prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
}

/// Whether a request for `path` with `headers` gets an HTML page when it fails. The headers it
/// reads are the ones of [`vary_if_stored`].
fn wants_page(path: &str, headers: &HeaderMap) -> bool {
    let html = headers
        .get(ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.to_ascii_lowercase().contains("text/html"));
    !is_skipped(path)
        && html
        && !crate::flash::wants_json(path, headers)
        && !headers.contains_key(TURBO_FRAME)
        && !headers.contains_key(RWFW_REFRESH)
        && !headers.contains_key(RWFW_BLOCK)
        && !crate::precognition::is_precognitive(headers)
}

/// `referer`'s path and query when it names the host the request came to.
fn same_site_path(referer: &str, host: &str) -> Option<String> {
    let uri: Uri = referer.parse().ok()?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return None;
    }
    if !uri.authority()?.as_str().eq_ignore_ascii_case(host) {
        return None;
    }
    crate::flash::local_path(uri.path_and_query().map_or("/", |path| path.as_str()))
}

/// Middleware: the error answer of a browser becomes a page (see the module).
pub(crate) async fn layer(
    State(pages): State<Arc<ErrorPages>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(asked) = Asked::of(&request) else {
        let skipped = is_skipped(request.uri().path());
        let mut response = next.run(request).await;
        // What another request for this URL gets as a page.
        let error = response.extensions().get::<ErrorInfo>().is_some() || is_router_miss(&response);
        if error && !skipped {
            vary_if_stored(response.headers_mut());
        }
        return response;
    };
    let response = next.run(request).await;
    pages.answer(&asked, response)
}

impl ErrorPages {
    fn answer(&self, asked: &Asked, mut response: Response) -> Response {
        let status = response.status();
        if !(status.is_client_error() || status.is_server_error()) {
            return response;
        }
        // Taken whatever happens next: nothing past this layer reads them.
        let info = response.extensions_mut().remove::<ErrorInfo>();
        let shared = response.extensions_mut().remove::<ErrorShared>();
        if is_html(response.headers()) {
            return response;
        }
        let info = match info {
            Some(info) => info,
            None if is_router_miss(&response) => {
                ErrorInfo::framework(status, crate::i18n::status_code(status.as_u16()))
            }
            None => return response,
        };

        let locale = crate::i18n::locale_of_refusal(&self.state, response.extensions());
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .or_else(|| {
                info.retry_after
                    .map(|wait| crate::limits::ceil_secs(wait).max(1))
            });

        let (title, text) = crate::i18n::error_text(&locale, &info.code, status.as_u16());
        let (back_label, home_label) = labels(&locale);
        let mut context = serde_json::json!({
            "status": status.as_u16(),
            "code": info.code,
            "locale": locale.tag(),
            "app_title": self.state.config.app_title(),
            "retry_after": retry_after,
            "title": title,
            "text": text,
            "back": asked.back(),
            "back_label": back_label,
            "home_label": home_label,
        });
        if let Some(message) = info.message {
            context["message"] = message.into();
        }
        if let Some(details) = info.details {
            context["details"] = details;
        }
        if let Some(ErrorShared(shared)) = shared
            && let Some(auth) = shared.get("auth")
        {
            context["auth"] = auth.clone();
        }
        let signed_in = context.get("auth").is_some_and(|auth| !auth.is_null());

        let map = RequestImportMap::default();
        let name = self.template_for(status);
        let rendered = map.during(|| {
            self.state
                .view
                .render_to_string(&name, minijinja::Value::from_serialize(&context))
        });
        let html = rendered.unwrap_or_else(|error| {
            tracing::error!(
                target: "rwfw::view",
                template = %name,
                status = status.as_u16(),
                error = %super::describe_error(&error, false),
                "the error page did not render; answering the fixed page"
            );
            fixed_page(status, locale.tag())
        });

        let (mut parts, _) = response.into_parts();
        for name in [
            CONTENT_TYPE,
            CONTENT_LENGTH,
            CONTENT_ENCODING,
            CONTENT_RANGE,
            CONTENT_SECURITY_POLICY,
            ACCEPT_RANGES,
            ETAG,
            LAST_MODIFIED,
            TRANSFER_ENCODING,
        ] {
            parts.headers.remove(name);
        }
        parts.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        // The page renders outside the locale layer, so it says its own language.
        if let Ok(value) = HeaderValue::from_str(locale.tag()) {
            parts.headers.insert(CONTENT_LANGUAGE, value);
        }
        // The page may show who is signed in, and a shared cache keeps a 404 by default, so it is
        // told not to. The app's own header stays on the page of nobody.
        if signed_in || !parts.headers.contains_key(CACHE_CONTROL) {
            parts
                .headers
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        vary_if_stored(&mut parts.headers);
        // A HEAD has the length of the page and no body. This layer is outside the routes, where
        // axum does that.
        let body = if asked.head {
            parts
                .headers
                .insert(CONTENT_LENGTH, HeaderValue::from(html.len()));
            Body::empty()
        } else {
            Body::from(html)
        };
        let mut page = Response::from_parts(parts, body);
        // The page renders outside the CSP layer of the app, so it asks for the same header: the
        // policy with the import map's hash, or as the config has it.
        if let Some(csp) = &self.hashed_csp {
            add_csp(
                &mut page,
                &map,
                &self.state.assets,
                csp,
                self.uses_import_map,
            );
        }
        if !page.headers().contains_key(CONTENT_SECURITY_POLICY)
            && let Some(csp) = &self.plain_csp
        {
            page.headers_mut()
                .insert(CONTENT_SECURITY_POLICY, csp.clone());
        }
        page
    }

    /// The app's `errors/<status>`, its `errors/default`, then the framework's.
    fn template_for(&self, status: StatusCode) -> String {
        let by_status = format!("errors/{}", status.as_u16());
        if self
            .state
            .view
            .has_template(&format!("{by_status}.html.j2"))
        {
            return by_status;
        }
        if self.state.view.has_template("errors/default.html.j2") {
            return "errors/default".to_string();
        }
        "rwfw/errors/default".to_string()
    }
}

/// The same URL answers a page, JSON or nothing by the headers [`wants_page`] reads, so an error
/// a cache may keep names them. Without a `Cache-Control` a cache keeps a 404 too.
fn vary_if_stored(headers: &mut HeaderMap) {
    let stored = headers
        .get(CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
        .is_none_or(|value| !value.contains("no-store"));
    if stored {
        headers.append(
            VARY,
            HeaderValue::from_static("Accept, Turbo-Frame, X-Rwfw-Refresh, X-Rwfw-Block"),
        );
    }
}

fn is_html(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .trim_start()
                .get(..9)
                .is_some_and(|start| start.eq_ignore_ascii_case("text/html"))
        })
}

/// The 404 or 405 the router answers by itself: no body and no `Content-Type`. Nothing is read
/// from the body.
fn is_router_miss(response: &Response) -> bool {
    matches!(
        response.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) && !response.headers().contains_key(CONTENT_TYPE)
        && response.body().size_hint().exact() == Some(0)
}

/// The labels of the page's links: "Go back" and "Home".
fn labels(locale: &Locale) -> (String, String) {
    (
        locale.t(crate::i18n::key!("rwfw.errors.back")),
        locale.t(crate::i18n::key!("rwfw.errors.home")),
    )
}

/// The page of last resort, for a template that did not render: only the status, no template and
/// nothing from the request.
fn fixed_page(status: StatusCode, lang: &str) -> String {
    let reason = status.canonical_reason().unwrap_or("Error");
    format!(
        "<!DOCTYPE html>\n<html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{code} {reason}</title></head>\
         <body><h1>{code}</h1><p>{reason}</p><p><a href=\"/\">/</a></p></body></html>\n",
        code = status.as_u16()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn a_browser_gets_the_page_and_the_rest_does_not() {
        let html = headers(&[("accept", "text/html,application/xhtml+xml,*/*;q=0.8")]);
        assert!(wants_page("/projects", &html));
        // The Turbo form names the stream first and HTML second.
        let turbo = headers(&[("accept", "text/vnd.turbo-stream.html, text/html")]);
        assert!(wants_page("/projects", &turbo));
        for (path, other) in [
            ("/api/projects", html.clone()),
            ("/assets/app.css", html.clone()),
            ("/assets", html.clone()),
            ("/vendor/turbo.js", html.clone()),
            ("/__rwfw/mail", html.clone()),
            ("/health", html.clone()),
            ("/projects", headers(&[("accept", "application/json")])),
            ("/projects", headers(&[("accept", "*/*")])),
            ("/projects", headers(&[])),
            (
                "/projects",
                headers(&[("accept", "text/html"), ("turbo-frame", "x")]),
            ),
            (
                "/projects",
                headers(&[("accept", "text/html"), ("x-rwfw-refresh", "1")]),
            ),
            (
                "/projects",
                headers(&[("accept", "text/html"), ("x-rwfw-block", "a")]),
            ),
            (
                "/projects",
                headers(&[("accept", "text/html"), ("precognition", "true")]),
            ),
            (
                "/projects",
                headers(&[
                    ("accept", "text/html"),
                    ("content-type", "application/json"),
                ]),
            ),
        ] {
            assert!(!wants_page(path, &other), "{path} {other:?}");
        }
        // A path that only starts like a skipped one is a page.
        assert!(wants_page("/assetsx", &html));
        assert!(wants_page("/healthy", &html));
    }

    fn asked(method: Method, uri: &str, referer: Option<&str>) -> Asked {
        Asked {
            head: method == Method::HEAD,
            reads: matches!(method, Method::GET | Method::HEAD),
            path_and_query: uri.to_string(),
            host: Some("app.test".to_string()),
            referer: referer.map(str::to_string),
        }
    }

    #[test]
    fn back_is_the_referer_of_the_same_site_only() {
        let same = asked(Method::GET, "/b", Some("http://app.test/a?x=1"));
        assert_eq!(same.back().as_deref(), Some("/a?x=1"));
        let other = asked(Method::GET, "/b", Some("https://evil.test/a"));
        assert_eq!(other.back(), None);
        let none = asked(Method::GET, "/b", None);
        assert_eq!(none.back(), None);
        // A host that merely starts like ours.
        let prefix = asked(Method::GET, "/b", Some("http://app.test.evil.com/a"));
        assert_eq!(prefix.back(), None);
    }

    #[test]
    fn a_get_that_failed_by_its_own_url_has_no_back_and_a_post_has() {
        let get = asked(Method::GET, "/a?x=1", Some("http://app.test/a?x=1"));
        assert_eq!(get.back(), None);
        let head = asked(Method::HEAD, "/a?x=1", Some("http://app.test/a?x=1"));
        assert_eq!(head.back(), None);
        // Another query is another page.
        let query = asked(Method::GET, "/a?x=2", Some("http://app.test/a?x=1"));
        assert_eq!(query.back().as_deref(), Some("/a?x=1"));
        let post = asked(Method::POST, "/a", Some("http://app.test/a"));
        assert_eq!(post.back().as_deref(), Some("/a"));
    }

    #[test]
    fn the_fixed_page_has_the_status() {
        let page = fixed_page(StatusCode::NOT_FOUND, "pt-BR");
        assert!(
            page.contains("<html lang=\"pt-BR\">") && page.contains("404"),
            "{page}"
        );
    }
}
