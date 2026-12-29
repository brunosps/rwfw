//! What a request leaves for the next page: a flash message, and the `errors` and `old` input of
//! a form that failed validation.
//!
//! The data lives in the `rwfw_flash` table, which the framework's own migration creates. The
//! `rwfw_flash` cookie carries only a random token, and the table keeps the token's SHA-256, as
//! `auth_sessions` does. The next page reads its row once; a Turbo prefetch does not. A page that
//! shows a row does not delete it: it binds the row to the render (a random key
//! the page's `<rwfw-stream>` carries) and to the session for [`SHOWN_TTL_SECONDS`], so the
//! stream's refresh shows the same flash again. The next `store` deletes the rows past their time.
//! A visitor who has not signed in gets one too, so the login and sign-up forms keep what
//! was typed.
//!
//! The shared-props layer ([`crate::view::shared`]) does the work: it stores what a response
//! asks for ([`RedirectExt`](crate::view::RedirectExt) flash, a form's
//! [`AppError::Validation`](crate::error::AppError::Validation)) and hands the stored data to
//! the next page as the `flash`, `errors` and `old` props.

use std::collections::HashMap;

use axum::http::header::{ACCEPT, CONTENT_TYPE, HOST, REFERER};
use axum::http::{HeaderMap, Method, Uri};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::sql;
use crate::view::shared::FlashData;

/// Cookie holding the token of the row the next page reads.
pub const FLASH_COOKIE: &str = "rwfw_flash";
/// Table holding the carried data, keyed by the SHA-256 of the cookie's token.
pub const FLASH_TABLE: &str = "rwfw_flash";
/// Form field naming the page to go back to after a validation error. Only a local path counts.
pub const BACK_FIELD: &str = "_back";
/// How long a row waits for the next page, in seconds.
pub const FLASH_TTL_SECONDS: i64 = 300;
/// How long a row a page showed stays for that page's refreshes, in seconds.
pub const SHOWN_TTL_SECONDS: i64 = 120;
/// Most bytes of `old` input kept for one form; the longest values go first.
pub const OLD_INPUT_LIMIT: usize = 64 * 1024;

/// Form fields never kept in `old`, besides a [secret name](secret_name). The last one is the
/// code of the second step (mod-auth).
const NEVER_KEPT: [&str; 4] = ["_csrf", "_method", BACK_FIELD, "one_time_code"];

/// The data one request leaves for the next page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Carried {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash: Option<FlashData>,
    /// Every message of every field, as `AppError::Validation` has them.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub errors: HashMap<String, Vec<String>>,
    /// The submitted form fields, as text; a repeated field (or `name[]`) is a list.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub old: Map<String, Value>,
}

/// Response extension: a flash message the shared-props layer stores for the next page.
#[derive(Debug, Clone)]
pub(crate) struct PendingFlash(pub FlashData);

/// Store `carried` for the next page and return the token for the cookie. Rows past their time
/// are deleted on the way.
pub async fn store(db: &DatabaseConnection, carried: &Carried) -> anyhow::Result<String> {
    let now = crate::sql::now_iso();
    sql!("DELETE FROM {FLASH_TABLE:raw} WHERE expires_at < {now}")
        .execute(db)
        .await?;

    let token = crate::csrf::generate_token();
    let id = crate::auth::session_token_hash(&token);
    let data = serde_json::to_string(carried)?;
    let expires_at = crate::sql::now_plus_seconds_iso(FLASH_TTL_SECONDS);
    sql!(
        "INSERT INTO {FLASH_TABLE:raw} (id, data, expires_at) VALUES ({id}, {data}, {expires_at})"
    )
    .execute(db)
    .await?;
    Ok(token)
}

/// Read and delete the row of `token`. `None` when there is none, or it is past its time.
pub async fn take(db: &DatabaseConnection, token: &str) -> anyhow::Result<Option<Carried>> {
    let id = crate::auth::session_token_hash(token);
    let row = sql!("DELETE FROM {FLASH_TABLE:raw} WHERE id = {id} RETURNING data, expires_at")
        .optional(db)
        .await?;
    read(row)
}

/// The row of `token` without deleting it: what a test checks after a redirect. `None` when
/// there is none, or it is past its time. A row a page already showed is not "left for the next
/// page", so it does not count.
#[cfg(feature = "testing")]
pub(crate) async fn peek(db: &DatabaseConnection, token: &str) -> anyhow::Result<Option<Carried>> {
    let id = crate::auth::session_token_hash(token);
    let row =
        sql!("SELECT data, expires_at FROM {FLASH_TABLE:raw} WHERE id = {id} AND shown_at IS NULL")
            .optional(db)
            .await?;
    read(row)
}

/// A row no page has shown yet, read and left in place (R37): the page marks it with
/// [`mark_shown`] once the response is a 2xx.
pub(crate) struct Fresh {
    /// The row's id: the hash of the cookie's token.
    pub id: String,
    pub carried: Carried,
}

/// The row of `token` that no page has shown, in its time. Nothing is changed.
pub(crate) async fn read_fresh(
    db: &DatabaseConnection,
    token: &str,
) -> anyhow::Result<Option<Fresh>> {
    let id = crate::auth::session_token_hash(token);
    let now = crate::sql::now_iso();
    let row = sql!(
        "SELECT data, expires_at FROM {FLASH_TABLE:raw} \
         WHERE id = {id} AND shown_at IS NULL AND expires_at > {now}"
    )
    .optional(db)
    .await?;
    Ok(read(row)?.map(|carried| Fresh { id, carried }))
}

/// The row a page showed, found by the key its `<rwfw-stream>` carries, for the same session
/// and in its time. Nothing is changed.
pub(crate) async fn read_shown(
    db: &DatabaseConnection,
    key: &str,
    session: &str,
) -> anyhow::Result<Option<Carried>> {
    let shown_key = crate::auth::session_token_hash(key);
    let now = crate::sql::now_iso();
    let row = sql!(
        "SELECT data, expires_at FROM {FLASH_TABLE:raw} \
         WHERE shown_key = {shown_key} AND shown_session = {session} AND expires_at > {now}"
    )
    .optional(db)
    .await?;
    read(row)
}

/// Bind the row `id` to the render that showed it: `key` (hashed here) and `session`, for
/// [`SHOWN_TTL_SECONDS`]. Only a row nobody marked yet changes, so two pages never share one.
pub(crate) async fn mark_shown(
    db: &DatabaseConnection,
    id: &str,
    key: &str,
    session: &str,
) -> anyhow::Result<()> {
    let shown_key = crate::auth::session_token_hash(key);
    let now = crate::sql::now_iso();
    let expires_at = crate::sql::now_plus_seconds_iso(SHOWN_TTL_SECONDS);
    sql!(
        "UPDATE {FLASH_TABLE:raw} SET shown_key = {shown_key}, shown_session = {session}, \
         shown_at = {now}, expires_at = {expires_at} WHERE id = {id} AND shown_at IS NULL"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// A fresh key for one render of a page with a flash: 32 random bytes, base64url.
pub(crate) fn new_key() -> String {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// What binds a shown row to a browser: the hash of the `rwfw_session` cookie, or an empty
/// text without one. Signing in or out changes it.
pub(crate) fn session_of(headers: &HeaderMap) -> String {
    crate::auth::extract_session_token(headers)
        .filter(|token| !token.is_empty())
        .map(|token| crate::auth::session_token_hash(&token))
        .unwrap_or_default()
}

/// The data of a row still in its time.
fn read(row: Option<sea_orm::QueryResult>) -> anyhow::Result<Option<Carried>> {
    let Some(row) = row else {
        return Ok(None);
    };
    let data: String = row.try_get("", "data")?;
    let expires_at: String = row.try_get("", "expires_at")?;
    if expires_at <= crate::sql::now_iso() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&data)?))
}

/// Whether the `rwfw_flash` table can be read: the core migration has run.
pub async fn table_ready(db: &DatabaseConnection) -> bool {
    sql!("SELECT 1 FROM {FLASH_TABLE:raw} LIMIT 1")
        .optional(db)
        .await
        .is_ok()
}

pub(crate) fn cookie(token: &str, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{FLASH_COOKIE}={token}; Path=/; Max-Age={FLASH_TTL_SECONDS}; SameSite=Lax; HttpOnly{secure}"
    )
}

pub(crate) fn expired_cookie() -> String {
    format!("{FLASH_COOKIE}=; Path=/; Max-Age=0; SameSite=Lax; HttpOnly")
}

/// The refresh of a live page (`stream.js`): a GET of the page that never takes the flash from
/// the cookie, since the flash may be the answer to a form sent from another tab. With the key
/// of the render in `X-Rwfw-Flash`, it shows again what that page showed.
pub(crate) fn is_stream_refresh(headers: &HeaderMap) -> bool {
    headers.contains_key("x-rwfw-refresh")
}

/// The key the refresh sends in `X-Rwfw-Flash`: what the page's `<rwfw-stream flash="…">` carries.
pub(crate) fn refresh_key(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-rwfw-flash")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|key| !key.is_empty() && key.len() <= 128)
        .map(str::to_string)
}

/// A Turbo prefetch (or a browser's) leaves the row for the page itself.
pub(crate) fn is_prefetch(headers: &HeaderMap) -> bool {
    ["x-sec-purpose", "sec-purpose", "purpose"]
        .iter()
        .any(|name| {
            headers
                .get(*name)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("prefetch"))
        })
}

/// The media type of the body, lowercase, without parameters.
pub(crate) fn content_type(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(CONTENT_TYPE)?.to_str().ok()?;
    let mime = value.split(';').next()?.trim().to_ascii_lowercase();
    (!mime.is_empty()).then_some(mime)
}

/// A request that gets JSON back: a path under `/api/`, a JSON body, an `Accept` that asks for
/// JSON and not for HTML, or a `Bearer` in an app with API tokens. Turbo's `Accept` names HTML, so its form posts are not.
pub fn wants_json(path: &str, headers: &HeaderMap) -> bool {
    if path == "/api" || path.starts_with("/api/") {
        return true;
    }
    if crate::api_tokens::door::came_with_bearer(headers) {
        return true;
    }
    if content_type(headers)
        .is_some_and(|mime| mime == "application/json" || mime.ends_with("+json"))
    {
        return true;
    }
    let accept = headers
        .get(ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    accept.contains("json") && !accept.contains("html")
}

/// A form posted from a page: not GET or HEAD, a form body, and HTML wanted back. Its
/// validation errors go back to the page instead of a 422.
pub(crate) fn is_html_form(method: &Method, path: &str, headers: &HeaderMap) -> bool {
    let form_body = content_type(headers).is_some_and(|mime| {
        mime == "application/x-www-form-urlencoded" || mime == "multipart/form-data"
    });
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
        && form_body
        && !wants_json(path, headers)
}

/// The page a form goes back to: its `_back` field when that is a local path, else the
/// `Referer` when it comes from this app, else `/`.
pub(crate) fn back_url(
    headers: &HeaderMap,
    form: &[(String, String)],
    app_url: Option<&str>,
) -> String {
    if let Some(back) = form
        .iter()
        .find(|(name, _)| name == BACK_FIELD)
        .and_then(|(_, value)| local_path(value))
    {
        return back;
    }
    if let Some(back) = headers
        .get(REFERER)
        .and_then(|value| value.to_str().ok())
        .and_then(|referer| same_origin_path(referer, headers, app_url))
    {
        return back;
    }
    "/".to_string()
}

/// `value` when it is a path in this app: it starts with one `/`, names no scheme and has only
/// visible ASCII, so it is a valid `Location`.
pub fn local_path(value: &str) -> Option<String> {
    let value = value.trim();
    let local = value.starts_with('/')
        && !value.starts_with("//")
        && !value.starts_with("/\\")
        && !value.contains("://")
        && value.bytes().all(|byte| (0x21..0x7f).contains(&byte));
    local.then(|| value.to_string())
}

fn same_origin_path(referer: &str, headers: &HeaderMap, app_url: Option<&str>) -> Option<String> {
    let uri: Uri = referer.parse().ok()?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return None;
    }
    let authority = uri.authority()?.as_str();
    let host = headers.get(HOST).and_then(|value| value.to_str().ok());
    let app = app_url
        .and_then(|url| url.parse::<Uri>().ok())
        .and_then(|url| {
            url.authority()
                .map(|authority| authority.as_str().to_string())
        });
    let same = host.is_some_and(|host| host.eq_ignore_ascii_case(authority))
        || app.is_some_and(|app| app.eq_ignore_ascii_case(authority));
    if !same {
        return None;
    }
    local_path(uri.path_and_query().map_or("/", |path| path.as_str()))
}

/// The form fields worth giving back: never `_csrf`, `_method`, `_back`, a name with
/// `password` in it or with the word `secret`, or one of `secret_fields` (`cpf` also covers
/// `cliente[cpf]`). A repeated field, or one named `x[]`, becomes a list. Past [`OLD_INPUT_LIMIT`] bytes the longest values
/// are left out; their names come back as the second value.
pub(crate) fn old_input(
    pairs: &[(String, String)],
    secret_fields: &[String],
) -> (Map<String, Value>, Vec<String>) {
    let mut old = Map::new();
    for (name, value) in pairs {
        if !kept(name, secret_fields) {
            continue;
        }
        match old.get_mut(name) {
            Some(Value::Array(values)) => values.push(Value::String(value.clone())),
            Some(existing) => {
                let first = existing.take();
                *existing = Value::Array(vec![first, Value::String(value.clone())]);
            }
            None => {
                let value = Value::String(value.clone());
                let value = if name.ends_with("[]") {
                    Value::Array(vec![value])
                } else {
                    value
                };
                old.insert(name.clone(), value);
            }
        }
    }
    let dropped = fit(&mut old, OLD_INPUT_LIMIT);
    (old, dropped)
}

/// Whether a field is a secret by its name, in lower case: `password` anywhere, or a word that is
/// or ends in `secret`, such as `client_secret` and `clientsecret`, also before a `key` or a number
/// (`secretKey`, `secret1`). `secretaria` is not one.
fn secret_name(lower: &str) -> bool {
    lower.contains("password")
        || lower
            .split(|c: char| !c.is_alphanumeric())
            .map(|word| word.trim_end_matches(char::is_numeric))
            .map(|word| word.strip_suffix("key").unwrap_or(word))
            .any(|word| word.ends_with("secret") || word.ends_with("secrets"))
}

fn kept(name: &str, secret_fields: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    if NEVER_KEPT.contains(&lower.as_str()) || secret_name(&lower) {
        return false;
    }
    let base = lower.strip_suffix("[]").unwrap_or(&lower);
    let key = match base
        .strip_suffix(']')
        .and_then(|rest| rest.rsplit_once('['))
    {
        Some((_, key)) => key,
        None => base,
    };
    !secret_fields
        .iter()
        .any(|secret| secret.trim().eq_ignore_ascii_case(key))
}

/// Leave out the longest values until the JSON of `old` fits in `limit` bytes.
fn fit(old: &mut Map<String, Value>, limit: usize) -> Vec<String> {
    let size = |name: &String, value: &Value| name.len() + value.to_string().len() + 4;
    let mut sizes: Vec<(String, usize)> = old
        .iter()
        .map(|(name, value)| (name.clone(), size(name, value)))
        .collect();
    let mut total: usize = 2 + sizes.iter().map(|(_, size)| size).sum::<usize>();
    sizes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut dropped = Vec::new();
    for (name, size) in sizes {
        if total <= limit {
            break;
        }
        old.remove(&name);
        total -= size;
        dropped.push(name);
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    const TURBO_ACCEPT: &str = "text/vnd.turbo-stream.html, text/html, application/xhtml+xml";
    const FORM: &str = "application/x-www-form-urlencoded";

    #[test]
    fn back_prefers_the_field_then_the_referer_then_the_root() {
        let page = headers(&[
            ("host", "app.test"),
            ("referer", "http://app.test/blog/posts/new?draft=1"),
        ]);
        assert_eq!(
            back_url(&page, &form(&[("_back", "/blog/posts/7/edit")]), None),
            "/blog/posts/7/edit"
        );
        assert_eq!(
            back_url(&page, &form(&[("title", "x")]), None),
            "/blog/posts/new?draft=1"
        );
        assert_eq!(back_url(&headers(&[("host", "app.test")]), &[], None), "/");
    }

    #[test]
    fn back_refuses_another_origin() {
        for back in [
            "//evil.test/x",
            "https://evil.test/x",
            "/\\evil.test",
            "javascript:alert(1)",
            "/a b",
            "/caf\u{e9}",
        ] {
            assert_eq!(local_path(back), None, "{back}");
        }
        let other = headers(&[("host", "app.test"), ("referer", "https://evil.test/blog")]);
        assert_eq!(
            back_url(&other, &form(&[("_back", "//evil.test")]), None),
            "/"
        );
        let userinfo = headers(&[
            ("host", "app.test"),
            ("referer", "https://app.test@evil.test/x"),
        ]);
        assert_eq!(back_url(&userinfo, &[], None), "/");
    }

    #[test]
    fn back_accepts_the_referer_of_the_public_url() {
        let proxied = headers(&[
            ("host", "127.0.0.1:3000"),
            ("referer", "https://app.example.com/contact"),
        ]);
        assert_eq!(
            back_url(&proxied, &[], Some("https://app.example.com")),
            "/contact"
        );
        assert_eq!(back_url(&proxied, &[], None), "/");
    }

    #[test]
    fn turbo_form_posts_are_html_and_api_calls_are_json() {
        let turbo = headers(&[("accept", TURBO_ACCEPT), ("content-type", FORM)]);
        assert!(is_html_form(&Method::POST, "/blog/posts", &turbo));
        assert!(is_html_form(&Method::PUT, "/blog/posts/1", &turbo));
        assert!(!is_html_form(&Method::GET, "/blog/posts", &turbo));
        assert!(!is_html_form(&Method::POST, "/api/blog/posts", &turbo));

        let multipart = headers(&[("content-type", "multipart/form-data; boundary=x")]);
        assert!(is_html_form(&Method::POST, "/files", &multipart));

        let json_body = headers(&[("content-type", "application/json")]);
        assert!(wants_json("/blog/posts", &json_body));
        assert!(!is_html_form(&Method::POST, "/blog/posts", &json_body));

        let json_accept = headers(&[("accept", "application/json"), ("content-type", FORM)]);
        assert!(!is_html_form(&Method::POST, "/blog/posts", &json_accept));
        assert!(wants_json("/api", &HeaderMap::new()));
        assert!(!wants_json("/apiary", &HeaderMap::new()));
    }

    #[test]
    fn old_input_keeps_no_secret() {
        let secret = vec!["cpf".to_string(), "CNPJ".to_string()];
        let (old, dropped) = old_input(
            &form(&[
                ("_csrf", "t"),
                ("_method", "put"),
                ("_back", "/x"),
                ("password", "p"),
                ("password_confirmation", "p"),
                ("current_password", "p"),
                ("user[newPassword]", "p"),
                ("client_secret", "s3cret"),
                ("idp[clientSecret]", "s3cret"),
                ("clientSecretKey", "s3cret"),
                ("secret1", "s3cret"),
                ("secret", "s3cret"),
                ("cpf", "123"),
                ("cliente[cpf]", "123"),
                ("cnpj", "456"),
                ("email", "a@b.test"),
                ("name", "Ana"),
                ("secretaria", "Saúde"),
            ]),
            &secret,
        );
        assert!(dropped.is_empty());
        assert_eq!(
            Value::Object(old),
            serde_json::json!({ "email": "a@b.test", "name": "Ana", "secretaria": "Saúde" })
        );
    }

    #[test]
    fn old_input_lists_repeated_fields() {
        let (old, _) = old_input(
            &form(&[
                ("tags", "a"),
                ("tags", "b"),
                ("roles[]", "admin"),
                ("tags", "c"),
            ]),
            &[],
        );
        assert_eq!(
            Value::Object(old),
            serde_json::json!({ "tags": ["a", "b", "c"], "roles[]": ["admin"] })
        );
    }

    #[test]
    fn old_input_leaves_out_the_longest_values_past_the_limit() {
        let body = "x".repeat(OLD_INPUT_LIMIT);
        let notes = "y".repeat(1000);
        let (old, dropped) = old_input(
            &form(&[("title", "Hello"), ("body", &body), ("notes", &notes)]),
            &[],
        );
        assert_eq!(dropped, vec!["body".to_string()]);
        assert_eq!(old["title"], "Hello");
        assert_eq!(old["notes"], Value::String(notes));
        assert!(serde_json::to_string(&old).unwrap().len() <= OLD_INPUT_LIMIT);

        let many: Vec<(String, String)> = (0..20_000)
            .map(|n| (format!("f{n}"), "v".repeat(10)))
            .collect();
        let (old, dropped) = old_input(&many, &[]);
        assert!(!dropped.is_empty());
        assert!(serde_json::to_string(&old).unwrap().len() <= OLD_INPUT_LIMIT);
    }

    #[test]
    fn prefetch_is_recognised() {
        assert!(is_prefetch(&headers(&[("x-sec-purpose", "prefetch")])));
        assert!(is_prefetch(&headers(&[(
            "sec-purpose",
            "prefetch;prerender"
        )])));
        assert!(!is_prefetch(&headers(&[("accept", "text/html")])));
    }

    async fn sqlite() -> DatabaseConnection {
        migrated(crate::db::connect_url("sqlite::memory:").await.unwrap()).await
    }

    async fn migrated(db: DatabaseConnection) -> DatabaseConnection {
        crate::migration::run_module_migrations(
            &db,
            crate::migration::CORE_MIGRATIONS_MODULE,
            crate::migration::core_migrations(),
        )
        .await
        .unwrap();
        db
    }

    fn sample() -> Carried {
        Carried {
            flash: None,
            errors: HashMap::from([("title".to_string(), vec!["Title is required".to_string()])]),
            old: serde_json::from_value(serde_json::json!({ "body": "draft" })).unwrap(),
        }
    }

    #[tokio::test]
    async fn a_row_is_read_once() {
        let db = sqlite().await;
        assert!(table_ready(&db).await);
        let token = store(&db, &sample()).await.unwrap();
        let carried = take(&db, &token).await.unwrap().unwrap();
        assert_eq!(carried.errors["title"], vec!["Title is required"]);
        assert_eq!(carried.old["body"], "draft");
        assert!(take(&db, &token).await.unwrap().is_none());
        assert!(take(&db, "not-a-token").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_shown_row_is_found_by_its_key_and_session_only() {
        let db = sqlite().await;
        let token = store(&db, &sample()).await.unwrap();
        let fresh = read_fresh(&db, &token).await.unwrap().unwrap();
        assert_eq!(fresh.carried.old["body"], "draft");
        // Reading changes nothing.
        assert!(read_fresh(&db, &token).await.unwrap().is_some());
        assert!(read_shown(&db, "k", "s").await.unwrap().is_none());

        let key = new_key();
        assert_eq!(key.len(), 43);
        assert_ne!(key, new_key());
        mark_shown(&db, &fresh.id, &key, "s").await.unwrap();
        // Shown: not fresh any more, not `peek`ed, found by the key of its session.
        assert!(read_fresh(&db, &token).await.unwrap().is_none());
        #[cfg(feature = "testing")]
        assert!(peek(&db, &token).await.unwrap().is_none());
        assert!(read_shown(&db, &key, "s").await.unwrap().is_some());
        assert!(read_shown(&db, &key, "other").await.unwrap().is_none());
        assert!(read_shown(&db, "other", "s").await.unwrap().is_none());
        // A second mark finds nothing to change: the first render keeps the row.
        mark_shown(&db, &fresh.id, "second", "s").await.unwrap();
        assert!(read_shown(&db, "second", "s").await.unwrap().is_none());
        assert!(read_shown(&db, &key, "s").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn the_table_keeps_only_the_hash_of_the_token() {
        let db = sqlite().await;
        let token = store(&db, &sample()).await.unwrap();
        let row = sql!("SELECT id FROM {FLASH_TABLE:raw}")
            .one(&db)
            .await
            .unwrap();
        let id: String = row.try_get("", "id").unwrap();
        assert_ne!(id, token);
        assert_eq!(id, crate::auth::session_token_hash(&token));
        let cookie = cookie(&token, true);
        assert!(cookie.starts_with(&format!("{FLASH_COOKIE}={token};")));
        assert!(cookie.contains("HttpOnly") && cookie.contains("Secure"));
        assert!(!cookie.contains("draft"));
    }

    #[tokio::test]
    async fn a_row_past_its_time_is_not_served_and_goes_away() {
        let db = sqlite().await;
        let expire = |token: &str| {
            let id = crate::auth::session_token_hash(token);
            sql!(
                "UPDATE {FLASH_TABLE:raw} SET expires_at = '2000-01-01T00:00:00.000+00:00' \
                 WHERE id = {id}"
            )
        };
        let old = store(&db, &sample()).await.unwrap();
        expire(&old).execute(&db).await.unwrap();
        assert!(take(&db, &old).await.unwrap().is_none());

        let stale = store(&db, &sample()).await.unwrap();
        expire(&stale).execute(&db).await.unwrap();
        store(&db, &sample()).await.unwrap();
        let count = sql!("SELECT COUNT(*) AS n FROM {FLASH_TABLE:raw}")
            .one(&db)
            .await
            .unwrap();
        assert_eq!(count.try_get::<i64>("", "n").unwrap(), 1);
    }

    #[tokio::test]
    async fn without_the_migration_the_table_is_not_ready() {
        let db = crate::db::connect_url("sqlite::memory:").await.unwrap();
        assert!(!table_ready(&db).await);
        assert!(store(&db, &sample()).await.is_err());
    }

    /// The same round trip on Postgres, when `RWFW_TEST_DATABASE_URL` names one.
    #[tokio::test]
    async fn a_row_is_read_once_on_postgres() {
        let Ok(url) = std::env::var("RWFW_TEST_DATABASE_URL") else {
            return;
        };
        if !url.starts_with("postgres") {
            return;
        }
        let db = migrated(crate::db::connect_url(&url).await.unwrap()).await;
        assert!(table_ready(&db).await);
        let token = store(&db, &sample()).await.unwrap();
        let carried = take(&db, &token).await.unwrap().unwrap();
        assert_eq!(carried.old["body"], "draft");
        assert!(take(&db, &token).await.unwrap().is_none());
    }
}
