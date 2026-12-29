//! CSRF protection via the double-submit cookie pattern.
//!
//! A random token is issued in the `rwfw_csrf` cookie (HttpOnly) and rendered
//! into pages via shared props (`csrf_token`) as a `<meta name="csrf-token">`
//! tag plus a hidden `_csrf` form field. Turbo automatically echoes the meta
//! value back as the `X-CSRF-Token` header on form submissions; the middleware
//! verifies that header against the cookie for mutating, form-encoded requests.
//! A form posted without Turbo (`data-turbo="false"`, or before Turbo loads)
//! has no header: then the `_csrf` field of a form-encoded body is checked, or,
//! in a `multipart/form-data` body, the `_csrf` field that has to come first.
//!
//! JSON bodies, `/api/*`, and SSO callbacks are exempt (they rely on
//! SameSite cookies, not a double-submit token); browser-driven form posts are
//! always verified.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use hyper::body::{Frame, SizeHint};

pub const CSRF_COOKIE: &str = "rwfw_csrf";
pub const CSRF_HEADER: &str = "x-csrf-token";
/// Name of the hidden form field that carries the token.
pub const CSRF_FIELD: &str = "_csrf";

/// Largest form body read for its `_csrf` field, the same as axum's default
/// body limit. A bigger form posted without the header is refused.
pub(crate) const FORM_FIELD_LIMIT: usize = 2 * 1024 * 1024;

/// A `multipart/form-data` body posted without the header: its first part, the
/// `_csrf` field, has to end within this many bytes of the body. The limit is on
/// the position and not on what was read, since one frame can hold far more.
pub(crate) const MULTIPART_FIELD_LIMIT: usize = 16 * 1024;

/// How long the multipart reader waits for the next piece of the body, without the
/// `storage:` section; with it, `storage.read_idle_secs` ([`CsrfIdle`]).
const READ_IDLE: Duration = Duration::from_secs(30);

/// The wait of the multipart reader that the app's router uses: `storage.read_idle_secs`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CsrfIdle(pub(crate) Duration);

const INVALID: &str = "CSRF token missing or invalid";
const MULTIPART_REFUSED: &str = "CSRF token missing: put the _csrf field first in a multipart form";

/// The current request's CSRF token, inserted into request extensions by
/// [`csrf_middleware`] and read by the shared-props middleware.
#[derive(Clone, Debug)]
pub struct CsrfToken(pub String);

/// Generate a CSRF token (random hex string).
pub fn generate_token() -> String {
    let first = uuid::Uuid::new_v4().simple();
    let second = uuid::Uuid::new_v4().simple();
    format!("{first}{second}")
}

/// Constant-time token comparison.
pub fn verify_token(request_token: &str, session_token: &str) -> bool {
    if request_token.len() != session_token.len() {
        return false;
    }
    request_token
        .bytes()
        .zip(session_token.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// CSRF protection middleware (outermost layer).
///
/// - Issues/propagates the token (cookie + request extension) for every
///   non-static request, so pages can render it. An answer a shared cache may
///   keep (`Cache-Control: public`) goes without the cookie: the cache would
///   give one token to everybody.
/// - Verifies the double-submit on mutating, form-encoded, non-exempt requests.
pub async fn csrf_middleware(request: Request, next: Next) -> Response {
    csrf_with_idle(READ_IDLE, request, next).await
}

/// [`csrf_middleware`] with the multipart reader's wait from the config.
pub(crate) async fn csrf_with_config(
    axum::extract::State(idle): axum::extract::State<CsrfIdle>,
    request: Request,
    next: Next,
) -> Response {
    csrf_with_idle(idle.0, request, next).await
}

async fn csrf_with_idle(idle: Duration, mut request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    // An API token came without the cookies, which the door took: nothing to forge.
    if is_static(&path) || crate::api_tokens::door::has_token(request.extensions()) {
        return next.run(request).await;
    }

    let cookie_token = cookie_value(request.headers(), CSRF_COOKIE).map(str::to_string);
    let (token, fresh) = match cookie_token.clone() {
        Some(existing) if !existing.is_empty() => (existing, false),
        _ => (generate_token(), true),
    };
    request.extensions_mut().insert(CsrfToken(token.clone()));

    let method = request.method().clone();
    let mutating = method != Method::GET
        && method != Method::HEAD
        && method != Method::OPTIONS
        && method != Method::TRACE;
    if mutating && requires_csrf(&path, request.headers()) {
        let (submitted, checked) = submitted_token(request, idle).await;
        request = checked;
        let refusal = match (cookie_token.as_deref(), submitted) {
            (Some(cookie), Ok(sent)) if verify_token(&sent, cookie) => None,
            (_, Err(message)) => Some(message),
            _ => Some(INVALID),
        };
        if let Some(message) = refusal {
            // The rest of a multipart body is not read: no time spent on a
            // request without the token.
            return refused(request.headers(), &path, message);
        }
    }

    let mut response = next.run(request).await;
    if fresh && !shared_caches_keep(response.headers()) {
        // `Secure` outside development so the token cookie is HTTPS-only.
        // `SameSite=Lax` (not Strict) is required so the cookie survives the
        // top-level redirect back from an SSO provider.
        let secure = if is_secure_env() { "; Secure" } else { "" };
        let cookie = format!("{CSRF_COOKIE}={token}; Path=/; SameSite=Lax; HttpOnly{secure}");
        if let Ok(value) = cookie.parse() {
            response.headers_mut().append(SET_COOKIE, value);
        }
    }
    response
}

/// Whether the answer says a cache shared by many people (a CDN, a proxy) may keep it: `public` or
/// `s-maxage`, without `private` or `no-store`.
fn shared_caches_keep(headers: &HeaderMap) -> bool {
    let (mut shared, mut kept_apart) = (false, false);
    for value in headers.get_all(CACHE_CONTROL) {
        let Ok(value) = value.to_str() else { continue };
        for directive in value.split(',') {
            let name = directive.split('=').next().unwrap_or_default().trim();
            shared |= name.eq_ignore_ascii_case("public") || name.eq_ignore_ascii_case("s-maxage");
            kept_apart |=
                name.eq_ignore_ascii_case("private") || name.eq_ignore_ascii_case("no-store");
        }
    }
    shared && !kept_apart
}

/// The 403 of a request without a valid token. The browser gets `text/plain`, which the apps read
/// with `starts_with(b"CSRF")`; a request that wants JSON gets `{"error": .., "code": "csrf"}`.
/// Both carry the mark of the error pages, which render the browser's as a page.
fn refused(headers: &HeaderMap, path: &str, message: &'static str) -> Response {
    let response = if crate::flash::wants_json(path, headers) {
        (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({ "error": message, "code": "csrf" })),
        )
            .into_response()
    } else {
        (StatusCode::FORBIDDEN, message).into_response()
    };
    crate::error::ErrorInfo::framework(StatusCode::FORBIDDEN, "csrf").mark(response)
}

/// The token the request carries: the `X-CSRF-Token` header, or else the
/// `_csrf` field of a form-encoded body, or the first part of a multipart one.
/// Reading the field buffers the body (all of a form-encoded one, the start of a
/// multipart one); the returned request carries the same bytes on to the handler.
/// The error is the message of the 403.
async fn submitted_token(
    request: Request,
    idle: Duration,
) -> (Result<String, &'static str>, Request) {
    if let Some(sent) = request
        .headers()
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
    {
        return (Ok(sent.to_string()), request);
    }
    if let Some(boundary) = multipart_boundary(request.headers()) {
        let Some(boundary) = boundary else {
            return (Err(MULTIPART_REFUSED), request);
        };
        let (parts, body) = request.into_parts();
        return match first_part_token(body, &boundary, idle).await {
            Some((token, body)) => (Ok(token), Request::from_parts(parts, body)),
            None => (
                Err(MULTIPART_REFUSED),
                Request::from_parts(parts, Body::empty()),
            ),
        };
    }
    if !is_form_urlencoded(request.headers()) {
        return (Err(INVALID), request);
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, FORM_FIELD_LIMIT).await else {
        return (Err(INVALID), Request::from_parts(parts, Body::empty()));
    };
    let field = serde_urlencoded::from_bytes::<Vec<(String, String)>>(&bytes)
        .ok()
        .and_then(|pairs| {
            pairs
                .into_iter()
                .find_map(|(key, value)| (key == CSRF_FIELD).then_some(value))
        });
    (
        field.ok_or(INVALID),
        Request::from_parts(parts, Body::from(bytes)),
    )
}

/// `None` when the body is not `multipart/form-data`; `Some(None)` when it is,
/// without exactly one valid `boundary` parameter. `storage::Form` reads the same.
pub(crate) fn multipart_boundary(headers: &HeaderMap) -> Option<Option<String>> {
    let value = headers.get(CONTENT_TYPE)?.to_str().ok()?;
    let mut params = value.split(';');
    let mime = params.next()?.trim();
    if !mime.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    let mut boundary = None;
    for param in params {
        let Some((key, value)) = param.trim().split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("boundary") {
            continue;
        }
        if boundary.is_some() {
            return Some(None);
        }
        let value = value.trim();
        let value = match value.strip_prefix('"') {
            Some(quoted) => match quoted.strip_suffix('"') {
                Some(inner) => inner,
                None => return Some(None),
            },
            None => value,
        };
        boundary = Some(value.to_string());
    }
    Some(boundary.filter(|boundary| valid_boundary(boundary)))
}

/// RFC 2046: 1 to 70 of `bchars`, not ending with a space.
fn valid_boundary(boundary: &str) -> bool {
    (1..=70).contains(&boundary.len())
        && !boundary.ends_with(' ')
        && boundary
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&b))
}

/// Read a multipart body until its first part ends, and return the `_csrf`
/// value with a body that hands the handler the bytes already read and then
/// the rest. `None` refuses: the part is not `_csrf`, it ends past
/// [`MULTIPART_FIELD_LIMIT`], the body has a preamble, ends early, fails, or
/// stops for `idle`.
async fn first_part_token(
    mut body: Body,
    boundary: &str,
    idle: Duration,
) -> Option<(String, Body)> {
    let mut read = Vec::new();
    loop {
        match scan_first_part(&read, boundary, MULTIPART_FIELD_LIMIT) {
            Scan::Token(token) => {
                let prefix = Bytes::from(read);
                return Some((
                    token,
                    Body::new(Prefixed {
                        prefix: Some(prefix),
                        inner: body,
                    }),
                ));
            }
            Scan::Refuse => return None,
            Scan::NeedMore => {}
        }
        let next = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx));
        let frame = tokio::time::timeout(idle, next).await.ok()??.ok()?;
        // Trailers before the first part ended: the body is over.
        read.extend_from_slice(&frame.into_data().ok()?);
    }
}

#[derive(Debug, PartialEq)]
enum Scan {
    NeedMore,
    Token(String),
    Refuse,
}

/// Look for the end of the first part in the bytes read so far. The part has
/// to end, with the `\r\n` or `--` after its closing delimiter, within `limit`
/// bytes of the body.
fn scan_first_part(read: &[u8], boundary: &str, limit: usize) -> Scan {
    let window = &read[..read.len().min(limit)];
    let more = || {
        if read.len() >= limit {
            Scan::Refuse
        } else {
            Scan::NeedMore
        }
    };

    let opening = format!("--{boundary}\r\n");
    if window.len() < opening.len() {
        return if opening.as_bytes().starts_with(window) {
            more()
        } else {
            Scan::Refuse
        };
    }
    if !window.starts_with(opening.as_bytes()) {
        return Scan::Refuse;
    }
    let after_opening = opening.len();
    let Some(blank) = find(&window[after_opening..], b"\r\n\r\n") else {
        return more();
    };
    let headers = &window[after_opening..after_opening + blank];
    if !is_csrf_disposition(headers) {
        return Scan::Refuse;
    }
    let value_start = after_opening + blank + 4;
    let delimiter = format!("\r\n--{boundary}");
    let Some(end) = find(&window[value_start..], delimiter.as_bytes()) else {
        return more();
    };
    let after = value_start + end + delimiter.len();
    match window.get(after..after + 2) {
        Some(b"\r\n") | Some(b"--") => {}
        Some(_) => return Scan::Refuse,
        None => return more(),
    }
    match std::str::from_utf8(&window[value_start..value_start + end]) {
        Ok(token) => Scan::Token(token.to_string()),
        Err(_) => Scan::Refuse,
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The part headers carry exactly one `Content-Disposition`, and it is
/// `form-data; name="_csrf"` (quoted or not) without `filename` or `filename*`.
/// Header names in any case; lines end with `\r\n`; anything else refuses.
fn is_csrf_disposition(headers: &[u8]) -> bool {
    let Ok(headers) = std::str::from_utf8(headers) else {
        return false;
    };
    let mut disposition = None;
    for line in headers.split("\r\n") {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        if name.is_empty() || !name.bytes().all(is_token_byte) || value.contains(['\r', '\n']) {
            return false;
        }
        if name.eq_ignore_ascii_case("content-disposition") {
            if disposition.is_some() {
                return false;
            }
            disposition = Some(value.trim());
        }
    }
    disposition
        .and_then(parse_disposition)
        .is_some_and(|params| {
            !params
                .iter()
                .any(|(key, _)| key == "filename" || key == "filename*")
                && params.iter().filter(|(key, _)| key == "name").count() == 1
                && params
                    .iter()
                    .any(|(key, value)| key == "name" && value == CSRF_FIELD)
        })
}

/// `form-data` and its parameters, keys in lower case. A quoted value ends at
/// the next `"` and takes no backslash escapes (browsers percent-encode). A
/// repeated key, or anything that does not parse, is `None`.
fn parse_disposition(value: &str) -> Option<Vec<(String, String)>> {
    disposition_params(value, false)
}

/// [`parse_disposition`], with `backslash` keeping a `\` of a quoted value as
/// itself: browsers leave it in a file's name. `storage::Form` reads its parts so.
pub(crate) fn disposition_params(value: &str, backslash: bool) -> Option<Vec<(String, String)>> {
    let (kind, mut rest) = match value.split_once(';') {
        Some((kind, rest)) => (kind, rest),
        None => (value, ""),
    };
    if !kind.trim().eq_ignore_ascii_case("form-data") {
        return None;
    }
    let mut params: Vec<(String, String)> = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return Some(params);
        }
        let (key, after_key) = rest.split_once('=')?;
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() || !key.bytes().all(is_token_byte) {
            return None;
        }
        let after_key = after_key.trim_start();
        let (value, after_value) = match after_key.strip_prefix('"') {
            Some(quoted) => {
                let end = quoted.find('"')?;
                let value = &quoted[..end];
                if !backslash && value.contains('\\') {
                    return None;
                }
                (value.to_string(), &quoted[end + 1..])
            }
            None => {
                let end = after_key.find(';').unwrap_or(after_key.len());
                let value = after_key[..end].trim();
                if value.is_empty() || !value.bytes().all(is_token_byte) {
                    return None;
                }
                (value.to_string(), &after_key[end..])
            }
        };
        if params.iter().any(|(seen, _)| *seen == key) {
            return None;
        }
        params.push((key, value));
        let after_value = after_value.trim_start();
        rest = match after_value.strip_prefix(';') {
            Some(next) => next,
            None if after_value.is_empty() => after_value,
            None => return None,
        };
    }
}

/// RFC 9110 `tchar`.
pub(crate) fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// The body the handler gets after the multipart reader: the bytes it read,
/// then the rest of the request body, with the size hint and trailers intact.
struct Prefixed {
    prefix: Option<Bytes>,
    inner: Body,
}

impl HttpBody for Prefixed {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        if let Some(prefix) = self.prefix.take() {
            return Poll::Ready(Some(Ok(Frame::data(prefix))));
        }
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.prefix.is_none() && self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let extra = self.prefix.as_ref().map_or(0, |prefix| prefix.len() as u64);
        let inner = self.inner.size_hint();
        let mut hint = SizeHint::new();
        hint.set_lower(inner.lower() + extra);
        if let Some(upper) = inner.upper() {
            hint.set_upper(upper + extra);
        }
        hint
    }
}

pub(crate) fn is_form_urlencoded(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| {
            mime.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        })
}

/// True when running outside the `development` environment (mirrors
/// `AppConfig::is_development`), so cookies can be marked `Secure`. Read from the
/// env directly because the CSRF layer has no `AppState` handle.
fn is_secure_env() -> bool {
    std::env::var("RWFW_ENV")
        .map(|env| env != "development")
        .unwrap_or(false)
}

fn is_static(path: &str) -> bool {
    path.starts_with("/assets/")
        || path.starts_with("/vendor/")
        // The storage's files (`storage::serve`) and the `PUT` of a ticket, signed by the URL.
        || path.starts_with("/__rwfw/storage/")
        || path == "/health"
        || path == "/favicon.ico"
}

/// Verification applies to browser-driven mutations (HTML form posts and
/// Turbo `data-turbo-method` PUT/PATCH/DELETE, which send `X-CSRF-Token`).
/// Exempt: JSON bodies, `/api/*`, and mod-auth's SSO routes. Those live under
/// the fixed `/auth/sso/` prefix (mod-auth's routes are not remountable), so
/// the match is on the start of the path: an app's own `/o/acme/p/sso/save`
/// is checked like any other form post.
pub(crate) fn requires_csrf(path: &str, headers: &HeaderMap) -> bool {
    if path.starts_with("/api/") || path.starts_with("/auth/sso/") {
        return false;
    }
    let is_json = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|ct| ct.starts_with("application/json"))
        .unwrap_or(false);
    !is_json
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let header = headers.get(COOKIE)?.to_str().ok()?;
    header.split(';').find_map(|cookie| {
        let (key, value) = cookie.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_token_is_constant_time_equal() {
        assert!(verify_token("abc", "abc"));
        assert!(!verify_token("abc", "abd"));
        assert!(!verify_token("abc", "abcd"));
    }

    #[test]
    fn json_and_sso_are_exempt() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        assert!(!requires_csrf("/blog/posts", &headers));

        let mut form = HeaderMap::new();
        form.insert(
            CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        assert!(requires_csrf("/blog/posts", &form));
        assert!(!requires_csrf("/auth/sso/google/callback", &form));
        assert!(!requires_csrf("/api/blog/posts", &form));
        // Only mod-auth's own prefix is exempt, not any path with an `sso` segment.
        assert!(requires_csrf("/o/acme/p/sso/salvar", &form));
        assert!(requires_csrf("/sso/x", &form));
        assert!(requires_csrf("/authx/sso/x", &form));
    }

    #[tokio::test]
    async fn a_form_post_to_a_path_with_an_sso_segment_needs_the_token() {
        use tower::ServiceExt;
        let router = axum::Router::new()
            .route(
                "/o/{org}/p/sso/salvar",
                axum::routing::post(|| async { "ok" }),
            )
            .layer(axum::middleware::from_fn(csrf_middleware));
        let request = axum::http::Request::post("/o/acme/p/sso/salvar")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(COOKIE, format!("{CSRF_COOKIE}={TOKEN}"))
            .body(Body::from("name=a"))
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn an_answer_a_shared_cache_may_keep_goes_without_the_cookie() {
        use tower::ServiceExt;
        for (cache_control, sets) in [
            (None, true),
            (Some("no-cache"), true),
            (Some("max-age=60"), true),
            (Some("private, max-age=60"), true),
            (Some("public, no-store"), true),
            (Some("public, max-age=300"), false),
            (Some("max-age=0, S-MaxAge=300"), false),
            (Some("Public"), false),
        ] {
            let router = axum::Router::new()
                .route(
                    "/precos",
                    axum::routing::get(move || async move {
                        let mut response = "ok".into_response();
                        if let Some(value) = cache_control {
                            let value = axum::http::HeaderValue::from_static(value);
                            response.headers_mut().insert(CACHE_CONTROL, value);
                        }
                        response
                    }),
                )
                .layer(axum::middleware::from_fn(csrf_middleware));
            let request = axum::http::Request::get("/precos")
                .body(Body::empty())
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            assert_eq!(
                response.headers().contains_key(SET_COOKIE),
                sets,
                "{cache_control:?}"
            );
        }
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    /// A form post through the middleware; the handler echoes the body it got.
    async fn post(content_type: &str, header: Option<&str>, body: &str) -> (StatusCode, String) {
        post_body(content_type, header, Body::from(body.to_string())).await
    }

    async fn post_body(
        content_type: &str,
        header: Option<&str>,
        body: Body,
    ) -> (StatusCode, String) {
        use tower::ServiceExt;
        let router = axum::Router::new()
            .route(
                "/auth/logout",
                axum::routing::post(|body: String| async move { body }),
            )
            .layer(axum::middleware::from_fn(csrf_middleware));
        let mut request = axum::http::Request::post("/auth/logout")
            .header(CONTENT_TYPE, content_type)
            .header(COOKIE, format!("{CSRF_COOKIE}={TOKEN}"));
        if let Some(header) = header {
            request = request.header(CSRF_HEADER, header);
        }
        let response = router.oneshot(request.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn a_form_posted_without_turbo_passes_with_its_field() {
        let form = "application/x-www-form-urlencoded";
        let body = format!("name=a%20b&{CSRF_FIELD}={TOKEN}&x=1");
        // The handler still gets the whole body.
        assert_eq!(
            post(form, None, &body).await,
            (StatusCode::OK, body.clone())
        );
        assert_eq!(
            post(
                "application/x-www-form-urlencoded; charset=UTF-8",
                None,
                &body
            )
            .await
            .0,
            StatusCode::OK
        );

        let wrong = format!("{CSRF_FIELD}=ffff{}", &TOKEN[4..]);
        assert_eq!(post(form, None, &wrong).await.0, StatusCode::FORBIDDEN);
        assert_eq!(post(form, None, "name=a").await.0, StatusCode::FORBIDDEN);
        // The header, when present, is what counts.
        assert_eq!(
            post(form, Some("bad"), &body).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(post(form, Some(TOKEN), "name=a").await.0, StatusCode::OK);
        // Only form-encoded bodies are read for the field.
        assert_eq!(
            post("multipart/form-data; boundary=x", None, &body).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post("text/plain", None, &body).await.0,
            StatusCode::FORBIDDEN
        );
    }
    const BOUNDARY: &str = "----rwfwBoundary7MA4YWxk";
    const MULTIPART: &str = "multipart/form-data; boundary=----rwfwBoundary7MA4YWxk";

    /// A part: the `Content-Disposition` parameters, extra header lines, the value.
    fn part(disposition: &str, extra: &str, value: &str) -> String {
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; {disposition}\r\n{extra}\r\n{value}\r\n"
        )
    }

    fn body_of(parts: &[String]) -> String {
        format!("{}--{BOUNDARY}--\r\n", parts.concat())
    }

    fn csrf_part(token: &str) -> String {
        part(r#"name="_csrf""#, "", token)
    }

    fn file_part(size: usize) -> String {
        let bytes: String = (0..size).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        part(
            r#"name="file"; filename="a.bin""#,
            "Content-Type: application/octet-stream\r\n",
            &bytes,
        )
    }

    #[tokio::test]
    async fn a_multipart_form_without_turbo_passes_with_the_csrf_field_first() {
        // A file bigger than the 16 KiB of the first part reaches the handler whole.
        let body = body_of(&[
            csrf_part(TOKEN),
            part(r#"name="title""#, "", "Oi"),
            file_part(40_000),
        ]);
        assert_eq!(
            post(MULTIPART, None, &body).await,
            (StatusCode::OK, body.clone())
        );

        // In frames of every size, so the delimiters fall across them.
        for size in [1, 7, 64, 1000, 16 * 1024 + 3] {
            let chunks: Vec<Result<Bytes, std::io::Error>> = body
                .as_bytes()
                .chunks(size)
                .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
                .collect();
            let streamed = Body::from_stream(futures_util::stream::iter(chunks));
            assert_eq!(
                post_body(MULTIPART, None, streamed).await,
                (StatusCode::OK, body.clone()),
                "frames of {size} bytes"
            );
        }

        // The forms of the field and of the boundary that browsers and clients send.
        let unquoted = body_of(&[part("name=_csrf", "", TOKEN), file_part(10)]);
        assert_eq!(post(MULTIPART, None, &unquoted).await.0, StatusCode::OK);
        let cased = body_of(&[
            format!(
                "--{BOUNDARY}\r\ncontent-DISPOSITION: Form-Data; NAME=\"_csrf\"\r\n\r\n{TOKEN}\r\n"
            ),
            file_part(10),
        ]);
        assert_eq!(post(MULTIPART, None, &cased).await.0, StatusCode::OK);
        let quoted = format!("Multipart/Form-Data; charset=utf-8; boundary=\"{BOUNDARY}\"");
        assert_eq!(post(&quoted, None, &body).await.0, StatusCode::OK);
        let typed = body_of(&[part(
            r#"name="_csrf""#,
            "Content-Type: text/plain\r\n",
            TOKEN,
        )]);
        assert_eq!(post(MULTIPART, None, &typed).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_multipart_form_without_the_csrf_field_first_is_refused() {
        let refused = (StatusCode::FORBIDDEN, MULTIPART_REFUSED.to_string());
        let cases = [
            (
                "second",
                body_of(&[part(r#"name="title""#, "", "Oi"), csrf_part(TOKEN)]),
            ),
            ("missing", body_of(&[file_part(10)])),
            (
                "with filename",
                body_of(&[part(r#"name="_csrf"; filename="t""#, "", TOKEN)]),
            ),
            (
                "with filename*",
                body_of(&[part(r#"name="_csrf"; filename*=UTF-8''t"#, "", TOKEN)]),
            ),
            (
                "two names",
                body_of(&[part(r#"name="x"; name="_csrf""#, "", TOKEN)]),
            ),
            (
                "other name",
                body_of(&[part(r#"name="_csrf2""#, "", TOKEN)]),
            ),
            (
                "preamble",
                format!("hello\r\n{}", body_of(&[csrf_part(TOKEN)])),
            ),
            (
                "bare LF",
                format!(
                    "--{BOUNDARY}\nContent-Disposition: form-data; name=\"_csrf\"\n\n{TOKEN}\n--{BOUNDARY}--\n"
                ),
            ),
            (
                "folded header",
                body_of(&[part(r#"name="_csrf""#, " folded\r\n", TOKEN)]),
            ),
            (
                "escaped quote",
                body_of(&[part(r#"name="_cs\"rf""#, "", TOKEN)]),
            ),
            (
                "not form-data",
                body_of(&[format!(
                    "--{BOUNDARY}\r\nContent-Disposition: attachment; name=\"_csrf\"\r\n\r\n{TOKEN}\r\n"
                )]),
            ),
            (
                "two dispositions",
                body_of(&[part(
                    r#"name="_csrf""#,
                    "Content-Disposition: form-data; name=\"x\"\r\n",
                    TOKEN,
                )]),
            ),
            (
                "ends early",
                format!(
                    "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{TOKEN}"
                ),
            ),
            ("empty", String::new()),
        ];
        for (case, body) in cases {
            assert_eq!(post(MULTIPART, None, &body).await, refused, "{case}");
        }

        // A wrong token in the right place is the plain refusal.
        let wrong = body_of(&[csrf_part(&format!("ffff{}", &TOKEN[4..])), file_part(10)]);
        assert_eq!(
            post(MULTIPART, None, &wrong).await,
            (StatusCode::FORBIDDEN, INVALID.to_string())
        );

        // The boundary: missing, repeated, or not one RFC 2046 allows.
        let body = body_of(&[csrf_part(TOKEN)]);
        for content_type in [
            "multipart/form-data".to_string(),
            format!("{MULTIPART}; boundary={BOUNDARY}"),
            "multipart/form-data; boundary=a;b".to_string(),
            format!("multipart/form-data; boundary=\"{BOUNDARY}"),
            format!("multipart/form-data; boundary={}", "x".repeat(71)),
        ] {
            assert_eq!(
                post(&content_type, None, &body).await,
                refused,
                "{content_type}"
            );
        }

        // The header, when present, is what counts.
        assert_eq!(
            post(MULTIPART, Some(TOKEN), &body_of(&[file_part(10)]))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            post(MULTIPART, Some("bad"), &body).await.0,
            StatusCode::FORBIDDEN
        );
    }

    /// The first part as `storage::Form` reads it: the framing of `multer`, the
    /// `Content-Disposition` of `part_of`.
    async fn form_first_part(body: &str) -> Option<(String, Option<String>, String)> {
        let bytes = Bytes::from(body.to_string());
        let stream = futures_util::stream::once(async move { Ok::<_, std::io::Error>(bytes) });
        let mut multipart = multer::Multipart::new(stream, BOUNDARY);
        let field = multipart.next_field().await.ok()??;
        let part = crate::storage::form::part_of(field.headers()).ok()?;
        let value = field.text().await.ok()?;
        Some((part.name, part.filename, value))
    }

    #[tokio::test]
    async fn the_reader_and_the_form_agree_on_the_first_part() {
        let bodies = [
            body_of(&[csrf_part(TOKEN), file_part(10)]),
            body_of(&[csrf_part(TOKEN)]),
            body_of(&[part("name=_csrf", "", TOKEN), file_part(10)]),
            body_of(&[
                format!(
                    "--{BOUNDARY}\r\ncontent-DISPOSITION: Form-Data; NAME=\"_csrf\"\r\n\r\n{TOKEN}\r\n"
                ),
                file_part(10),
            ]),
            body_of(&[part(
                r#"name="_csrf""#,
                "Content-Type: text/plain\r\n",
                TOKEN,
            )]),
            body_of(&[part(r#"name="_csrf""#, "X-Pad: \r\n", TOKEN)]),
            body_of(&[format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data ;  name = \"_csrf\" \r\n\r\n{TOKEN}\r\n"
            )]),
            body_of(&[
                csrf_part(TOKEN),
                csrf_part("second"),
                part(r#"name="_csrf""#, "", "x"),
            ]),
            // Refused by the reader: nothing to agree on, but none may pass with another value.
            body_of(&[part(r#"name="title""#, "", "Oi"), csrf_part(TOKEN)]),
            body_of(&[part(r#"name="_csrf"; filename="t""#, "", TOKEN)]),
            body_of(&[part(r#"name="_csrf"; filename*=UTF-8''t"#, "", TOKEN)]),
            body_of(&[part(r#"name="x"; name="_csrf""#, "", TOKEN)]),
            format!("hello\r\n{}", body_of(&[csrf_part(TOKEN)])),
            body_of(&[part(r#"name="_cs\"rf""#, "", TOKEN)]),
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{TOKEN}\r\n--{BOUNDARY}x\r\n"
            ),
        ];
        let mut accepted = 0;
        for body in &bodies {
            let Scan::Token(token) = scan_first_part(body.as_bytes(), BOUNDARY, usize::MAX) else {
                continue;
            };
            accepted += 1;
            assert_eq!(
                form_first_part(body).await,
                Some((CSRF_FIELD.to_string(), None, token)),
                "{body:?}"
            );
        }
        assert_eq!(accepted, 8);
    }

    #[tokio::test]
    async fn the_csrf_part_has_to_end_within_the_first_16_kib() {
        // A padding header that puts the end of the part (the delimiter and the
        // `\r\n` after it) exactly at the limit, and then one byte past it.
        let bare = part(r#"name="_csrf""#, "X-Pad: \r\n", TOKEN);
        let ends_at = bare.len() + BOUNDARY.len() + 4;
        let fits = MULTIPART_FIELD_LIMIT - ends_at;
        let padded = |pad: usize| {
            body_of(&[
                part(
                    r#"name="_csrf""#,
                    &format!("X-Pad: {}\r\n", "p".repeat(pad)),
                    TOKEN,
                ),
                file_part(20_000),
            ])
        };
        let at_limit = padded(fits);
        assert_eq!(
            post(MULTIPART, None, &at_limit).await,
            (StatusCode::OK, at_limit.clone())
        );
        assert_eq!(
            post(MULTIPART, None, &padded(fits + 1)).await,
            (StatusCode::FORBIDDEN, MULTIPART_REFUSED.to_string())
        );
    }

    #[test]
    fn the_scan_finds_the_end_of_the_first_part() {
        let body = body_of(&[csrf_part(TOKEN), file_part(10)]);
        let bytes = body.as_bytes();
        let end = csrf_part(TOKEN).len() + BOUNDARY.len() + 4;
        for cut in 0..end {
            assert_eq!(
                scan_first_part(&bytes[..cut], BOUNDARY, MULTIPART_FIELD_LIMIT),
                Scan::NeedMore,
                "cut at {cut}"
            );
        }
        assert_eq!(
            scan_first_part(&bytes[..end], BOUNDARY, MULTIPART_FIELD_LIMIT),
            Scan::Token(TOKEN.to_string())
        );
        // The last part of the body: the delimiter is followed by `--`.
        let only = body_of(&[csrf_part(TOKEN)]);
        assert_eq!(
            scan_first_part(only.as_bytes(), BOUNDARY, MULTIPART_FIELD_LIMIT),
            Scan::Token(TOKEN.to_string())
        );
        // A delimiter followed by anything else is not one.
        let glued = format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{TOKEN}\r\n--{BOUNDARY}x\r\n"
        );
        assert_eq!(
            scan_first_part(glued.as_bytes(), BOUNDARY, MULTIPART_FIELD_LIMIT),
            Scan::Refuse
        );
    }

    #[tokio::test]
    async fn a_stalled_multipart_body_is_refused_after_the_idle_wait() {
        use futures_util::StreamExt;
        let opening = Bytes::from(format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n"
        ));
        let stream = futures_util::stream::iter([Ok::<_, std::io::Error>(opening)])
            .chain(futures_util::stream::pending());
        let started = std::time::Instant::now();
        let read = first_part_token(
            Body::from_stream(stream),
            BOUNDARY,
            Duration::from_millis(50),
        )
        .await;
        assert!(read.is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// A body with data and then trailers, to see the trailers pass `Prefixed`.
    struct WithTrailers(Vec<Frame<Bytes>>);

    impl HttpBody for WithTrailers {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            Poll::Ready((!self.0.is_empty()).then(|| Ok(self.0.remove(0))))
        }
    }

    #[tokio::test]
    async fn the_handler_gets_the_size_hint_and_the_trailers() {
        let prefixed = Prefixed {
            prefix: Some(Bytes::from_static(b"abc")),
            inner: Body::from("defg"),
        };
        assert_eq!(prefixed.size_hint().exact(), Some(7));
        let bytes = axum::body::to_bytes(Body::new(prefixed), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"abcdefg");

        let mut trailers = HeaderMap::new();
        trailers.insert("x-sum", "1".parse().unwrap());
        let inner = Body::new(WithTrailers(vec![
            Frame::data(Bytes::from_static(b"de")),
            Frame::trailers(trailers.clone()),
        ]));
        let mut prefixed = Body::new(Prefixed {
            prefix: Some(Bytes::from_static(b"abc")),
            inner,
        });
        let mut data = Vec::new();
        let mut seen = None;
        while let Some(frame) =
            std::future::poll_fn(|cx| Pin::new(&mut prefixed).poll_frame(cx)).await
        {
            match frame.unwrap().into_data() {
                Ok(chunk) => data.extend_from_slice(&chunk),
                Err(frame) => seen = frame.into_trailers().ok(),
            }
        }
        assert_eq!(data, b"abcde");
        assert_eq!(seen, Some(trailers));
    }
}
