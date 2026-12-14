use crate::error::AppError;
use crate::sql::{Sql, sql};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use sea_orm::{ConnectionTrait, DatabaseConnection};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

pub const SESSION_COOKIE: &str = "rwfw_session";

/// What `auth_sessions.token` stores for a session cookie: the SHA-256 of the
/// cookie value, in lowercase hex. The cookie value itself never reaches the
/// database, so a copy of the table cannot be replayed as a cookie.
///
/// Apps that write `auth_sessions` rows themselves must store this value.
///
/// ```
/// assert_eq!(
///     rwfw_core::auth::session_token_hash("abc"),
///     "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
/// );
/// ```
pub fn session_token_hash(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[derive(Debug, Clone, Serialize)]
pub struct Permission {
    pub name: &'static str,
    pub description: &'static str,
}

impl Permission {
    pub const fn new(name: &'static str, description: &'static str) -> Self {
        Self { name, description }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StoredPermission {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StoredRole {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnsureAdminUserReport {
    pub user_id: uuid::Uuid,
    pub email: String,
    pub created: bool,
    pub password_updated: bool,
    pub role_assigned: bool,
}

#[derive(Debug, Clone)]
pub struct EnsureAdminUserInput<'a> {
    pub name: &'a str,
    pub email: &'a str,
    pub password: &'a str,
    pub update_password: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CurrentUser {
    pub id: uuid::Uuid,
    pub name: String,
    pub email: String,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
}

impl CurrentUser {
    pub fn can(&self, permission: &str) -> bool {
        self.roles.iter().any(|role| role == "admin")
            || self
                .permissions
                .iter()
                .any(|existing| existing == permission)
    }

    pub fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|existing| existing == role)
    }
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    let hash = argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("Failed to hash password: {}", e))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> anyhow::Result<bool> {
    let parsed =
        PasswordHash::new(hash).map_err(|e| anyhow::anyhow!("Invalid password hash: {}", e))?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

/// [`verify_password`] off the async runtime. An Argon2 check allocates 19 MiB and takes tens of
/// milliseconds: it runs on the blocking pool, at most one per CPU at a time. With more than
/// 4 × CPUs waiting, it answers [`AppError::Unavailable`] (503, `Retry-After: 1`) instead of
/// queueing without end. A hash that does not parse is an internal error.
pub async fn verify_password_async(password: &str, hash: &str) -> Result<bool, AppError> {
    let (password, hash) = (password.to_owned(), hash.to_owned());
    hashing(move || verify_password(&password, &hash)).await
}

/// [`hash_password`] off the async runtime, as [`verify_password_async`].
pub async fn hash_password_async(password: &str) -> Result<String, AppError> {
    let password = password.to_owned();
    hashing(move || hash_password(&password)).await
}

/// The password hashes of the process: one running per CPU, and at most 4 × CPUs waiting.
struct Hashing {
    running: Arc<tokio::sync::Semaphore>,
    waiting: AtomicUsize,
    max_waiting: usize,
}

static HASHING: LazyLock<Hashing> = LazyLock::new(|| {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    Hashing {
        running: Arc::new(tokio::sync::Semaphore::new(cpus)),
        waiting: AtomicUsize::new(0),
        max_waiting: 4 * cpus,
    }
});

/// One waiting hash, counted until it runs or its caller goes away.
struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn hashing<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, AppError> {
    let hashing = &*HASHING;
    let waiting = Waiting(&hashing.waiting);
    if hashing.waiting.fetch_add(1, Ordering::SeqCst) >= hashing.max_waiting {
        return Err(AppError::Unavailable {
            retry_after: Some(std::time::Duration::from_secs(1)),
        });
    }
    let permit = Arc::clone(&hashing.running)
        .acquire_owned()
        .await
        .expect("the semaphore is never closed");
    drop(waiting);
    // The permit goes with the work: a caller that goes away leaves the CPU busy until it ends.
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    {
        Ok(result) => result.map_err(AppError::Internal),
        Err(error) => Err(AppError::Internal(anyhow::anyhow!(
            "the password hash did not finish: {error}"
        ))),
    }
}

impl<S> axum::extract::FromRequestParts<S> for CurrentUser
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<CurrentUser>()
            .cloned()
            .ok_or_else(|| Redirect::to("/auth/login").into_response())
    }
}

pub async fn create_session(
    db: &DatabaseConnection,
    user_id: uuid::Uuid,
    ttl_seconds: i64,
    oidc_provider: Option<&str>,
    id_token: Option<&str>,
) -> anyhow::Result<String> {
    let token = generate_session_token();
    let ttl_seconds = ttl_seconds.max(60);
    let expires_at = Sql::time(crate::clock::now() + chrono::Duration::seconds(ttl_seconds));
    // The row keeps only the hash of the token; the token itself goes back to the caller for
    // the cookie. The OIDC columns are NULL for password logins and carry the provider name and
    // the raw id_token for SSO logins.
    let token_hash = session_token_hash(&token);
    sql!(
        "INSERT INTO auth_sessions (user_id, token, expires_at, oidc_provider, id_token) \
         VALUES ({user_id}, {token_hash}, {expires_at}, {oidc_provider}, {id_token})"
    )
    .execute(db)
    .await?;
    Ok(token)
}

/// Read the OIDC provider name + raw id_token stored for a session. Both are
/// present only for SSO logins; returns `None` for password sessions. Used to
/// drive RP-initiated logout against the IdP.
pub async fn session_oidc(
    db: &DatabaseConnection,
    token: &str,
) -> anyhow::Result<Option<(String, String)>> {
    let token_hash = session_token_hash(token);
    let Some(row) = sql!(
        "SELECT oidc_provider, id_token FROM auth_sessions WHERE token = {token_hash} LIMIT 1"
    )
    .optional(db)
    .await?
    else {
        return Ok(None);
    };
    let provider: Option<String> = row.try_get("", "oidc_provider")?;
    let id_token: Option<String> = row.try_get("", "id_token")?;
    Ok(match (provider, id_token) {
        (Some(provider), Some(id_token)) => Some((provider, id_token)),
        _ => None,
    })
}

pub async fn delete_session(db: &DatabaseConnection, token: &str) -> anyhow::Result<()> {
    let token_hash = session_token_hash(token);
    sql!("DELETE FROM auth_sessions WHERE token = {token_hash}")
        .execute(db)
        .await?;
    Ok(())
}

pub async fn find_current_user(
    db: &DatabaseConnection,
    token: &str,
) -> anyhow::Result<Option<CurrentUser>> {
    // The session token comes from the request cookie (attacker-controlled). Only its hash is
    // compared, so a value copied from the table does not work as a cookie.
    let token_hash = session_token_hash(token);
    let now = Sql::now();
    let row = sql!(
        "SELECT u.id, u.name, u.email \
         FROM auth_sessions s \
         JOIN auth_users u ON u.id = s.user_id \
         WHERE s.token = {token_hash} AND s.expires_at > {now} \
         LIMIT 1"
    )
    .optional(db)
    .await?;
    current_user(db, row).await
}

/// Carrega o `CurrentUser` a partir do id, sem passar por sessao.
///
/// Existe para quem ja autenticou por outro meio e tem o id em maos: token de
/// dispositivo, chave de API, job de fundo. Sem isso, cada consumidor reescreve
/// SELECT contra `auth_users`, `auth_roles` e `auth_user_roles` — tabelas que
/// pertencem ao mod-auth. Foi o que aconteceu no neodrive, cujo `mod-sync`
/// reimplementou `load_roles` linha a linha.
///
/// Duplicar esse SQL nao e so repeticao: no dia em que o formato de papeis mudar
/// (papel por escopo, permissao negativa, soft-delete de usuario), o consumidor
/// que copiou continua respondendo com o modelo velho e ninguem percebe, porque
/// ele responde — apenas errado.
///
/// Devolve `None` se o usuario nao existe. Autenticar e trabalho de quem chama:
/// esta funcao nao valida credencial nenhuma, so materializa o usuario.
pub async fn find_user_by_id(
    db: &DatabaseConnection,
    user_id: uuid::Uuid,
) -> anyhow::Result<Option<CurrentUser>> {
    let row = sql!("SELECT u.id, u.name, u.email FROM auth_users u WHERE u.id = {user_id} LIMIT 1")
        .optional(db)
        .await?;
    current_user(db, row).await
}

/// The `CurrentUser` of a row with `id`, `name` and `email`, with roles and permissions.
async fn current_user(
    db: &DatabaseConnection,
    row: Option<sea_orm::QueryResult>,
) -> anyhow::Result<Option<CurrentUser>> {
    let Some(row) = row else {
        return Ok(None);
    };
    let id: uuid::Uuid = row.try_get("", "id")?;
    let roles = load_roles(db, id).await?;
    let permissions = load_permissions(db, id).await?;
    Ok(Some(CurrentUser {
        id,
        name: row.try_get("", "name")?,
        email: row.try_get("", "email")?,
        roles,
        permissions,
    }))
}

pub async fn user_has_permission(
    db: &DatabaseConnection,
    user_id: uuid::Uuid,
    permission: &str,
) -> anyhow::Result<bool> {
    let row = sql!(
        "SELECT 1 \
         FROM auth_user_roles ur \
         JOIN auth_role_permissions rp ON rp.role_id = ur.role_id \
         JOIN auth_permissions p ON p.id = rp.permission_id \
         WHERE ur.user_id = {user_id} AND p.name = {permission} \
         LIMIT 1"
    )
    .optional(db)
    .await?;
    Ok(row.is_some())
}

pub async fn ensure_permissions(
    db: &DatabaseConnection,
    module: &str,
    permissions: &[Permission],
) -> anyhow::Result<()> {
    for permission in permissions {
        let description = if permission.description.is_empty() {
            format!("{} permission from {module}", permission.name)
        } else {
            permission.description.to_string()
        };
        let name = permission.name;
        let now = Sql::now();
        sql!(
            "INSERT INTO auth_permissions (name, description) \
             VALUES ({name}, {description}) \
             ON CONFLICT (name) DO UPDATE SET \
                 description = EXCLUDED.description, \
                 updated_at = {now}"
        )
        .execute(db)
        .await?;
    }

    Ok(())
}

pub async fn ensure_role(
    db: &DatabaseConnection,
    role: &str,
    description: &str,
) -> anyhow::Result<()> {
    let now = Sql::now();
    sql!(
        "INSERT INTO auth_roles (name, description) \
         VALUES ({role}, {description}) \
         ON CONFLICT (name) DO UPDATE SET \
             description = EXCLUDED.description, \
             updated_at = {now}"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn rbac_tables_available(db: &DatabaseConnection) -> anyhow::Result<bool> {
    Ok(table_exists(db, "auth", "roles").await?
        && table_exists(db, "auth", "permissions").await?
        && table_exists(db, "auth", "user_roles").await?
        && table_exists(db, "auth", "role_permissions").await?)
}

pub async fn ensure_admin_user(
    db: &DatabaseConnection,
    input: EnsureAdminUserInput<'_>,
) -> anyhow::Result<EnsureAdminUserReport> {
    let name = input.name.trim();
    let email = input.email.trim();

    if name.is_empty() {
        anyhow::bail!("Admin name is required");
    }
    if email.is_empty() {
        anyhow::bail!("Admin email is required");
    }
    if input.password.len() < 8 {
        anyhow::bail!("Admin password must be at least 8 characters");
    }

    ensure_role(db, "admin", "Full framework administrator").await?;

    let password_hash = hash_password(input.password)?;
    let existing = find_user_id_by_email(db, email).await?;

    let now = Sql::now();
    let (user_id, created, password_updated) = if let Some(user_id) = existing {
        if input.update_password {
            sql!(
                "UPDATE auth_users \
                 SET name = {name}, password_hash = {password_hash}, updated_at = {now} \
                 WHERE id = {user_id}"
            )
            .execute(db)
            .await?;
        } else {
            sql!("UPDATE auth_users SET name = {name}, updated_at = {now} WHERE id = {user_id}")
                .execute(db)
                .await?;
        }
        (user_id, false, input.update_password)
    } else {
        let user_id = uuid::Uuid::new_v4();
        sql!(
            "INSERT INTO auth_users (id, name, email, password_hash, created_at, updated_at) \
             VALUES ({user_id}, {name}, {email}, {password_hash}, {now}, {now})"
        )
        .execute(db)
        .await?;
        (user_id, true, true)
    };

    let had_role = user_has_role(db, user_id, "admin").await?;
    assign_role(db, user_id, "admin").await?;

    Ok(EnsureAdminUserReport {
        user_id,
        email: email.to_string(),
        created,
        password_updated,
        role_assigned: !had_role,
    })
}

pub async fn list_permissions(db: &DatabaseConnection) -> anyhow::Result<Vec<StoredPermission>> {
    let rows = sql!("SELECT name, description FROM auth_permissions ORDER BY name")
        .all(db)
        .await?;

    rows.into_iter()
        .map(|row| {
            Ok(StoredPermission {
                name: row.try_get("", "name")?,
                description: row.try_get("", "description")?,
            })
        })
        .collect()
}

pub async fn list_roles(db: &DatabaseConnection) -> anyhow::Result<Vec<StoredRole>> {
    let rows = sql!("SELECT name, description FROM auth_roles ORDER BY name")
        .all(db)
        .await?;

    rows.into_iter()
        .map(|row| {
            Ok(StoredRole {
                name: row.try_get("", "name")?,
                description: row.try_get("", "description")?,
            })
        })
        .collect()
}

pub async fn grant_permission_to_role(
    db: &DatabaseConnection,
    role: &str,
    permission: &str,
) -> anyhow::Result<()> {
    if !role_exists(db, role).await? {
        anyhow::bail!("Role not found: {role}");
    }
    if !permission_exists(db, permission).await? {
        anyhow::bail!("Permission not found: {permission}");
    }

    sql!(
        "INSERT INTO auth_role_permissions (role_id, permission_id) \
         SELECT r.id, p.id \
         FROM auth_roles r \
         JOIN auth_permissions p ON p.name = {permission} \
         WHERE r.name = {role} \
         ON CONFLICT DO NOTHING"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn assign_role(
    db: &DatabaseConnection,
    user_id: uuid::Uuid,
    role: &str,
) -> anyhow::Result<()> {
    sql!(
        "INSERT INTO auth_user_roles (user_id, role_id) \
         SELECT {user_id}, id FROM auth_roles WHERE name = {role} \
         ON CONFLICT DO NOTHING"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn assign_role_by_email(
    db: &DatabaseConnection,
    email: &str,
    role: &str,
) -> anyhow::Result<()> {
    if !role_exists(db, role).await? {
        anyhow::bail!("Role not found: {role}");
    }
    if !user_email_exists(db, email).await? {
        anyhow::bail!("User not found: {email}");
    }

    sql!(
        "INSERT INTO auth_user_roles (user_id, role_id) \
         SELECT u.id, r.id \
         FROM auth_users u \
         JOIN auth_roles r ON r.name = {role} \
         WHERE u.email = {email} \
         ON CONFLICT DO NOTHING"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn user_count(db: &DatabaseConnection) -> anyhow::Result<u64> {
    let row = sql!("SELECT CAST(COUNT(*) AS BIGINT) AS count FROM auth_users")
        .one(db)
        .await?;
    let count: i64 = row.try_get("", "count")?;
    Ok(count as u64)
}

pub async fn require_permission(
    State(state): State<crate::app::AppState>,
    mut request: Request,
    next: Next,
    permission: &'static str,
) -> Response {
    let current_user = resolve_current_user(&state.db, &mut request).await;

    let Some(user) = current_user else {
        return Redirect::to("/auth/login").into_response();
    };

    if user.roles.iter().any(|role| role == "admin")
        || user
            .permissions
            .iter()
            .any(|existing| existing == permission)
    {
        request.extensions_mut().insert(user);
        return next.run(request).await;
    }

    (
        axum::http::StatusCode::FORBIDDEN,
        axum::Json(serde_json::json!({ "error": "Forbidden" })),
    )
        .into_response()
}

pub async fn require_auth(
    State(state): State<crate::app::AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let current_user = resolve_current_user(&state.db, &mut request).await;

    let Some(user) = current_user else {
        return Redirect::to("/auth/login").into_response();
    };

    request.extensions_mut().insert(user);
    next.run(request).await
}

pub fn extract_session_token(headers: &axum::http::HeaderMap) -> Option<String> {
    let cookie_header = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    parse_cookie(cookie_header, SESSION_COOKIE).map(str::to_string)
}

pub fn session_cookie(token: &str, ttl_seconds: i64, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        token,
        ttl_seconds.max(60),
        secure
    )
}

pub fn expired_session_cookie() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

pub fn append_set_cookie(response: &mut axum::response::Response, cookie: String) {
    match axum::http::HeaderValue::from_str(&cookie) {
        Ok(value) => {
            response
                .headers_mut()
                .append(axum::http::header::SET_COOKIE, value);
        }
        Err(error) => {
            tracing::warn!(error = %error, "Failed to create Set-Cookie header");
        }
    }
}

async fn load_roles(db: &DatabaseConnection, user_id: uuid::Uuid) -> anyhow::Result<Vec<String>> {
    let rows = sql!(
        "SELECT r.name \
         FROM auth_roles r \
         JOIN auth_user_roles ur ON ur.role_id = r.id \
         WHERE ur.user_id = {user_id} \
         ORDER BY r.name"
    )
    .all(db)
    .await?;

    rows.into_iter()
        .map(|row| row.try_get("", "name").map_err(Into::into))
        .collect()
}

pub(crate) async fn role_exists(db: &DatabaseConnection, role: &str) -> anyhow::Result<bool> {
    let row = sql!("SELECT 1 FROM auth_roles WHERE name = {role} LIMIT 1")
        .optional(db)
        .await?;
    Ok(row.is_some())
}

async fn user_has_role(
    db: &DatabaseConnection,
    user_id: uuid::Uuid,
    role: &str,
) -> anyhow::Result<bool> {
    let row = sql!(
        "SELECT 1 \
         FROM auth_user_roles ur \
         JOIN auth_roles r ON r.id = ur.role_id \
         WHERE ur.user_id = {user_id} AND r.name = {role} \
         LIMIT 1"
    )
    .optional(db)
    .await?;
    Ok(row.is_some())
}

async fn table_exists(db: &DatabaseConnection, schema: &str, table: &str) -> anyhow::Result<bool> {
    // Tables are uniformly named `<schema>_<table>` on both backends.
    let physical = format!("{schema}_{table}");
    let query = match db.get_database_backend() {
        sea_orm::DatabaseBackend::Sqlite => {
            sql!("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = {physical} LIMIT 1")
        }
        _ => sql!("SELECT 1 FROM information_schema.tables WHERE table_name = {physical} LIMIT 1"),
    };
    Ok(query.optional(db).await?.is_some())
}

async fn permission_exists(db: &DatabaseConnection, permission: &str) -> anyhow::Result<bool> {
    let row = sql!("SELECT 1 FROM auth_permissions WHERE name = {permission} LIMIT 1")
        .optional(db)
        .await?;
    Ok(row.is_some())
}

async fn find_user_id_by_email(
    db: &DatabaseConnection,
    email: &str,
) -> anyhow::Result<Option<uuid::Uuid>> {
    let row = sql!("SELECT id FROM auth_users WHERE email = {email} LIMIT 1")
        .optional(db)
        .await?;
    Ok(row.map(|row| row.try_get("", "id")).transpose()?)
}

async fn user_email_exists(db: &DatabaseConnection, email: &str) -> anyhow::Result<bool> {
    let row = sql!("SELECT 1 FROM auth_users WHERE email = {email} LIMIT 1")
        .optional(db)
        .await?;
    Ok(row.is_some())
}

async fn resolve_current_user(
    db: &DatabaseConnection,
    request: &mut Request,
) -> Option<CurrentUser> {
    if let Some(user) = request.extensions().get::<CurrentUser>().cloned() {
        return Some(user);
    }

    let Some(token) = extract_session_token(request.headers()) else {
        return None;
    };

    match find_current_user(db, &token).await {
        Ok(user) => user,
        Err(error) => {
            tracing::warn!(error = %error, "Failed to resolve current user");
            None
        }
    }
}

async fn load_permissions(
    db: &DatabaseConnection,
    user_id: uuid::Uuid,
) -> anyhow::Result<Vec<String>> {
    let rows = sql!(
        "SELECT DISTINCT p.name \
         FROM auth_permissions p \
         JOIN auth_role_permissions rp ON rp.permission_id = p.id \
         JOIN auth_user_roles ur ON ur.role_id = rp.role_id \
         WHERE ur.user_id = {user_id} \
         ORDER BY p.name"
    )
    .all(db)
    .await?;

    rows.into_iter()
        .map(|row| row.try_get("", "name").map_err(Into::into))
        .collect()
}

fn generate_session_token() -> String {
    let first = uuid::Uuid::new_v4().simple();
    let second = uuid::Uuid::new_v4().simple();
    format!("{first}{second}")
}

fn parse_cookie<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    cookie_header.split(';').find_map(|cookie| {
        let (key, value) = cookie.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

// Runs against in-memory SQLite.
#[cfg(all(test, feature = "sqlite"))]
mod find_user_by_id_tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database};

    /// Schema copiado das migrations do mod-auth (variantes `.sqlite.sql`).
    /// Se elas mudarem e este teste continuar verde, e sinal de que a copia
    /// envelheceu — exatamente o problema que `find_user_by_id` existe para
    /// evitar do lado dos consumidores.
    const SCHEMA: &[&str] = &[
        "CREATE TABLE auth_users (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, \
         email TEXT NOT NULL UNIQUE, password_hash TEXT)",
        "CREATE TABLE auth_roles (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL UNIQUE)",
        "CREATE TABLE auth_permissions (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL UNIQUE)",
        "CREATE TABLE auth_user_roles (user_id TEXT NOT NULL, role_id TEXT NOT NULL, \
         PRIMARY KEY (user_id, role_id))",
        "CREATE TABLE auth_role_permissions (role_id TEXT NOT NULL, permission_id TEXT NOT NULL, \
         PRIMARY KEY (role_id, permission_id))",
    ];

    async fn banco_com_usuario() -> (DatabaseConnection, uuid::Uuid) {
        let db = Database::connect("sqlite::memory:").await.expect("sqlite");
        for ddl in SCHEMA {
            db.execute_unprepared(ddl).await.expect("ddl");
        }

        let user_id = uuid::Uuid::new_v4();
        let role_id = uuid::Uuid::new_v4();
        let outro_role = uuid::Uuid::new_v4();
        let perm_a = uuid::Uuid::new_v4();
        let perm_b = uuid::Uuid::new_v4();

        // Os ids vão como parâmetro, como a produção grava: no SQLite o `sqlx` codifica `Uuid`
        // como BLOB, e um id escrito como texto não casaria com o mesmo id ligado.
        for query in [
            sql!(
                "INSERT INTO auth_users (id, name, email) \
                 VALUES ({user_id}, 'Bruno', 'bruno@example.com')"
            ),
            sql!("INSERT INTO auth_roles (id, name) VALUES ({role_id}, 'editor')"),
            sql!("INSERT INTO auth_roles (id, name) VALUES ({outro_role}, 'admin')"),
            sql!("INSERT INTO auth_permissions (id, name) VALUES ({perm_a}, 'sync:read')"),
            sql!("INSERT INTO auth_permissions (id, name) VALUES ({perm_b}, 'sync:write')"),
            sql!("INSERT INTO auth_user_roles (user_id, role_id) VALUES ({user_id}, {role_id})"),
            sql!("INSERT INTO auth_user_roles (user_id, role_id) VALUES ({user_id}, {outro_role})"),
            sql!(
                "INSERT INTO auth_role_permissions (role_id, permission_id) \
                 VALUES ({role_id}, {perm_a})"
            ),
            sql!(
                "INSERT INTO auth_role_permissions (role_id, permission_id) \
                 VALUES ({outro_role}, {perm_b})"
            ),
            // Mesma permissao por DOIS papeis: o DISTINCT do load_permissions
            // precisa colapsar, senao o consumidor recebe duplicata.
            sql!(
                "INSERT INTO auth_role_permissions (role_id, permission_id) \
                 VALUES ({outro_role}, {perm_a})"
            ),
        ] {
            query.execute(&db).await.expect("seed");
        }

        (db, user_id)
    }

    #[tokio::test]
    async fn materializa_usuario_com_papeis_e_permissoes() {
        let (db, user_id) = banco_com_usuario().await;

        let user = find_user_by_id(&db, user_id)
            .await
            .expect("consulta")
            .expect("usuario existe");

        assert_eq!(user.id, user_id);
        assert_eq!(user.email, "bruno@example.com");
        assert_eq!(
            user.roles,
            vec!["admin".to_string(), "editor".to_string()],
            "papeis vem ordenados por nome, como em find_current_user"
        );
        assert_eq!(
            user.permissions,
            vec!["sync:read".to_string(), "sync:write".to_string()],
            "permissao concedida por dois papeis nao pode aparecer duplicada"
        );
    }

    #[tokio::test]
    async fn usuario_inexistente_devolve_none_em_vez_de_erro() {
        let (db, _) = banco_com_usuario().await;

        let achado = find_user_by_id(&db, uuid::Uuid::new_v4())
            .await
            .expect("id desconhecido e resposta valida, nao falha");

        assert!(achado.is_none());
    }

    #[tokio::test]
    async fn usuario_sem_papel_vem_com_listas_vazias_e_sem_poder() {
        let (db, _) = banco_com_usuario().await;
        let orfao = uuid::Uuid::new_v4();
        sql!(
            "INSERT INTO auth_users (id, name, email) \
             VALUES ({orfao}, 'Sem Papel', 'orfao@example.com')"
        )
        .execute(&db)
        .await
        .expect("seed");

        let user = find_user_by_id(&db, orfao)
            .await
            .expect("consulta")
            .expect("usuario existe");

        assert!(user.roles.is_empty());
        assert!(user.permissions.is_empty());
        assert!(
            !user.can("sync:read"),
            "sem papel nao pode nada — fail-closed"
        );
    }

    /// O contrato que torna `find_user_by_id` substituivel pelo caminho de sessao:
    /// os dois precisam materializar o MESMO usuario. Se divergirem, um consumidor
    /// autenticado por token de dispositivo teria autorizacao diferente de um
    /// autenticado por cookie.
    #[tokio::test]
    async fn concorda_com_find_current_user_para_o_mesmo_usuario() {
        let (db, user_id) = banco_com_usuario().await;
        db.execute_unprepared(
            "CREATE TABLE auth_sessions (token TEXT PRIMARY KEY NOT NULL, user_id TEXT NOT NULL, \
             expires_at TEXT NOT NULL)",
        )
        .await
        .expect("ddl");
        let token_hash = session_token_hash("tok");
        sql!(
            "INSERT INTO auth_sessions (token, user_id, expires_at) \
             VALUES ({token_hash}, {user_id}, '2999-01-01T00:00:00.000Z')"
        )
        .execute(&db)
        .await
        .expect("seed");

        let por_id = find_user_by_id(&db, user_id)
            .await
            .expect("id")
            .expect("achou");
        let por_sessao = find_current_user(&db, "tok")
            .await
            .expect("sessao")
            .expect("achou");

        assert_eq!(por_id.id, por_sessao.id);
        assert_eq!(por_id.name, por_sessao.name);
        assert_eq!(por_id.email, por_sessao.email);
        assert_eq!(por_id.roles, por_sessao.roles);
        assert_eq!(por_id.permissions, por_sessao.permissions);
    }

    /// S01: o banco guarda so o hash do token. Quem copia a tabela e usa o valor
    /// guardado como cookie nao entra; o token do cookie entra; o logout apaga a
    /// linha pelo hash.
    #[tokio::test]
    async fn sessao_guarda_so_o_hash_do_token() {
        let (db, user_id) = banco_com_usuario().await;
        db.execute_unprepared(
            "CREATE TABLE auth_sessions (token TEXT PRIMARY KEY NOT NULL, user_id TEXT NOT NULL, \
             expires_at TEXT NOT NULL, oidc_provider TEXT, id_token TEXT)",
        )
        .await
        .expect("ddl");

        let token = create_session(&db, user_id, 3600, Some("kc"), Some("id.tok"))
            .await
            .expect("cria sessao");
        let guardado: String = sql!("SELECT token FROM auth_sessions")
            .one(&db)
            .await
            .expect("select")
            .try_get("", "token")
            .expect("token");

        assert_eq!(guardado, session_token_hash(&token));
        assert_ne!(guardado, token);
        assert!(
            find_current_user(&db, &token)
                .await
                .expect("cookie")
                .is_some()
        );
        assert!(
            find_current_user(&db, &guardado)
                .await
                .expect("copia do banco")
                .is_none(),
            "o valor guardado no banco nao pode servir de cookie"
        );
        assert_eq!(
            session_oidc(&db, &token).await.expect("oidc"),
            Some(("kc".to_string(), "id.tok".to_string()))
        );
        assert_eq!(session_oidc(&db, &guardado).await.expect("oidc"), None);

        delete_session(&db, &guardado)
            .await
            .expect("delete pela copia");
        assert!(
            find_current_user(&db, &token)
                .await
                .expect("cookie")
                .is_some()
        );
        delete_session(&db, &token).await.expect("logout");
        assert!(
            find_current_user(&db, &token)
                .await
                .expect("cookie")
                .is_none()
        );
    }
}

#[cfg(test)]
mod session_token_hash_tests {
    use super::session_token_hash;

    #[test]
    fn hex_minusculo_do_sha256_dos_bytes_do_token() {
        // Vetores do FIPS 180-2; o mesmo `sha256_hex(token.as_bytes())` do Coffrebox.
        assert_eq!(
            session_token_hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            session_token_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
