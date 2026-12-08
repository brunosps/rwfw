//! What a request leaves for the next page: a flash message, and the `errors` and `old` input of
//! a form that failed validation.
//!
//! The data lives in the `rwfw_flash` table, which the framework's own migration creates. The
//! `rwfw_flash` cookie carries only a random token, and the table keeps the token's SHA-256, as
//! `auth_sessions` does. The next page reads its row once and deletes it; a Turbo prefetch does
//! not. A visitor who has not signed in gets one too, so the login and sign-up forms keep what
//! was typed.
//!
//! The shared-props layer ([`crate::view::shared`]) does the work: it stores what a response
//! asks for ([`RedirectExt`](crate::view::RedirectExt) flash, a form's
//! [`AppError::Validation`](crate::error::AppError::Validation)) and hands the stored data to
//! the next page as the `flash`, `errors` and `old` props.

use std::collections::HashMap;

use axum::http::header::{ACCEPT, CONTENT_TYPE, HOST, REFERER};
use axum::http::{HeaderMap, Method, Uri};
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::view::shared::FlashData;

/// Cookie holding the token of the row the next page reads.
pub const FLASH_COOKIE: &str = "rwfw_flash";
/// Table holding the carried data, keyed by the SHA-256 of the cookie's token.
pub const FLASH_TABLE: &str = "rwfw_flash";
/// Form field naming the page to go back to after a validation error. Only a local path counts.
pub const BACK_FIELD: &str = "_back";
/// How long a row waits for the next page, in seconds.
pub const FLASH_TTL_SECONDS: i64 = 300;
/// Most bytes of `old` input kept for one form; the longest values go first.
pub const OLD_INPUT_LIMIT: usize = 64 * 1024;

/// Form fields never kept in `old`, besides any name with `password` in it.
const NEVER_KEPT: [&str; 3] = ["_csrf", "_method", BACK_FIELD];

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
    let backend = db.get_database_backend();
    let placeholder = |n| crate::sql::placeholder(backend, n);
    db.execute(Statement::from_sql_and_values(
        backend,
        format!(
            "DELETE FROM {FLASH_TABLE} WHERE expires_at < {}",
            placeholder(1)
        ),
        [crate::sql::now_iso().into()],
    ))
    .await?;

    let token = crate::csrf::generate_token();
    let sql = format!(
        "INSERT INTO {FLASH_TABLE} (id, data, expires_at) VALUES ({}, {}, {})",
        placeholder(1),
        placeholder(2),
        placeholder(3),
    );
    db.execute(Statement::from_sql_and_values(
        backend,
        sql,
        [
            crate::auth::session_token_hash(&token).into(),
            serde_json::to_string(carried)?.into(),
            crate::sql::now_plus_seconds_iso(FLASH_TTL_SECONDS).into(),
        ],
    ))
    .await?;
    Ok(token)
}

/// Read and delete the row of `token`. `None` when there is none, or it is past its time.
pub async fn take(db: &DatabaseConnection, token: &str) -> anyhow::Result<Option<Carried>> {
    let backend = db.get_database_backend();
    let sql = format!(
        "DELETE FROM {FLASH_TABLE} WHERE id = {} RETURNING data, expires_at",
        crate::sql::placeholder(backend, 1),
    );
    let Some(row) = db
        .query_one(Statement::from_sql_and_values(
            backend,
            sql,
            [crate::auth::session_token_hash(token).into()],
        ))
        .await?
    else {
        return Ok(None);
    };
    let data: String = row.try_get("", "data")?;
    let expires_at: String = row.try_get("", "expires_at")?;
    if expires_at <= crate::sql::now_iso() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&data)?))
}

/// The row of `token` without deleting it: what a test checks after a redirect. `None` when
/// there is none, or it is past its time.
#[cfg(feature = "testing")]
pub(crate) async fn peek(db: &DatabaseConnection, token: &str) -> anyhow::Result<Option<Carried>> {
    let backend = db.get_database_backend();
    let sql = format!(
        "SELECT data, expires_at FROM {FLASH_TABLE} WHERE id = {}",
        crate::sql::placeholder(backend, 1),
    );
    let Some(row) = db
        .query_one(Statement::from_sql_and_values(
            backend,
            sql,
            [crate::auth::session_token_hash(token).into()],
        ))
        .await?
    else {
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
    let backend = db.get_database_backend();
    db.query_one(Statement::from_string(
        backend,
        format!("SELECT 1 FROM {FLASH_TABLE} LIMIT 1"),
    ))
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

/// A request that gets JSON back: a path under `/api/`, a JSON body, or an `Accept` that asks
/// for JSON and not for HTML. Turbo's `Accept` names HTML, so its form posts are not.
pub(crate) fn wants_json(path: &str, headers: &HeaderMap) -> bool {
    if path == "/api" || path.starts_with("/api/") {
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
/// `password` in it, or one of `secret_fields` (`cpf` also covers `cliente[cpf]`). A repeated
/// field, or one named `x[]`, becomes a list. Past [`OLD_INPUT_LIMIT`] bytes the longest values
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

fn kept(name: &str, secret_fields: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    if NEVER_KEPT.contains(&lower.as_str()) || lower.contains("password") {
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
                ("cpf", "123"),
                ("cliente[cpf]", "123"),
                ("cnpj", "456"),
                ("email", "a@b.test"),
                ("name", "Ana"),
            ]),
            &secret,
        );
        assert!(dropped.is_empty());
        assert_eq!(
            Value::Object(old),
            serde_json::json!({ "email": "a@b.test", "name": "Ana" })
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
    async fn the_table_keeps_only_the_hash_of_the_token() {
        let db = sqlite().await;
        let token = store(&db, &sample()).await.unwrap();
        let row = db
            .query_one(Statement::from_string(
                db.get_database_backend(),
                format!("SELECT id FROM {FLASH_TABLE}"),
            ))
            .await
            .unwrap()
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
        let backend = db.get_database_backend();
        let expire = |token: &str| {
            Statement::from_sql_and_values(
                backend,
                format!(
                    "UPDATE {FLASH_TABLE} SET expires_at = '2000-01-01T00:00:00.000+00:00' WHERE id = {}",
                    crate::sql::placeholder(backend, 1)
                ),
                [crate::auth::session_token_hash(token).into()],
            )
        };
        let old = store(&db, &sample()).await.unwrap();
        db.execute(expire(&old)).await.unwrap();
        assert!(take(&db, &old).await.unwrap().is_none());

        let stale = store(&db, &sample()).await.unwrap();
        db.execute(expire(&stale)).await.unwrap();
        store(&db, &sample()).await.unwrap();
        let count = db
            .query_one(Statement::from_string(
                backend,
                format!("SELECT COUNT(*) AS n FROM {FLASH_TABLE}"),
            ))
            .await
            .unwrap()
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
