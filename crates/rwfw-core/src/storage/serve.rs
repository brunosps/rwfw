//! Serving (sections 7 and 8 of the spec): the signed URL of the local disks, the framework's
//! route that serves it, `respond`, and the headers of a served file.

use std::time::Duration;

use axum::Router;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use super::driver::Driver;
use super::http::{self, RangeAsk};
use super::{Storage, StorageError, TARGET, filename, key, types};
use crate::app::AppState;

/// The route of the local disks (and of `memory`), before the disk's name.
pub(crate) const ROUTE_PREFIX: &str = "/__rwfw/storage/";
/// The longest a URL is good for, in minutes: 7 days, as S3's presigned URLs.
pub(crate) const MAX_MINUTES: u32 = 10_080;
/// The answer to a link whose time is up.
const EXPIRED: &str = "the link expired; reload the page";
/// The policy of a served file: no script, no request, a sandbox.
const FILE_CSP: &str = "default-src 'none'; sandbox";
/// What `n` keeps of a name in the query: letters and digits, the rest percent-encoded.
const QUERY_VALUE: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_');

/// How a file is served: by [`Storage::url`] or [`Storage::respond`].
///
/// ```ignore
/// state.storage.url(&file.locator(), Serve::attachment("relatório.pdf"))?
/// state.storage.url(&avatar, Serve::inline().minutes(15))?
/// state.storage.respond(&key, Serve::trusted(), &headers).await?
/// ```
#[derive(Clone, Debug, Default)]
pub struct Serve {
    pub(crate) mode: Mode,
    pub(crate) minutes: Option<u32>,
    pub(crate) absolute: bool,
    pub(crate) cache_public: Option<Duration>,
}

/// How the browser gets the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A download, with the name given or the end of the key.
    Attachment(Option<String>),
    /// In the page when the type is one of the inline ones; a download otherwise.
    Inline,
    /// The app's own file: its type, never forced to a download but for the binary types.
    Trusted,
}

impl Default for Mode {
    fn default() -> Self {
        Mode::Attachment(None)
    }
}

impl Mode {
    /// The `d` and the `n` of the URL.
    fn letter_and_name(&self) -> (char, String) {
        match self {
            Mode::Attachment(name) => (
                'a',
                name.as_deref()
                    .and_then(filename::clean)
                    .unwrap_or_default(),
            ),
            Mode::Inline => ('i', String::new()),
            Mode::Trusted => ('t', String::new()),
        }
    }

    fn from_letter(letter: &str, name: String) -> Option<Self> {
        match letter {
            "a" => Some(Mode::Attachment((!name.is_empty()).then_some(name))),
            "i" => Some(Mode::Inline),
            "t" => Some(Mode::Trusted),
            _ => None,
        }
    }
}

impl Serve {
    /// A download named `name` (cleaned of a path, controls and direction marks). The name
    /// goes in the URL, and with it into the history and the logs.
    pub fn attachment(name: &str) -> Self {
        Self {
            mode: Mode::Attachment(Some(name.to_string())),
            ..Self::default()
        }
    }

    /// In the page when the type allows (the images and the PDF); a download otherwise.
    pub fn inline() -> Self {
        Self {
            mode: Mode::Inline,
            ..Self::default()
        }
    }

    /// A file the app made itself: served with its type and without a forced download, but
    /// for the types served as binary (HTML, SVG, XML, JavaScript), which stay downloads.
    pub fn trusted() -> Self {
        Self {
            mode: Mode::Trusted,
            ..Self::default()
        }
    }

    /// The longest the URL is good for, in place of `storage.url_minutes`: from 1 to 10 080.
    /// The URL is the same for half of it, so the browser's cache works across pages.
    pub fn minutes(mut self, minutes: u32) -> Self {
        self.minutes = Some(minutes);
        self
    }

    /// On a local disk, the URL with `app.url` in front: for a link in a mail.
    pub fn absolute(mut self) -> Self {
        self.absolute = true;
        self
    }

    /// Only for `respond`: `Cache-Control: public, max-age=..` in place of `private, no-cache`.
    pub fn cache_public(mut self, max_age: Duration) -> Self {
        self.cache_public = Some(max_age);
        self
    }
}

/// The signature of a local URL: HMAC-SHA256 with the storage's key over
/// `GET\n<disk>\n<key>\n<expires>\n<mode>\n<name>`, no field holding a `\n`.
fn mac(
    secret: &[u8; 32],
    disk: &str,
    key: &str,
    expires: i64,
    mode: char,
    name: &str,
) -> Hmac<sha2::Sha256> {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(format!("GET\n{disk}\n{key}\n{expires}\n{mode}\n{name}").as_bytes());
    mac
}

/// The expiry of a URL signed now for `minutes`: the start of the current half window, plus
/// the window. The URL is good from `minutes / 2` to `minutes`, and the same through the half.
pub(crate) fn expiry(now: i64, minutes: u32) -> i64 {
    let window = i64::from(minutes.clamp(1, MAX_MINUTES)) * 60;
    let half = window / 2;
    now - now.rem_euclid(half) + window
}

impl Storage {
    /// The URL that serves the object: on a local disk (and on `memory`), the framework's route
    /// with a signature; it does no I/O, so it fits a template. See [`Serve`].
    pub fn url(&self, key: &str, serve: Serve) -> Result<String, StorageError> {
        let shared = self.shared()?;
        let resolved = self.resolve(key)?;
        let minutes = serve.minutes.unwrap_or(shared.config.url_minutes);
        let expires = expiry(shared.table.clock().now().timestamp(), minutes);
        #[cfg(feature = "s3")]
        if let Some(s3) = resolved.driver.as_s3() {
            // The provider's presigned GET: signed at the start of the half window, as the
            // local URL, so it is the same URL through it.
            let window = i64::from(minutes.clamp(1, MAX_MINUTES)) * 60;
            let start = u64::try_from(expires - window).unwrap_or(0);
            let mime = types::type_of_key(&resolved.key);
            let disposition = disposition(&serve.mode, &mime)
                .and_then(|value| value.to_str().ok().map(str::to_string));
            return s3.presigned_get(
                &resolved.key,
                types::served_type(&mime),
                disposition.as_deref(),
                std::time::UNIX_EPOCH + Duration::from_secs(start),
                Duration::from_secs(window.unsigned_abs()),
            );
        }
        let (mode, name) = serve.mode.letter_and_name();
        let signature = URL_SAFE_NO_PAD.encode(
            mac(
                &shared.key,
                &resolved.disk,
                &resolved.key,
                expires,
                mode,
                &name,
            )
            .finalize()
            .into_bytes(),
        );
        let mut url = format!(
            "{ROUTE_PREFIX}{}/{}?x={expires}&d={mode}",
            resolved.disk, resolved.key
        );
        if !name.is_empty() {
            url.push_str("&n=");
            url.extend(utf8_percent_encode(&name, QUERY_VALUE));
        }
        url.push_str("&s=");
        url.push_str(&signature);
        if serve.absolute {
            let base = shared.app_url.as_deref().ok_or(StorageError::NoAppUrl)?;
            url = format!("{}{url}", base.trim_end_matches('/'));
        }
        Ok(url)
    }

    /// `<public_url>/<key>`, with no signature, on a disk with `public_url` in its config;
    /// [`StorageError::NotPublic`] on the others. Every object of such a disk is public to who
    /// knows its key.
    pub fn public_url(&self, key: &str) -> Result<String, StorageError> {
        let shared = self.shared()?;
        let resolved = self.resolve(key)?;
        let base = shared
            .public_urls
            .get(&resolved.disk)
            .ok_or_else(|| StorageError::NotPublic(resolved.disk.clone()))?;
        Ok(format!("{}/{}", base.trim_end_matches('/'), resolved.key))
    }

    /// Serve the object through the app, after the handler checked the access: `Range` and
    /// `If-None-Match` from `request`, the headers of a served file, `Cache-Control: private,
    /// no-cache` (or `public` with [`Serve::cache_public`]).
    pub async fn respond(
        &self,
        key: &str,
        serve: Serve,
        request: &HeaderMap,
    ) -> Result<Response, StorageError> {
        let resolved = self.resolve(key)?;
        let cache = match serve.cache_public {
            Some(age) => format!("public, max-age={}", age.as_secs()),
            None => "private, no-cache".to_string(),
        };
        object_response(
            resolved.driver.as_ref(),
            &resolved.key,
            &serve.mode,
            request,
            &cache,
        )
        .await
    }
}

/// The `Content-Disposition` of a file of type `mime` served as `mode` (section 8): the binary
/// types are always `attachment`; `None` for a trusted file out of the inline types.
fn disposition(mode: &Mode, mime: &str) -> Option<HeaderValue> {
    match mode {
        _ if types::is_binary(mime) => Some(http::content_disposition(false, None)),
        Mode::Attachment(name) => Some(http::content_disposition(false, name.as_deref())),
        Mode::Inline | Mode::Trusted if types::is_inline(mime) => {
            Some(http::content_disposition(true, None))
        }
        Mode::Inline => Some(http::content_disposition(false, None)),
        Mode::Trusted => None,
    }
}

/// The headers of section 8 for `key` served as `mode`: the type, the disposition, `nosniff`
/// and a sandbox.
fn file_headers(headers: &mut HeaderMap, key: &str, mode: &Mode) {
    let mime = types::type_of_key(key);
    let served = types::served_type(&mime);
    if let Ok(value) = HeaderValue::from_str(served) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Some(disposition) = disposition(mode, &mime) {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(FILE_CSP),
    );
}

/// The answer with the object: 200, 206 for one range (several, or an `If-Range`, get the
/// whole), 304 when `If-None-Match` matches.
pub(crate) async fn object_response(
    driver: &dyn Driver,
    key: &str,
    mode: &Mode,
    request: &HeaderMap,
    cache: &str,
) -> Result<Response, StorageError> {
    let range = match (request.get(header::RANGE), request.get(header::IF_RANGE)) {
        (Some(value), None) => match value.to_str().map(http::parse_range) {
            Ok(RangeAsk::One(range)) => Some(range),
            _ => None,
        },
        _ => None,
    };
    let object = driver.get(key, range).await?;
    let metadata = object.metadata().clone();
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&http::quoted_etag(&metadata.etag)) {
        headers.insert(header::ETAG, value);
    }
    if let Ok(value) = HeaderValue::from_str(&http::http_date(metadata.last_modified)) {
        headers.insert(header::LAST_MODIFIED, value);
    }
    if let Ok(value) = HeaderValue::from_str(cache) {
        headers.insert(header::CACHE_CONTROL, value);
    }
    file_headers(&mut headers, key, mode);
    let matched = request
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| http::none_match(value, &metadata.etag));
    if matched {
        return Ok((StatusCode::NOT_MODIFIED, headers).into_response());
    }
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let (status, length) = match object.range() {
        Some(range) => {
            let content_range =
                format!("bytes {}-{}/{}", range.start, range.end - 1, metadata.size);
            if let Ok(value) = HeaderValue::from_str(&content_range) {
                headers.insert(header::CONTENT_RANGE, value);
            }
            (StatusCode::PARTIAL_CONTENT, range.end - range.start)
        }
        None => (StatusCode::OK, metadata.size),
    };
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    let body = axum::body::Body::from_stream(object.into_stream());
    Ok((status, headers, body).into_response())
}

/// The framework's route of the local disks, mounted only with the `storage:` section.
pub(crate) fn routes() -> Router<AppState> {
    Router::new().route(
        crate::routes::declare("/__rwfw/storage/{disk}/{*key}"),
        axum::routing::get(route).put(super::upload::route),
    )
}

/// `text` as a value of a URL's query: everything but letters, digits, `-`, `.` and `_`
/// percent-encoded.
pub(crate) fn query_value(text: &str) -> String {
    utf8_percent_encode(text, QUERY_VALUE).to_string()
}

/// The query of a local URL.
struct Signed {
    expires: i64,
    mode: String,
    name: String,
    signature: Vec<u8>,
}

/// `x`, `d`, `n` and `s`, each once; `None` for anything else.
fn parse_query(query: &str) -> Option<Signed> {
    let (mut expires, mut mode, mut name, mut signature) = (None, None, None, None);
    for pair in query.split('&') {
        let (field, value) = pair.split_once('=')?;
        let slot = match field {
            "x" => &mut expires,
            "d" => &mut mode,
            "n" => &mut name,
            "s" => &mut signature,
            _ => return None,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    let name = percent_decode_str(name.unwrap_or_default())
        .decode_utf8()
        .ok()?
        .into_owned();
    Some(Signed {
        expires: expires?.parse().ok()?,
        mode: mode?.to_string(),
        name,
        signature: URL_SAFE_NO_PAD.decode(signature?).ok()?,
    })
}

/// `GET /__rwfw/storage/{disk}/{*key}`: the signature first, in constant time (404), then the
/// time (410).
async fn route(
    State(state): State<AppState>,
    Path((disk, key)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    request: HeaderMap,
) -> Response {
    let not_found = || StatusCode::NOT_FOUND.into_response();
    let Ok(shared) = state.storage.shared() else {
        return not_found();
    };
    let Ok(driver) = shared.driver(&disk) else {
        return not_found();
    };
    if key::check_key(&key).is_err() {
        return not_found();
    }
    let Some(signed) = parse_query(query.as_deref().unwrap_or_default()) else {
        return not_found();
    };
    let Some(letter) = signed
        .mode
        .chars()
        .next()
        .filter(|_| signed.mode.len() == 1)
    else {
        return not_found();
    };
    let valid = mac(
        &shared.key,
        &disk,
        &key,
        signed.expires,
        letter,
        &signed.name,
    )
    .verify_slice(&signed.signature)
    .is_ok();
    if !valid {
        return not_found();
    }
    let Some(mode) = Mode::from_letter(&signed.mode, signed.name) else {
        return not_found();
    };
    let now = shared.table.clock().now().timestamp();
    if now >= signed.expires {
        return (
            StatusCode::GONE,
            [(header::CACHE_CONTROL, "no-store")],
            super::error::field_text(crate::i18n::key!("rwfw.storage.url_expired"), EXPIRED),
        )
            .into_response();
    }
    let cache = format!("private, max-age={}", signed.expires - now);
    match object_response(driver.as_ref(), &key, &mode, &request, &cache).await {
        Ok(response) => response,
        Err(StorageError::NotFound(_)) => not_found(),
        Err(error) => {
            shared.note_error(&disk, &error.to_string());
            tracing::warn!(target: TARGET, disk = %disk, "a file of the storage was not served: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_is_the_same_for_half_the_window_and_never_good_for_more() {
        let minutes = 60;
        let start = 1_800_000_000 - 1_800_000_000_i64.rem_euclid(1800);
        let first = expiry(start, minutes);
        assert_eq!(first, start + 3600);
        assert_eq!(expiry(start + 1799, minutes), first);
        assert_eq!(expiry(start + 1800, minutes), first + 1800);
        for now in [start, start + 1, start + 900, start + 1799] {
            let left = expiry(now, minutes) - now;
            assert!((1801..=3600).contains(&left), "{left}");
        }
    }

    #[test]
    fn the_minutes_are_clamped() {
        assert_eq!(expiry(0, 0), 60);
        assert_eq!(expiry(0, 20_000), 10_080 * 60);
    }

    #[test]
    fn the_query_takes_each_field_once() {
        let signed = parse_query("x=10&d=a&n=relat%C3%B3rio%20final.pdf&s=AAAA").unwrap();
        assert_eq!(signed.expires, 10);
        assert_eq!(signed.mode, "a");
        assert_eq!(signed.name, "relatório final.pdf");
        assert!(parse_query("x=10&d=a&s=AAAA&s=AAAA").is_none());
        assert!(parse_query("x=10&d=a&s=AAAA&z=1").is_none());
        assert!(parse_query("x=ten&d=a&s=AAAA").is_none());
        assert!(parse_query("d=a&s=AAAA").is_none());
        assert!(parse_query("").is_none());
    }

    #[test]
    fn the_signature_covers_every_field() {
        let secret = [7u8; 32];
        let base = mac(&secret, "files", "a/b.pdf", 10, 'a', "x.pdf")
            .finalize()
            .into_bytes();
        for other in [
            mac(&secret, "media", "a/b.pdf", 10, 'a', "x.pdf"),
            mac(&secret, "files", "a/c.pdf", 10, 'a', "x.pdf"),
            mac(&secret, "files", "a/b.pdf", 11, 'a', "x.pdf"),
            mac(&secret, "files", "a/b.pdf", 10, 'i', "x.pdf"),
            mac(&secret, "files", "a/b.pdf", 10, 'a', "y.pdf"),
            mac(&[8u8; 32], "files", "a/b.pdf", 10, 'a', "x.pdf"),
        ] {
            assert_ne!(other.finalize().into_bytes(), base);
        }
    }
}
