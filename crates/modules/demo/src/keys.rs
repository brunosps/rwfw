//! The API keys of a project (R35), the dogfood of `rwfw_core::api_tokens`.
//!
//! - `/demo/projects/{id}/keys`: a manager sees every key of the project, anyone else with a role
//!   sees their own. A new value shows once, in the answer of the POST that made it.
//! - `/demo/keys`: the page of the account, the person's keys on every resource.
//! - `/demo/api/projects/{id}` and `.../publish`: JSON under `.tokens()`, with the checks of the
//!   page.
//! - `/demo/mcp`: a minimal MCP server, whose project comes from the key and never from an
//!   argument.
//!
//! With `api_tokens` off the pages are a 404 and no key counts.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rwfw_core::api_tokens::{
    self, ApiToken, Created, Keys, NewToken, Person, Rotate, StopReason, TokenError, TokenInfo,
    TokenState, Tokens,
};
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::authz::{Authz, Named, Resource, VerifyAuthorized};
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::routes::declare;
use rwfw_core::scope::ScopedDb;
use rwfw_core::view::{RedirectExt, View};
use rwfw_macros::route;
use serde_json::{Value, json};
use uuid::Uuid;
use validator::Validate;

use crate::projects::{Project, ProjectAction, ProjectRole, publish_release};

/// The routes, mounted at `/demo`.
pub fn routes() -> Router<AppState> {
    // The answers with a value must not stay in the browser.
    let sensitive = || axum::middleware::from_fn(rwfw_core::view::sensitive);
    let pages = Router::new()
        .route(
            declare("/projects/{id}/keys"),
            get(page).post(create).layer(sensitive()),
        )
        .route(
            declare("/projects/{id}/keys/{key}/rotate"),
            post(rotate).layer(sensitive()),
        )
        .route(declare("/projects/{id}/keys/{key}/revoke"), post(revoke))
        .route(declare("/projects/{id}/keys/{key}/keep"), post(keep))
        .route(declare("/keys"), get(my_keys))
        .route(declare("/keys/{key}/revoke"), post(revoke_mine))
        .verify_authorized();
    let programs = Router::new()
        .route(declare("/api/projects/{id}"), get(api_show))
        .route(declare("/api/projects/{id}/publish"), post(api_publish))
        // GET and DELETE answer 405: this server keeps no stream and no session.
        .route(declare("/mcp"), post(mcp))
        .tokens()
        .verify_authorized();
    pages.merge(programs)
}

pub(crate) fn enabled(state: &AppState) -> bool {
    state.config.api_tokens().is_ok_and(|config| config.enabled)
}

fn keys_on(state: &AppState) -> Result<(), AppError> {
    if enabled(state) {
        Ok(())
    } else {
        Err(AppError::NotFound("Not found".into()))
    }
}

/// The project of the keys, for whoever may see it, and whether they manage its keys.
async fn open(
    state: &AppState,
    authz: &Authz,
    db: &ScopedDb,
    id: i64,
) -> Result<(Project, bool), AppError> {
    keys_on(state)?;
    let project = authz.find::<Project>(db, id, ProjectAction::View).await?;
    let manages = authz.can(db, &project, ProjectAction::Keys).await;
    Ok((project, manages))
}

/// Every key of the project for who manages it, else only the person's own.
async fn keys_of<'a>(
    authz: &Authz,
    db: &'a ScopedDb,
    project: &'a Project,
    manages: bool,
) -> Result<Keys<'a, Project, ScopedDb>, TokenError> {
    if manages {
        authz.tokens(db, project, ProjectAction::Keys).await
    } else {
        authz.my_tokens(db, project).await
    }
}

fn when(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M UTC").to_string()
}

fn who(person: Option<&Person>, locale: &Locale) -> Option<String> {
    person.map(|person| {
        person
            .name
            .clone()
            .or_else(|| person.email.clone())
            .unwrap_or_else(|| locale.t(i18n::key!("demo.keys.account_gone")))
    })
}

fn state_label(state: TokenState, locale: &Locale) -> String {
    locale.t(match state {
        TokenState::Live => i18n::key!("demo.keys.state.live"),
        TokenState::Expiring => i18n::key!("demo.keys.state.expiring"),
        TokenState::Review => i18n::key!("demo.keys.state.review"),
        TokenState::Stopped => i18n::key!("demo.keys.state.stopped"),
        TokenState::Expired => i18n::key!("demo.keys.state.expired"),
        TokenState::Revoked => i18n::key!("demo.keys.state.revoked"),
        _ => i18n::key!("demo.keys.state.unknown"),
    })
}

fn why_label(why: StopReason, locale: &Locale) -> String {
    locale.t(match why {
        StopReason::Role => i18n::key!("demo.keys.why.role"),
        StopReason::Credentials => i18n::key!("demo.keys.why.credentials"),
        StopReason::Account => i18n::key!("demo.keys.why.account"),
        StopReason::Undeclared => i18n::key!("demo.keys.why.undeclared"),
        _ => i18n::key!("demo.keys.why.unknown"),
    })
}

/// A key of the list, with the buttons its state takes.
fn row(key: TokenInfo, me: Uuid, locale: &Locale) -> Value {
    let ended = matches!(key.state, TokenState::Expired | TokenState::Revoked);
    // A personal key shows its new value, so only its owner rotates it. A stopped one rotates
    // only when a change of password or email stopped it.
    let serves =
        !ended && (key.state != TokenState::Stopped || key.why == Some(StopReason::Credentials));
    let mine = key.owner.as_ref().is_none_or(|owner| owner.id == me);
    json!({
        "id": key.id,
        "name": key.name,
        "kind": key.kind,
        "resource_id": key.resource_id,
        // Only a project of the demo has a page of keys to link to.
        "project": (key.kind == Project::KIND).then_some(&key.resource_id),
        "personal": key.personal,
        "role": key.role,
        "hint": key.hint,
        "state": state_label(key.state, locale),
        "why": key.why.map(|why| why_label(why, locale)),
        "owner": who(key.owner.as_ref(), locale)
            .unwrap_or_else(|| locale.t(i18n::key!("demo.keys.of_project"))),
        "created_by": who(key.created_by.as_ref(), locale),
        "seen_by": who(key.seen_by.as_ref(), locale),
        "expires": when(key.expires_at),
        "last_used": key.last_used_at.map(when),
        "overlap_until": key.overlap_until.map(when),
        "can_rotate": serves && mine,
        "can_revoke": !ended,
        "can_keep": key.state == TokenState::Review,
    })
}

/// `GET /demo/projects/{id}/keys`.
async fn page(
    State(state): State<AppState>,
    user: CurrentUser,
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
    locale: Locale,
    v: View,
) -> Result<Response, AppError> {
    let (project, manages) = open(&state, &authz, &db, id).await?;
    let config = state.config.api_tokens().map_err(AppError::Internal)?;
    let keys = keys_of(&authz, &db, &project, manages).await?;
    let roles: Vec<&str> = keys.roles().iter().map(|role| role.name()).collect();
    let rows: Vec<Value> = keys
        .list()
        .await?
        .into_iter()
        .map(|key| row(key, user.id, &locale))
        .collect();
    Ok(v.render(
        "demo/projects/keys",
        json!({
            "project": project,
            "manages": manages,
            "roles": roles,
            "keys": rows,
            "days": config.ttl_days,
            "max_days": config.max_ttl_days,
        }),
    ))
}

/// The only page with a value: the answer of the POST itself, never a redirect or a flash.
fn show_value(v: &View, project: &Project, created: &Created) -> Response {
    v.render(
        "demo/projects/key_created",
        json!({
            "project": project,
            "value": created.secret.reveal(),
            "expires": when(created.expires_at),
        }),
    )
}

#[rwfw_macros::input(authorize = can_on(ProjectAction::View, Project, "id"))]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct CreateKey {
    pub name: String,
    pub role: String,
    pub days: u32,
    /// A checkbox: there when ticked.
    pub personal: Option<String>,
}

/// `POST /demo/projects/{id}/keys`: a key of the project, for a manager, or a personal one.
async fn create(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
    v: View,
    input: CreateKey,
) -> Result<Response, AppError> {
    keys_on(&state)?;
    let project = authz.find::<Project>(&db, id, ProjectAction::View).await?;
    let role = ProjectRole::from_name(&input.role)
        .ok_or_else(|| AppError::from(TokenError::RoleNotAllowed))?;
    let keys = keys_of(&authz, &db, &project, input.personal.is_none()).await?;
    let created = keys
        .create(NewToken::new(input.name, role).days(input.days))
        .await?;
    Ok(show_value(&v, &project, &created))
}

#[rwfw_macros::input(authorize = can_on(ProjectAction::View, Project, "id"))]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct RotateKey {
    /// The start of the value the page showed: a second click rotates nothing.
    pub seen: String,
    /// Hours the old value still works; 0 for none.
    pub overlap: u32,
    pub leaked: Option<String>,
}

/// `POST /demo/projects/{id}/keys/{key}/rotate`.
async fn rotate(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path((id, key)): Path<(i64, Uuid)>,
    v: View,
    input: RotateKey,
) -> Result<Response, AppError> {
    let (project, manages) = open(&state, &authz, &db, id).await?;
    let mut how = Rotate::seen(input.seen);
    if input.overlap > 0 {
        how = how.overlap(input.overlap);
    }
    if input.leaked.is_some() {
        how = how.leaked();
    }
    let keys = keys_of(&authz, &db, &project, manages).await?;
    let created = keys.rotate(key, how).await?;
    Ok(show_value(&v, &project, &created))
}

/// `POST /demo/projects/{id}/keys/{key}/revoke`.
async fn revoke(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path((id, key)): Path<(i64, Uuid)>,
    locale: Locale,
) -> Result<Response, AppError> {
    let (project, manages) = open(&state, &authz, &db, id).await?;
    keys_of(&authz, &db, &project, manages)
        .await?
        .revoke(key)
        .await?;
    Ok(Redirect::to(&route!("/demo/projects/{id}/keys", id = id))
        .with_success(locale.t(i18n::key!("demo.keys.revoked_done"))))
}

/// `POST /demo/projects/{id}/keys/{key}/keep`: a key in review stays.
async fn keep(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path((id, key)): Path<(i64, Uuid)>,
    locale: Locale,
) -> Result<Response, AppError> {
    let (project, manages) = open(&state, &authz, &db, id).await?;
    keys_of(&authz, &db, &project, manages)
        .await?
        .keep(key)
        .await?;
    Ok(Redirect::to(&route!("/demo/projects/{id}/keys", id = id))
        .with_success(locale.t(i18n::key!("demo.keys.kept_done"))))
}

/// `GET /demo/keys`: the keys the person owns, created or saw the value of.
async fn my_keys(
    State(state): State<AppState>,
    user: CurrentUser,
    authz: Authz,
    db: ScopedDb,
    locale: Locale,
    v: View,
) -> Result<Response, AppError> {
    keys_on(&state)?;
    authz.skip("it lists the keys of whoever asks, on no resource of the request");
    let rows: Vec<Value> = api_tokens::mine(&state, &db, &user)?
        .list()
        .await?
        .into_iter()
        .map(|key| row(key, user.id, &locale))
        .collect();
    Ok(v.render("demo/projects/my_keys", json!({ "keys": rows })))
}

/// `POST /demo/keys/{key}/revoke`: a personal key of the person. One of a project is a 404.
async fn revoke_mine(
    State(state): State<AppState>,
    user: CurrentUser,
    authz: Authz,
    db: ScopedDb,
    Path(key): Path<Uuid>,
    locale: Locale,
) -> Result<Response, AppError> {
    keys_on(&state)?;
    authz.skip("it ends only a key of whoever asks");
    api_tokens::mine(&state, &db, &user)?.revoke(key).await?;
    Ok(Redirect::to(&route!("/demo/keys"))
        .with_success(locale.t(i18n::key!("demo.keys.revoked_done"))))
}

/// `GET /demo/api/projects/{id}`: the check of the page, and which key asked.
async fn api_show(
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let project = authz.find::<Project>(&db, id, ProjectAction::View).await?;
    let actor = authz.actor(&db, &project, ProjectAction::View).await?;
    Ok(Json(
        json!({ "project": project, "token": actor.token_id() }),
    ))
}

/// `POST /demo/api/projects/{id}/publish`.
async fn api_publish(
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let project = authz
        .find::<Project>(&db, id, ProjectAction::Publish)
        .await?;
    let actor = authz.actor(&db, &project, ProjectAction::Publish).await?;
    let releases = publish_release(&db, id).await?;
    Ok(Json(
        json!({ "releases": releases, "token": actor.token_id() }),
    ))
}

/// The revisions of MCP this server answers as asked; another gets the middle one.
const PROTOCOLS: [&str; 3] = ["2025-03-26", "2025-06-18", "2025-11-25"];

#[derive(Clone, Copy)]
enum Tool {
    ReadProject,
    PublishRelease,
}

fn tools() -> Value {
    let nothing = json!({ "type": "object", "properties": {}, "additionalProperties": false });
    json!([
        {
            "name": "read_project",
            "description": "Read the project of the key: name, releases and whether it is archived.",
            "inputSchema": nothing,
        },
        {
            "name": "publish_release",
            "description": "Publish a release of the project of the key.",
            "inputSchema": nothing,
        },
    ])
}

fn rpc_result(id: Value, result: Value) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

fn rpc_error(id: Value, code: i32, message: &str) -> Response {
    let error = json!({ "code": code, "message": message });
    Json(json!({ "jsonrpc": "2.0", "id": id, "error": error })).into_response()
}

/// `POST /demo/mcp`: JSON-RPC 2.0 over streamable HTTP, one message and one JSON answer.
async fn mcp(token: ApiToken, body: Bytes) -> Result<Response, AppError> {
    token.skip("each tool checks its own");
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return Ok(rpc_error(Value::Null, -32700, "Parse error"));
    };
    let id = message.get("id").cloned();
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return Ok(rpc_error(id.unwrap_or_default(), -32600, "Invalid request"));
    };
    // A notification takes no answer, and without an id nothing runs.
    let Some(id) = id.filter(|_| !method.starts_with("notifications/")) else {
        return Ok(StatusCode::ACCEPTED.into_response());
    };
    let params = &message["params"];
    Ok(match method {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|version| PROTOCOLS.contains(version))
                .unwrap_or(PROTOCOLS[1]);
            rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "rwfw-demo", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({ "tools": tools() })),
        "tools/call" => {
            let tool = match params["name"].as_str() {
                Some("read_project") => Tool::ReadProject,
                Some("publish_release") => Tool::PublishRelease,
                _ => return Ok(rpc_error(id, -32602, "Unknown tool")),
            };
            call(&token, id, tool).await
        }
        _ => rpc_error(id, -32601, "Method not found"),
    })
}

/// Run one tool. What it refuses is a result the agent reads; a key that stopped is the HTTP 401.
async fn call(token: &ApiToken, id: Value, tool: Tool) -> Response {
    let done = token
        .run(async |call| {
            let project_id: i64 = token.resource()?;
            let action = match tool {
                Tool::ReadProject => ProjectAction::View,
                Tool::PublishRelease => ProjectAction::Publish,
            };
            let project = call
                .authz()
                .find::<Project>(call.db(), project_id, action)
                .await?;
            Ok(match tool {
                Tool::ReadProject => json!(project).to_string(),
                Tool::PublishRelease => {
                    let releases = publish_release(call.db(), project_id).await?;
                    format!("Published. Releases: {releases}")
                }
            })
        })
        .await;
    let (text, failed) = match done {
        Ok(text) => (text, false),
        Err(error) => {
            // Only the sentences meant for the caller get out.
            let text = match &error {
                AppError::NotFound(_) => "Not found.".to_string(),
                AppError::Public(public) if public.status.is_client_error() => public
                    .message
                    .clone()
                    .unwrap_or_else(|| "The tool was refused.".to_string()),
                _ => "The tool failed.".to_string(),
            };
            // This also writes an internal error to the log.
            let response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                return response;
            }
            (text, true)
        }
    };
    let content = json!([{ "type": "text", "text": text }]);
    rpc_result(id, json!({ "content": content, "isError": failed }))
}
