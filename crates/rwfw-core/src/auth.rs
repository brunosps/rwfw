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

mod confirmed;
mod second_factor;

pub(crate) use confirmed::AskConfirmation;
pub use confirmed::{CONFIRM_PATH, Confirmed, confirm_session};
pub use second_factor::{
    BLOCKED_PATH, CODE_PATH, HALF_TTL, HalfSession, Owes, SETUP_PATH, SecondFactorRules,
};
pub(crate) use second_factor::{go, leaves_alone};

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

/// The signed-in user, as the request sees it. In `auth.email_confirmation: required`, a user
/// without a confirmed email is not a `CurrentUser` but a [`PendingUser`].
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct CurrentUser {
    pub id: uuid::Uuid,
    pub name: String,
    pub email: String,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
    /// `auth_users.email_verified_at` is set: someone proved the mailbox.
    pub email_verified: bool,
    /// How the session of this request started (`auth_sessions.auth_method`): `password`,
    /// `email_link`, `sso`.. as `mod_auth::entry::Method` writes it, or `other` from an app's own
    /// [`create_session`]. `None` without a session, or for one of before the column.
    #[serde(skip_serializing)]
    pub auth_method: Option<String>,
    /// When the session of this request started: how long ago its owner proved who they are.
    /// `None` as in `auth_method`.
    #[serde(skip_serializing)]
    pub authenticated_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The session of the request. Only reading one fills it, so a user the code built, or read by
    /// its id, has none and does not manage API tokens.
    #[serde(skip_serializing)]
    session: Option<SessionRef>,
    /// Why [`admit`] refused this user, when it was for the second factor.
    #[serde(skip_serializing)]
    owes: Option<Owes>,
}

/// The hash of a session's token, as `auth_sessions` keeps it, and what its row says of the second
/// step and of the confirmation.
#[derive(Clone)]
pub(crate) struct SessionRef {
    hash: String,
    steps: Option<std::sync::Arc<second_factor::Steps>>,
}

impl SessionRef {
    pub(crate) fn hash(&self) -> &str {
        &self.hash
    }

    pub(crate) fn steps(&self) -> Option<&second_factor::Steps> {
        self.steps.as_deref()
    }
}

impl std::fmt::Debug for SessionRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionRef(..)")
    }
}

impl CurrentUser {
    /// A user with a confirmed email, no roles and no permissions: for tests and for code that
    /// builds the user itself (then [`admit`] it).
    pub fn new(id: uuid::Uuid, name: impl Into<String>, email: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            email: email.into(),
            roles: Vec::new(),
            permissions: Vec::new(),
            email_verified: true,
            auth_method: None,
            authenticated_at: None,
            session: None,
            owes: None,
        }
    }

    pub(crate) fn session(&self) -> Option<&SessionRef> {
        self.session.as_ref()
    }

    /// The account has a second factor, and this session passed it: a session that did not has no
    /// `CurrentUser`. `false` for a user without a session.
    pub fn has_second_factor(&self) -> bool {
        self.steps().is_some_and(|steps| steps.account_has)
    }

    /// Whether the person of this session confirmed that it is them in the last `ttl`, as
    /// [`Confirmed`] asks: for a page that shows what the action needs.
    pub fn confirmed_within(&self, ttl: std::time::Duration) -> bool {
        self.steps()
            .and_then(|steps| steps.confirmed_at)
            .is_some_and(|at| second_factor::within(at, crate::clock::now(), ttl))
    }

    fn steps(&self) -> Option<&second_factor::Steps> {
        self.session.as_ref().and_then(SessionRef::steps)
    }

    /// Whether the rules ask a second factor of who has this session, and it passed none. Only of
    /// a session: a job, an API token and a device's credential read the person by the id.
    fn owes_setup(&self, rules: &SecondFactorRules) -> bool {
        self.steps()
            .is_some_and(|steps| !steps.passed && rules.obliges(&self.roles))
    }

    pub fn roles<S: Into<String>>(mut self, roles: impl IntoIterator<Item = S>) -> Self {
        self.roles = roles.into_iter().map(Into::into).collect();
        self
    }

    pub fn permissions<S: Into<String>>(
        mut self,
        permissions: impl IntoIterator<Item = S>,
    ) -> Self {
        self.permissions = permissions.into_iter().map(Into::into).collect();
        self
    }

    pub fn verified(mut self, verified: bool) -> Self {
        self.email_verified = verified;
        self
    }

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

/// A signed-in user who still has to confirm the email, in `auth.email_confirmation:
/// required`: the request has no [`CurrentUser`], so everything that reads one sees nobody.
/// The pages of the confirmation take [`SignedIn`].
#[derive(Debug, Clone)]
pub struct PendingUser(pub CurrentUser);

impl PendingUser {
    /// What is missing: a second factor the rules ask for, or the confirmation of the email.
    pub(crate) fn owes_second_factor(&self) -> bool {
        self.0.owes == Some(Owes::Setup)
    }

    /// The answer to this user, for a guard of the app's own: a 303 to the page that solves it, or
    /// a 403 with its code (`email_not_confirmed`, `second_factor_setup_required`) to a request
    /// that wants JSON (or `json`).
    pub fn refusal(&self, path: &str, headers: &axum::http::HeaderMap, json: bool) -> Response {
        if !self.owes_second_factor() {
            return pending_refusal(path, headers, json);
        }
        if json || crate::flash::wants_json(path, headers) {
            Owes::Setup.error().into_response()
        } else {
            second_factor::go(Owes::Setup.path(), None)
        }
    }
}

/// `auth.email_confirmation`: what a user without a confirmed email may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailConfirmation {
    /// Sign-in and sign-up as before; the mark is still written by whoever proves the mailbox.
    #[default]
    Off,
    /// Sign-up sends a link; [`Verified`] refuses who has not opened it.
    Optional,
    /// The account is created by the link, and a user without the mark is a [`PendingUser`].
    Required,
}

impl EmailConfirmation {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "off" | "false" => Some(Self::Off),
            "optional" => Some(Self::Optional),
            "required" => Some(Self::Required),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Optional => "optional",
            Self::Required => "required",
        }
    }
}

/// The rule of `auth.email_confirmation` for a user that code built itself (a device token, an
/// API key, [`find_user_by_id`]): in `required`, a user without a confirmed email is pending. And
/// the rule of `auth.second_factor` for the user of a session: who has to have a second factor and
/// passed none is pending too. Answer with [`PendingUser::refusal`].
pub fn admit(user: CurrentUser, state: &crate::app::AppState) -> Result<CurrentUser, PendingUser> {
    let mut user = admit_in(user, state.email_confirmation())?;
    if user.owes_setup(state.second_factor()) {
        user.owes = Some(Owes::Setup);
        return Err(PendingUser(user));
    }
    Ok(user)
}

pub(crate) fn admit_in(
    user: CurrentUser,
    mode: EmailConfirmation,
) -> Result<CurrentUser, PendingUser> {
    if mode == EmailConfirmation::Required && !user.email_verified {
        Err(PendingUser(user))
    } else {
        Ok(user)
    }
}

/// Where a pending user goes instead of the page.
pub(crate) const PENDING_PATH: &str = "/auth/email/pending";

/// Response extension of [`AppError::Unauthenticated`]: nobody is signed in, or (`pending`) the
/// user has to confirm the email. The shared-props layer turns the JSON answer into the redirect
/// of `#[input]` when the request is a browser's.
#[derive(Clone, Copy, Debug)]
pub struct SignInRequired {
    pub pending: bool,
}

/// The login page, coming back to the page the request came from.
pub(crate) fn login_redirect(headers: &axum::http::HeaderMap, app_url: Option<&str>) -> Response {
    login_redirect_to(&crate::flash::back_url(headers, &[], app_url))
}

/// Response extension of a redirect to the login: the routes of the guests (`authz::Guests`) send
/// to their own page instead.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LoginRedirect;

/// The login page, coming back to `back`, a path of this app.
pub(crate) fn login_redirect_to(back: &str) -> Response {
    let query = serde_urlencoded::to_string([("return_to", back)]).unwrap_or_default();
    to_login(&format!("/auth/login?{query}"))
}

fn to_login(page: &str) -> Response {
    let mut response = refused(Redirect::to(page).into_response());
    response.extensions_mut().insert(LoginRedirect);
    response
}

/// The 403 of a user without a confirmed email, with the body `Authz` gives. It is not the
/// `AppError`'s whole response: that one carries [`SignInRequired`], which would send a browser to
/// the confirmation's page, and in `off` there is none.
fn not_confirmed() -> Response {
    let (status, body, _) = crate::error::AppError::Unauthenticated { pending: true }.parts();
    (status, axum::Json(body)).into_response()
}

/// The answer to a pending user ([`PendingUser`]) where a confirmed one is needed: a 303 to the
/// confirmation's page, or the 403 `email_not_confirmed` of [`AppError::Unauthenticated`] to a
/// request that wants JSON (or `json`: a precognitive one). For a guard of the app's own.
///
/// [`AppError::Unauthenticated`]: crate::error::AppError::Unauthenticated
pub fn pending_refusal(path: &str, headers: &axum::http::HeaderMap, json: bool) -> Response {
    refused(if json || crate::flash::wants_json(path, headers) {
        not_confirmed()
    } else {
        axum::http::Response::builder()
            .status(axum::http::StatusCode::SEE_OTHER)
            .header(axum::http::header::LOCATION, PENDING_PATH)
            .body(axum::body::Body::empty())
            .map(IntoResponse::into_response)
            .unwrap_or_else(|_| Redirect::to(PENDING_PATH).into_response())
    })
}

/// The answer of a user who has to sign in: a 303 to `/auth/login`, marked as a refusal, so
/// that `verify_authorized` does not take it for a route that forgot to check. For a guard of the
/// app's own too: with it, a program that sent a `Bearer` gets a 401 and not the login page, in an
/// app with API tokens (R35).
pub fn sign_in_redirect() -> Response {
    to_login("/auth/login")
}

/// `response` marked [`Refused`](crate::authz::Refused): an answer that refuses, whatever its
/// status.
pub(crate) fn refused(mut response: Response) -> Response {
    response.extensions_mut().insert(crate::authz::Refused);
    response
}

/// Any signed-in user, with or without a confirmed email: the pages of the confirmation, of the
/// change of email, and the logout.
#[derive(Debug, Clone)]
pub struct SignedIn(pub CurrentUser);

impl<S> axum::extract::FromRequestParts<S> for SignedIn
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if let Some(user) = parts.extensions.get::<CurrentUser>() {
            return Ok(SignedIn(user.clone()));
        }
        if let Some(PendingUser(user)) = parts.extensions.get::<PendingUser>() {
            return Ok(SignedIn(user.clone()));
        }
        Err(sign_in_redirect())
    }
}

/// A signed-in user with a confirmed email. Without the mark, in `optional` or `required`, a
/// 303 to the confirmation's page (or a 403 `email_not_confirmed` in JSON); in `off`, where that
/// page does not exist, a 403. Do not use it with `off`.
#[derive(Debug, Clone)]
pub struct Verified(pub CurrentUser);

impl<S> axum::extract::FromRequestParts<S> for Verified
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let mode = parts
            .extensions
            .get::<EmailConfirmation>()
            .copied()
            .unwrap_or_default();
        let user = match parts.extensions.get::<CurrentUser>() {
            Some(user) => user.clone(),
            None if parts.extensions.get::<PendingUser>().is_some() => {
                return Err(pending_refusal(parts.uri.path(), &parts.headers, false));
            }
            None => return Err(sign_in_redirect()),
        };
        if user.email_verified {
            return Ok(Verified(user));
        }
        if mode == EmailConfirmation::Off {
            return Err(not_confirmed());
        }
        Err(pending_refusal(parts.uri.path(), &parts.headers, false))
    }
}

/// A new secret for a link: 32 bytes of the system's generator, base64url without padding (43
/// characters). Store only its [`token_hash`].
pub fn random_token() -> String {
    use argon2::password_hash::rand_core::RngCore;
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes)
}

/// What the database keeps of a [`random_token`]: its SHA-256 in lowercase hex.
pub fn token_hash(token: &str) -> String {
    session_token_hash(token)
}

/// A keyed digest of `value` under `name`, as the rate limits store their sensitive keys: the
/// HMAC of a subkey of `RWFW_SECRET_KEY` (its SHA-256 without one), base64url. What a job
/// keeps in the clear, such as a throttle key of an email, goes through it.
pub fn keyed_hash(config: &crate::config::AppConfig, name: &str, value: &str) -> String {
    let subkey = config
        .secret_key()
        .map(|secret| crate::limits::subkey(&secret));
    crate::limits::stored_key(name, value, true, subkey.as_ref())
}

/// The canonical form of an email, the one rule for finding an account by its address: the
/// ends trimmed, the domain in ASCII by IDNA (punycode), then ASCII lower case.
///
/// ```
/// use rwfw_core::auth::email_key;
/// assert_eq!(email_key("  Ana@Example.COM "), "ana@example.com");
/// assert_eq!(email_key("ana@bücher.de"), "ana@xn--bcher-kva.de");
/// ```
pub fn email_key(email: &str) -> String {
    let email = email.trim();
    let canonical = match email.rsplit_once('@') {
        Some((local, domain)) => match idna::domain_to_ascii(domain) {
            Ok(ascii) if !ascii.is_empty() => format!("{local}@{ascii}"),
            _ => email.to_string(),
        },
        None => email.to_string(),
    };
    canonical.to_ascii_lowercase()
}

/// The email as it is stored: the ends trimmed, the domain in its canonical form (ASCII by
/// IDNA, lower case) and the local part as typed.
pub fn email_to_store(email: &str) -> String {
    let email = email.trim();
    match email.rsplit_once('@') {
        Some((local, domain)) => match idna::domain_to_ascii(domain) {
            Ok(ascii) if !ascii.is_empty() => format!("{local}@{}", ascii.to_ascii_lowercase()),
            _ => email.to_string(),
        },
        None => email.to_string(),
    }
}

/// The accounts whose email has the canonical form of `email`: the SQL finds the candidates by
/// `lower(email)`, through its index, and the key decides. With more than one, only the one
/// whose email is exactly `email`; without it, none, with a `warn`.
pub async fn find_user_id_by_email_key(
    db: &impl ConnectionTrait,
    email: &str,
) -> anyhow::Result<Option<uuid::Uuid>> {
    let typed = email.trim().to_string();
    let matching = users_with_email_key(db, &typed).await?;
    match matching.len() {
        0 => Ok(None),
        1 => Ok(Some(matching[0].0)),
        _ => {
            if let Some((id, _)) = matching.iter().find(|(_, stored)| *stored == typed) {
                return Ok(Some(*id));
            }
            tracing::warn!(
                accounts = matching.len(),
                "two or more accounts have the same email in its canonical form and none is the \
                 address as typed: none is used (see UPGRADING for the query that finds them)"
            );
            Ok(None)
        }
    }
}

/// Every account whose email has the canonical form of `email`, with its stored email.
pub async fn users_with_email_key(
    db: &impl ConnectionTrait,
    email: &str,
) -> anyhow::Result<Vec<(uuid::Uuid, String)>> {
    let typed = email.trim().to_string();
    let key = email_key(&typed);
    let rows = sql!(
        "SELECT id, email FROM auth_users \
         WHERE lower(email) = lower({typed}) OR lower(email) = {key}"
    )
    .all(db)
    .await?;
    let mut matching = Vec::new();
    for row in rows {
        let id: uuid::Uuid = row.try_get("", "id")?;
        let stored: String = row.try_get("", "email")?;
        if email_key(&stored) == key {
            matching.push((id, stored));
        }
    }
    Ok(matching)
}

/// Sign out every session of `user_id` but the one of the token `keep` (a session cookie's
/// value): the rows of `auth_sessions`. The number deleted.
pub async fn revoke_sessions(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
    keep: Option<&str>,
) -> anyhow::Result<u64> {
    let result = match keep {
        Some(token) => {
            let kept = session_token_hash(token);
            sql!("DELETE FROM auth_sessions WHERE user_id = {user_id} AND token <> {kept}")
                .execute(db)
                .await?
        }
        None => {
            sql!("DELETE FROM auth_sessions WHERE user_id = {user_id}")
                .execute(db)
                .await?
        }
    };
    Ok(result)
}

/// When the user's credentials last changed for safety (a reset, a confirmation, a change of
/// email, its undo, a mark from SSO, a support command): an app that issues its own tokens
/// refuses those issued before. `None`: never, or no such user.
pub async fn credentials_changed_at(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
) -> anyhow::Result<Option<chrono::DateTime<chrono::Utc>>> {
    let Some(row) = sql!("SELECT credentials_changed_at FROM auth_users WHERE id = {user_id}")
        .optional(db)
        .await?
    else {
        return Ok(None);
    };
    Ok(crate::jobs::driver::get_time(
        &row,
        "credentials_changed_at",
    )?)
}

/// The boot's check: with `auth_users`, the core reads `email_verified_at`, which mod-auth's
/// migration 202612180001 adds, the two columns of the session that 202612250001 adds, those of the
/// second factor and the confirmation (202612260001 and 202612260002), and the block of an account
/// (202612270001). Without them every session would fail to load, or a block would fail when it is
/// needed. An app that makes these tables itself finds the SQL in UPGRADING. An app with accounts
/// and no `auth_sessions` has no session to load.
pub(crate) async fn check_columns(db: &DatabaseConnection) -> anyhow::Result<()> {
    if !table_exists(db, "auth", "users").await? {
        return Ok(());
    }
    let sessions = table_exists(db, "auth", "sessions").await?;
    for (table, column, migration) in [
        ("auth_users", "email_verified_at", "202612180001"),
        ("auth_sessions", "auth_method", "202612250001"),
        ("auth_sessions", "authenticated_at", "202612250001"),
        ("auth_sessions", "created_at", "202605060003"),
        ("auth_users", "second_factor_at", "202612260002"),
        ("auth_sessions", "second_factor_at", "202612260001"),
        ("auth_sessions", "confirmed_at", "202612260001"),
        ("auth_users", "blocked_at", "202612270001"),
        ("auth_users", "blocked_by", "202612270001"),
        ("auth_users", "blocked_reason", "202612270001"),
    ] {
        if table == "auth_sessions" && !sessions {
            continue;
        }
        let found = match db.get_database_backend() {
            sea_orm::DatabaseBackend::Sqlite => {
                sql!("SELECT 1 FROM pragma_table_info({table}) WHERE name = {column}")
            }
            _ => sql!(
                "SELECT 1 FROM information_schema.columns \
                 WHERE table_name = {table} AND column_name = {column} \
                   AND table_schema = ANY (current_schemas(false))"
            ),
        }
        .optional(db)
        .await?
        .is_some();
        if !found {
            anyhow::bail!(
                "the column {table}.{column} is missing: run migrate (mod-auth {migration}); an \
                 app that makes this table itself finds the SQL in docs/UPGRADING.md"
            );
        }
    }
    Ok(())
}

/// Write `credentials_changed_at = now` for `user_id`, in the caller's transaction.
pub async fn mark_credentials_changed(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
) -> anyhow::Result<()> {
    let now = Sql::now();
    sql!("UPDATE auth_users SET credentials_changed_at = {now} WHERE id = {user_id}")
        .execute(db)
        .await?;
    Ok(())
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
        if let Some(user) = parts.extensions.get::<CurrentUser>() {
            return Ok(user.clone());
        }
        if parts.extensions.get::<PendingUser>().is_some() {
            return Err(pending_refusal(parts.uri.path(), &parts.headers, false));
        }
        Err(sign_in_redirect())
    }
}

/// Make a session of `user_id` and give its token, for the cookie. The session says it started
/// by `other`: with mod-auth, sign in with `mod_auth::entry::enter`, which says how.
pub async fn create_session(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
    ttl_seconds: i64,
    oidc_provider: Option<&str>,
    id_token: Option<&str>,
) -> anyhow::Result<String> {
    create_session_by(db, user_id, ttl_seconds, "other", oidc_provider, id_token).await
}

/// What a session is made with, for [`create_session_with`].
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct NewSession<'a> {
    /// `auth_sessions.auth_method`.
    pub method: &'a str,
    pub oidc_provider: Option<&'a str>,
    pub id_token: Option<&'a str>,
    /// The sign-in proved who the person is, and counts as a confirmation ([`Confirmed`]).
    pub confirmed: bool,
}

impl<'a> NewSession<'a> {
    pub fn by(method: &'a str) -> Self {
        Self {
            method,
            ..Self::default()
        }
    }
}

/// [`create_session`], with how the user signed in (`auth_sessions.auth_method`).
pub async fn create_session_by(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
    ttl_seconds: i64,
    method: &str,
    oidc_provider: Option<&str>,
    id_token: Option<&str>,
) -> anyhow::Result<String> {
    let new = NewSession {
        oidc_provider,
        id_token,
        ..NewSession::by(method)
    };
    create_session_with(db, user_id, ttl_seconds, new).await
}

/// [`create_session`], with all that a way in may say of the session.
pub async fn create_session_with(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
    ttl_seconds: i64,
    new: NewSession<'_>,
) -> anyhow::Result<String> {
    let NewSession {
        method,
        oidc_provider,
        id_token,
        confirmed,
    } = new;
    let token = generate_session_token();
    let ttl_seconds = ttl_seconds.max(60);
    let now = crate::clock::now();
    let expires_at = Sql::time(now + chrono::Duration::seconds(ttl_seconds));
    let authenticated_at = Sql::time(now);
    // The row keeps only the hash of the token; the token itself goes back to the caller for
    // the cookie. The OIDC columns are NULL for password logins and carry the provider name and
    // the raw id_token for SSO logins.
    let token_hash = session_token_hash(&token);
    let confirmed_at = match confirmed {
        true => Sql::time(now),
        false => sql!("NULL"),
    };
    sql!(
        "INSERT INTO auth_sessions \
         (user_id, token, expires_at, auth_method, authenticated_at, oidc_provider, id_token, \
         confirmed_at) \
         VALUES ({user_id}, {token_hash}, {expires_at}, {method}, {authenticated_at}, \
         {oidc_provider}, {id_token}, {confirmed_at})"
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

/// End the session of `token`, and give the id of its user: the logout publishes
/// `auth.signed_out` with it, so the live pages of that session stop (docs/STREAMS.md). `None`
/// when no session had the token.
pub async fn delete_session(
    db: &impl ConnectionTrait,
    token: &str,
) -> anyhow::Result<Option<uuid::Uuid>> {
    let token_hash = session_token_hash(token);
    let row = sql!("DELETE FROM auth_sessions WHERE token = {token_hash} RETURNING user_id")
        .optional(db)
        .await?;
    Ok(match row {
        Some(row) => Some(row.try_get("", "user_id")?),
        None => None,
    })
}

pub async fn find_current_user(
    db: &impl ConnectionTrait,
    token: &str,
) -> anyhow::Result<Option<CurrentUser>> {
    // The session token comes from the request cookie (attacker-controlled). Only its hash is
    // compared, so a value copied from the table does not work as a cookie.
    find_current_user_by_hash(db, &session_token_hash(token)).await
}

/// [`find_current_user`] by the hash of the token ([`session_token_hash`]): the live pages keep
/// the hash of the session, never the cookie, and load the user again with it. `None` too for a
/// session that owes the code of a second factor: it is nobody until it gives it. And for one of a
/// blocked account.
pub async fn find_current_user_by_hash(
    db: &impl ConnectionTrait,
    token_hash: &str,
) -> anyhow::Result<Option<CurrentUser>> {
    Ok(match load_session(db, token_hash).await? {
        Loaded::User(user) => Some(user),
        Loaded::Nobody | Loaded::OwesCode(_) | Loaded::Blocked(_) => None,
    })
}

/// What a session's row gives.
pub(crate) enum Loaded {
    Nobody,
    /// The first step only, a moment ago: nobody, but for the page of the code.
    OwesCode(CurrentUser),
    /// The account is blocked (R40): nobody, but for the page that says so.
    Blocked(CurrentUser),
    User(CurrentUser),
}

/// The session whose token has this hash.
pub(crate) async fn load_session(
    db: &impl ConnectionTrait,
    token_hash: &str,
) -> anyhow::Result<Loaded> {
    let now = Sql::now();
    let row = sql!(
        "SELECT u.id, u.name, u.email, u.email_verified_at IS NOT NULL AS email_verified, \
                u.second_factor_at IS NOT NULL AS account_has, \
                u.blocked_at IS NOT NULL AS blocked, \
                s.auth_method, s.authenticated_at, s.created_at, \
                s.second_factor_at IS NOT NULL AS passed, s.confirmed_at \
         FROM auth_sessions s \
         JOIN auth_users u ON u.id = s.user_id \
         WHERE s.token = {token_hash} AND s.expires_at > {now} \
         LIMIT 1"
    )
    .optional(db)
    .await?;
    let Some(row) = row else {
        return Ok(Loaded::Nobody);
    };
    let time = |column: &str| crate::jobs::driver::get_time(&row, column);
    let authenticated_at = time("authenticated_at")?;
    let auth_method = row.try_get::<Option<String>>("", "auth_method")?;
    let steps = second_factor::Steps {
        account_has: crate::services::get_bool(&row, "account_has")?,
        passed: crate::services::get_bool(&row, "passed")?,
        started: match authenticated_at {
            Some(at) => Some(at),
            None => time("created_at")?,
        },
        confirmed_at: time("confirmed_at")?,
    };
    let blocked = crate::services::get_bool(&row, "blocked")?;
    let owes_code = steps.owes_code();
    if owes_code && !steps.in_time(crate::clock::now()) {
        return Ok(Loaded::Nobody);
    }
    let Some(mut user) = current_user(db, Some(row)).await? else {
        return Ok(Loaded::Nobody);
    };
    user.auth_method = auth_method;
    user.authenticated_at = authenticated_at;
    user.session = Some(SessionRef {
        hash: token_hash.to_string(),
        steps: Some(std::sync::Arc::new(steps)),
    });
    Ok(if blocked {
        Loaded::Blocked(user)
    } else if owes_code {
        Loaded::OwesCode(user)
    } else {
        Loaded::User(user)
    })
}

/// The SQL that keeps out a session that is nobody's, for a query of `auth_sessions` of its own:
/// the rule of [`load_session`], in one place. It is the session that owes the code, and the one of
/// a blocked account.
pub const PASSED_SECOND_FACTOR: &str = "NOT EXISTS (SELECT 1 FROM auth_users owner \
     WHERE owner.id = auth_sessions.user_id AND (owner.blocked_at IS NOT NULL \
     OR (owner.second_factor_at IS NOT NULL AND auth_sessions.second_factor_at IS NULL)))";

/// Pass the second step in the session of `token`: it counts as confirmed, and gets a new token,
/// which this gives for the cookie. Whoever knew the old one has nothing. All the rest of the row
/// stays: its end, how it started, and what the sign-out sends to the provider. `None` when the
/// session went away, or no longer owes the code.
///
/// The caller checked the code, and holds the account's lock.
pub async fn complete_session(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
    token: &str,
) -> Result<Option<String>, sea_orm::DbErr> {
    let old = session_token_hash(token);
    let new = generate_session_token();
    let new_hash = session_token_hash(&new);
    let now = crate::clock::now();
    let half = chrono::Duration::from_std(HALF_TTL).unwrap_or(chrono::Duration::zero());
    let (oldest, now) = (Sql::time(now - half), Sql::time(now));
    let written = sql!(
        "UPDATE auth_sessions SET token = {new_hash}, second_factor_at = {now}, \
         confirmed_at = {now} \
         WHERE token = {old} AND user_id = {user_id} AND expires_at > {now} \
         AND second_factor_at IS NULL AND COALESCE(authenticated_at, created_at) > {oldest}"
    )
    .execute(db)
    .await?;
    Ok((written == 1).then_some(new))
}

/// Give the session of `token` a new value, the one returned, and say that it passed the second step,
/// or not: whoever turns a second factor on, or off, goes on signed in here, and a copy of the old
/// cookie opens nothing. The caller takes the other sessions out and puts the new cookie on the
/// answer. `None` when the session is gone.
pub async fn renew_session(
    db: &impl ConnectionTrait,
    token: &str,
    passed: bool,
) -> Result<Option<String>, sea_orm::DbErr> {
    let (old, now) = (session_token_hash(token), Sql::now());
    let new = generate_session_token();
    let new_hash = session_token_hash(&new);
    let at = if passed { Sql::now() } else { sql!("NULL") };
    let written = sql!(
        "UPDATE auth_sessions SET token = {new_hash}, second_factor_at = {at} \
         WHERE token = {old} AND expires_at > {now}"
    )
    .execute(db)
    .await?;
    Ok((written == 1).then_some(new))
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
/// Devolve `None` se o usuario nao existe ou se a conta esta bloqueada (R40): quem
/// esta bloqueado nao e ninguem, por credencial nenhuma. Para so mostrar um nome,
/// leia a tabela. Autenticar e trabalho de quem chama:
/// esta funcao nao valida credencial nenhuma, so materializa o usuario.
pub async fn find_user_by_id(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
) -> anyhow::Result<Option<CurrentUser>> {
    let row = sql!(
        "SELECT u.id, u.name, u.email, u.email_verified_at IS NOT NULL AS email_verified \
         FROM auth_users u WHERE u.id = {user_id} AND u.blocked_at IS NULL LIMIT 1"
    )
    .optional(db)
    .await?;
    current_user(db, row).await
}

/// What a notification's mail needs of a user: the address and whether it is confirmed.
#[derive(Debug, Clone)]
pub(crate) struct UserAddress {
    pub(crate) name: Option<String>,
    pub(crate) email: String,
    pub(crate) verified: bool,
    pub(crate) blocked: bool,
}

impl UserAddress {
    /// The address, with the user's name when it has one.
    pub(crate) fn address(&self) -> Result<crate::mail::Address, crate::mail::AddressError> {
        match &self.name {
            Some(name) => crate::mail::Address::named(name.clone(), &self.email),
            None => crate::mail::Address::new(&self.email),
        }
    }
}

/// The address of `user_id` in `auth_users`: `None` without the table (an app without mod-auth)
/// or without the user. The id is bound as mod-auth writes it.
pub(crate) async fn user_address(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
) -> anyhow::Result<Option<UserAddress>> {
    if !users_table(db).await? {
        return Ok(None);
    }
    let row = sql!(
        "SELECT u.name, u.email, u.email_verified_at IS NOT NULL AS email_verified, \
                u.blocked_at IS NOT NULL AS blocked \
           FROM auth_users u WHERE u.id = {user_id} LIMIT 1"
    )
    .optional(db)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let name: Option<String> = row.try_get("", "name")?;
    Ok(Some(UserAddress {
        name: name.filter(|name| !name.trim().is_empty()),
        email: row.try_get("", "email")?,
        verified: crate::sql::get_bool(&row, "email_verified")?,
        blocked: crate::sql::get_bool(&row, "blocked")?,
    }))
}

/// Whether `user_id` is a blocked account; an id of no account is not. Only with `auth_users`.
pub(crate) async fn is_blocked(
    db: &impl ConnectionTrait,
    user_id: uuid::Uuid,
) -> Result<bool, sea_orm::DbErr> {
    let row =
        sql!("SELECT 1 AS one FROM auth_users WHERE id = {user_id} AND blocked_at IS NOT NULL")
            .optional(db)
            .await?;
    Ok(row.is_some())
}

/// Whether `auth_users` is there, read from the catalog: on Postgres a statement on a missing
/// table would abort the caller's transaction.
async fn users_table(db: &impl ConnectionTrait) -> Result<bool, sea_orm::DbErr> {
    has_table(db, "auth_users").await
}

/// Whether the table `physical` is there, read as in [`users_table`].
pub(crate) async fn has_table(
    db: &impl ConnectionTrait,
    physical: &str,
) -> Result<bool, sea_orm::DbErr> {
    let table = match db.get_database_backend() {
        sea_orm::DatabaseBackend::Sqlite => {
            sql!("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = {physical} LIMIT 1")
        }
        _ => sql!(
            "SELECT 1 FROM information_schema.tables \
              WHERE table_name = {physical} AND table_schema = ANY (current_schemas(false)) \
              LIMIT 1"
        ),
    };
    Ok(table.optional(db).await?.is_some())
}

/// Which of `users` have a row in `auth_users`: `None` without the table. The ids are bound as
/// mod-auth writes them.
pub(crate) async fn existing_users(
    db: &impl ConnectionTrait,
    users: &[uuid::Uuid],
) -> Result<Option<std::collections::HashSet<uuid::Uuid>>, sea_orm::DbErr> {
    if !users_table(db).await? {
        return Ok(None);
    }
    let mut found = std::collections::HashSet::new();
    for chunk in users.chunks(500) {
        let ids = chunk.to_vec();
        let rows = sql!("SELECT u.id FROM auth_users u WHERE u.id IN ({ids:list})")
            .all(db)
            .await?;
        for row in rows {
            found.insert(row.try_get::<uuid::Uuid>("", "id")?);
        }
    }
    Ok(Some(found))
}

/// The `CurrentUser` of a row with `id`, `name`, `email` and `email_verified`, with roles and
/// permissions.
async fn current_user(
    db: &impl ConnectionTrait,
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
        email_verified: crate::services::get_bool(&row, "email_verified")?,
        auth_method: None,
        authenticated_at: None,
        session: None,
        owes: None,
    }))
}

/// Whether a role of the user gives `permission`. Never for a blocked account.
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
         JOIN auth_users u ON u.id = ur.user_id \
         WHERE ur.user_id = {user_id} AND p.name = {permission} AND u.blocked_at IS NULL \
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
    db: &impl ConnectionTrait,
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

/// Create the admin, or promote the account with this email (by its canonical form). A new
/// admin has a confirmed email and the domain in its canonical form; a promoted account gets
/// the mark only with `update_password`, which sets the password: else an account someone
/// pre-registered with a password of theirs would become a confirmed admin. Signing out the
/// account's other sessions is the caller's (`rwfw auth create-admin` does it).
pub async fn ensure_admin_user(
    db: &impl ConnectionTrait,
    input: EnsureAdminUserInput<'_>,
) -> anyhow::Result<EnsureAdminUserReport> {
    let name = input.name.trim();
    let email = email_to_store(input.email);
    let email = email.as_str();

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
    let existing = match users_with_email_key(db, email).await?.as_slice() {
        [] => None,
        [(user_id, _)] => Some(*user_id),
        several => anyhow::bail!(
            "{} accounts have the email {email} in its canonical form: merge them first (see \
             UPGRADING for the query that finds them)",
            several.len()
        ),
    };

    let now = Sql::now();
    let (user_id, created, password_updated) = if let Some(user_id) = existing {
        if input.update_password {
            sql!(
                "UPDATE auth_users \
                 SET name = {name}, password_hash = {password_hash}, updated_at = {now}, \
                     email_verified_at = COALESCE(email_verified_at, {now}) \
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
            "INSERT INTO auth_users \
                 (id, name, email, password_hash, created_at, updated_at, email_verified_at) \
             VALUES ({user_id}, {name}, {email}, {password_hash}, {now}, {now}, {now})"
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
    db: &impl ConnectionTrait,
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

pub async fn user_count(db: &impl ConnectionTrait) -> anyhow::Result<u64> {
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
    let user = match resolve_current_user(&state, request.extensions(), request.headers()).await {
        Resolved::User(user) => user,
        Resolved::Pending(pending) => {
            return pending.refusal(request.uri().path(), request.headers(), false);
        }
        Resolved::Nobody => return sign_in_redirect(),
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

    let response = (
        axum::http::StatusCode::FORBIDDEN,
        axum::Json(serde_json::json!({ "error": "Forbidden", "code": "forbidden" })),
    )
        .into_response();
    crate::error::ErrorInfo::framework(axum::http::StatusCode::FORBIDDEN, "forbidden")
        .mark(response)
}

pub async fn require_auth(
    State(state): State<crate::app::AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let user = match resolve_current_user(&state, request.extensions(), request.headers()).await {
        Resolved::User(user) => user,
        Resolved::Pending(pending) => {
            return pending.refusal(request.uri().path(), request.headers(), false);
        }
        Resolved::Nobody => return sign_in_redirect(),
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

async fn load_roles(db: &impl ConnectionTrait, user_id: uuid::Uuid) -> anyhow::Result<Vec<String>> {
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
    db: &impl ConnectionTrait,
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

async fn user_email_exists(db: &DatabaseConnection, email: &str) -> anyhow::Result<bool> {
    let row = sql!("SELECT 1 FROM auth_users WHERE email = {email} LIMIT 1")
        .optional(db)
        .await?;
    Ok(row.is_some())
}

enum Resolved {
    User(CurrentUser),
    Pending(PendingUser),
    Nobody,
}

/// The request's user: from the shared props' extensions, or from the session cookie with the
/// rule of `auth.email_confirmation`. It takes the parts and not the `Request`: a `&Request` held
/// across the await is not `Send` (the body is not `Sync`), and a middleware has to be.
async fn resolve_current_user(
    state: &crate::app::AppState,
    extensions: &axum::http::Extensions,
    headers: &axum::http::HeaderMap,
) -> Resolved {
    if let Some(user) = extensions.get::<CurrentUser>().cloned() {
        return Resolved::User(user);
    }
    if let Some(pending) = extensions.get::<PendingUser>() {
        return Resolved::Pending(pending.clone());
    }
    if extensions
        .get::<crate::authz::guests::GuestOnly>()
        .is_some()
    {
        return Resolved::Nobody;
    }
    let Some(token) = extract_session_token(headers) else {
        return Resolved::Nobody;
    };
    match find_current_user(&state.db, &token).await {
        Ok(Some(user)) => match admit(user, state) {
            Ok(user) => Resolved::User(user),
            Err(pending) => Resolved::Pending(pending),
        },
        Ok(None) => Resolved::Nobody,
        Err(error) => {
            tracing::warn!(error = %error, "Failed to resolve current user");
            Resolved::Nobody
        }
    }
}

async fn load_permissions(
    db: &impl ConnectionTrait,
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
         email TEXT NOT NULL UNIQUE, password_hash TEXT, email_verified_at TEXT, \
         credentials_changed_at TEXT, second_factor_at TEXT, blocked_at TEXT, blocked_by TEXT, blocked_reason TEXT)",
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

    /// R40: nem por id nem por permissao, com o papel ainda la. A sessao esta em `auth_blocked.rs`.
    #[tokio::test]
    async fn conta_bloqueada_nao_e_ninguem() {
        let (db, user_id) = banco_com_usuario().await;
        let acha = async || {
            let por_id = find_user_by_id(&db, user_id).await.expect("consulta");
            let pode = user_has_permission(&db, user_id, "sync:read").await;
            (por_id.is_some(), pode.expect("consulta"))
        };
        assert_eq!(acha().await, (true, true));
        let agora = Sql::now();
        sql!("UPDATE auth_users SET blocked_at = {agora} WHERE id = {user_id}")
            .execute(&db)
            .await
            .expect("bloqueio");
        assert_eq!(acha().await, (false, false));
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
             expires_at TEXT NOT NULL, created_at TEXT, auth_method TEXT, \
             authenticated_at TEXT, second_factor_at TEXT, confirmed_at TEXT)",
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

    /// R22a: a marca, a revogacao das sessoes e `credentials_changed_at`.
    #[tokio::test]
    async fn revoga_as_sessoes_menos_uma_e_grava_a_troca_de_credenciais() {
        let (db, user_id) = banco_com_usuario().await;
        db.execute_unprepared(
            "CREATE TABLE auth_sessions (token TEXT PRIMARY KEY NOT NULL, user_id TEXT NOT NULL, \
             expires_at TEXT NOT NULL, created_at TEXT, oidc_provider TEXT, id_token TEXT, \
             auth_method TEXT, authenticated_at TEXT, second_factor_at TEXT, confirmed_at TEXT)",
        )
        .await
        .expect("ddl");
        for _ in 0..3 {
            create_session(&db, user_id, 3600, None, None)
                .await
                .expect("session");
        }
        let kept = create_session(&db, user_id, 3600, None, None)
            .await
            .expect("session");
        assert_eq!(revoke_sessions(&db, user_id, Some(&kept)).await.unwrap(), 3);
        assert!(find_current_user(&db, &kept).await.unwrap().is_some());
        assert_eq!(revoke_sessions(&db, user_id, None).await.unwrap(), 1);
        assert!(find_current_user(&db, &kept).await.unwrap().is_none());

        assert_eq!(credentials_changed_at(&db, user_id).await.unwrap(), None);
        mark_credentials_changed(&db, user_id).await.unwrap();
        assert!(
            credentials_changed_at(&db, user_id)
                .await
                .unwrap()
                .is_some()
        );

        let user = find_user_by_id(&db, user_id).await.unwrap().unwrap();
        assert!(!user.email_verified);
        let now = Sql::now();
        sql!("UPDATE auth_users SET email_verified_at = {now} WHERE id = {user_id}")
            .execute(&db)
            .await
            .unwrap();
        let user = find_user_by_id(&db, user_id).await.unwrap().unwrap();
        assert!(user.email_verified);
        assert_eq!(
            find_user_id_by_email_key(&db, " BRUNO@Example.com ")
                .await
                .unwrap(),
            Some(user_id)
        );
        assert_eq!(
            find_user_id_by_email_key(&db, "other@example.com")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_session_says_how_and_when_it_started() {
        let (db, user_id) = banco_com_usuario().await;
        db.execute_unprepared(
            "CREATE TABLE auth_sessions (token TEXT PRIMARY KEY NOT NULL, user_id TEXT NOT NULL, \
             expires_at TEXT NOT NULL, created_at TEXT, oidc_provider TEXT, id_token TEXT, \
             auth_method TEXT, authenticated_at TEXT, second_factor_at TEXT, confirmed_at TEXT)",
        )
        .await
        .expect("ddl");

        let plain = create_session(&db, user_id, 3600, None, None)
            .await
            .expect("session");
        let by_link = create_session_by(&db, user_id, 3600, "email_link", None, None)
            .await
            .expect("session");
        for (token, method) in [(plain, "other"), (by_link, "email_link")] {
            let user = find_current_user(&db, &token).await.unwrap().unwrap();
            assert_eq!(user.auth_method.as_deref(), Some(method));
            assert!(user.authenticated_at.is_some());
        }

        let token_hash = session_token_hash("old");
        sql!(
            "INSERT INTO auth_sessions (token, user_id, expires_at) \
             VALUES ({token_hash}, {user_id}, '2999-01-01T00:00:00.000Z')"
        )
        .execute(&db)
        .await
        .expect("seed");
        let user = find_current_user(&db, "old").await.unwrap().unwrap();
        assert_eq!(user.auth_method, None);
        assert_eq!(user.authenticated_at, None);
    }

    /// S01: o banco guarda so o hash do token. Quem copia a tabela e usa o valor
    /// guardado como cookie nao entra; o token do cookie entra; o logout apaga a
    /// linha pelo hash.
    #[tokio::test]
    async fn sessao_guarda_so_o_hash_do_token() {
        let (db, user_id) = banco_com_usuario().await;
        db.execute_unprepared(
            "CREATE TABLE auth_sessions (token TEXT PRIMARY KEY NOT NULL, user_id TEXT NOT NULL, \
             expires_at TEXT NOT NULL, created_at TEXT, oidc_provider TEXT, id_token TEXT, \
             auth_method TEXT, authenticated_at TEXT, second_factor_at TEXT, confirmed_at TEXT)",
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

        assert_eq!(
            delete_session(&db, &guardado)
                .await
                .expect("delete pela copia"),
            None
        );
        assert!(
            find_current_user(&db, &token)
                .await
                .expect("cookie")
                .is_some()
        );
        assert_eq!(
            delete_session(&db, &token).await.expect("logout"),
            Some(user_id)
        );
        assert_eq!(delete_session(&db, &token).await.expect("de novo"), None);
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

#[cfg(test)]
mod r22a_tests {
    use super::*;
    use axum::extract::FromRequestParts;

    #[test]
    fn the_email_key_is_the_one_rule() {
        assert_eq!(email_key(" Ana@Example.COM "), "ana@example.com");
        assert_eq!(email_key("ana@BÜCHER.de"), "ana@xn--bcher-kva.de");
        assert_eq!(
            email_key("ana@bücher.de"),
            email_key("ANA@xn--bcher-kva.DE")
        );
        // The local part only loses its ASCII case.
        assert_eq!(
            email_key("Ána@example.com"),
            "Ána@example.com".to_ascii_lowercase()
        );
        assert_eq!(email_key("no-at-sign"), "no-at-sign");
        assert_eq!(email_to_store(" Ana@BÜCHER.de "), "Ana@xn--bcher-kva.de");
    }

    #[test]
    fn a_token_is_43_characters_and_only_its_hash_is_kept() {
        let token = random_token();
        assert_eq!(token.len(), 43);
        assert!(
            token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(random_token(), token);
        assert_eq!(token_hash(&token).len(), 64);
        assert_eq!(token_hash(&token), session_token_hash(&token));
    }

    #[test]
    fn the_mode_reads_its_three_values() {
        assert_eq!(
            EmailConfirmation::parse("off"),
            Some(EmailConfirmation::Off)
        );
        assert_eq!(
            EmailConfirmation::parse("false"),
            Some(EmailConfirmation::Off)
        );
        assert_eq!(
            EmailConfirmation::parse("optional"),
            Some(EmailConfirmation::Optional)
        );
        assert_eq!(
            EmailConfirmation::parse("required"),
            Some(EmailConfirmation::Required)
        );
        assert_eq!(EmailConfirmation::parse("yes"), None);
    }

    #[test]
    fn admit_makes_a_user_without_the_mark_pending_only_in_required() {
        let ana = CurrentUser::new(uuid::Uuid::nil(), "Ana", "ana@example.com").verified(false);
        assert!(admit_in(ana.clone(), EmailConfirmation::Off).is_ok());
        assert!(admit_in(ana.clone(), EmailConfirmation::Optional).is_ok());
        assert!(admit_in(ana.clone(), EmailConfirmation::Required).is_err());
        assert!(admit_in(ana.verified(true), EmailConfirmation::Required).is_ok());
    }

    fn parts(path: &str, json: bool) -> Parts {
        let mut request = axum::http::Request::builder().uri(path);
        if json {
            request = request.header(axum::http::header::ACCEPT, "application/json");
        }
        request.body(()).unwrap().into_parts().0
    }

    fn location(response: &Response) -> Option<&str> {
        response
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
    }

    #[tokio::test]
    async fn a_pending_user_is_nobody_but_to_signed_in() {
        let ana = CurrentUser::new(uuid::Uuid::nil(), "Ana", "ana@example.com").verified(false);
        let mut page = parts("/blog", false);
        page.extensions.insert(PendingUser(ana.clone()));
        let refused = CurrentUser::from_request_parts(&mut page, &())
            .await
            .unwrap_err();
        assert_eq!(refused.status(), axum::http::StatusCode::SEE_OTHER);
        assert_eq!(location(&refused), Some(PENDING_PATH));
        let signed_in = SignedIn::from_request_parts(&mut page, &()).await.unwrap();
        assert_eq!(signed_in.0.id, ana.id);

        let mut api = parts("/api/posts", false);
        api.extensions.insert(PendingUser(ana));
        let refused = Verified::from_request_parts(&mut api, &())
            .await
            .unwrap_err();
        assert_eq!(refused.status(), axum::http::StatusCode::FORBIDDEN);

        let mut nobody = parts("/blog", false);
        let refused = SignedIn::from_request_parts(&mut nobody, &())
            .await
            .unwrap_err();
        assert_eq!(location(&refused), Some("/auth/login"));
    }

    #[tokio::test]
    async fn verified_refuses_a_user_without_the_mark() {
        let ana = CurrentUser::new(uuid::Uuid::nil(), "Ana", "ana@example.com").verified(false);
        // `optional`: to the confirmation's page, or a 403 in JSON.
        let mut page = parts("/billing", false);
        page.extensions.insert(EmailConfirmation::Optional);
        page.extensions.insert(ana.clone());
        let refused = Verified::from_request_parts(&mut page, &())
            .await
            .unwrap_err();
        assert_eq!(location(&refused), Some(PENDING_PATH));
        let mut json = parts("/billing", true);
        json.extensions.insert(EmailConfirmation::Optional);
        json.extensions.insert(ana.clone());
        let refused = Verified::from_request_parts(&mut json, &())
            .await
            .unwrap_err();
        assert_eq!(refused.status(), axum::http::StatusCode::FORBIDDEN);
        // `off`: no such page, a 403.
        let mut off = parts("/billing", false);
        off.extensions.insert(ana.clone());
        let refused = Verified::from_request_parts(&mut off, &())
            .await
            .unwrap_err();
        assert_eq!(refused.status(), axum::http::StatusCode::FORBIDDEN);
        // With the mark.
        let mut verified = parts("/billing", false);
        verified.extensions.insert(ana.verified(true));
        assert!(
            Verified::from_request_parts(&mut verified, &())
                .await
                .is_ok()
        );
    }
}
