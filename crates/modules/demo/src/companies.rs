//! `/demo/orgs`, the dogfood of the sign-in of each organization (R36, `docs/SSO.md`): the owner
//! of an organization of `/demo/projects` connects its provider, and whoever comes by it is a
//! member there.
//!
//! The domains are not confirmed here: that is for whoever runs the app, with
//! `rwfw auth org-sso confirm-domain`.

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Path, State};
use axum::response::{Redirect, Response};
use axum::routing::{get, post};
use mod_auth::config::AuthConfig;
use mod_auth::org_sso::{self, Connection, OnSignIn, OrgSignIn, OrgSsoError};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::CurrentUser;
use rwfw_core::authz::{Authz, Named, VerifyAuthorized};
use rwfw_core::error::AppError;
use rwfw_core::routes::declare;
use rwfw_core::scope::ScopedDb;
use rwfw_core::sql::sql;
use rwfw_core::view::View;
use rwfw_macros::route;
use sea_orm::TransactionTrait;
use validator::Validate;

use crate::projects::{Org, OrgAction, OrgRole};

/// What the app does with whoever comes from an organization's provider.
pub fn sign_in(app: RwfwApp) -> RwfwApp {
    app.provide(OnSignIn::new(arrived))
}

/// They are a member of the organization, unless it is gone. The role they have there stays.
async fn arrived(person: OrgSignIn<'_>) -> Result<bool, AppError> {
    let Ok(org) = person.org.parse::<i64>() else {
        return Ok(false);
    };
    let user = person.user_id;
    let there = sql!("SELECT id FROM demo_orgs WHERE id = {org}")
        .optional(person.tx)
        .await?;
    if there.is_none() {
        return Ok(false);
    }
    let role = OrgRole::Member.name();
    sql!(
        "INSERT INTO demo_org_members (org_id, user_id, role) SELECT {org}, {user}, {role} \
         WHERE NOT EXISTS (SELECT 1 FROM demo_org_members WHERE org_id = {org} AND user_id = {user})"
    )
    .execute(person.tx)
    .await?;
    Ok(true)
}

pub fn page_routes() -> Router<AppState> {
    Router::new()
        .route(declare("/orgs"), get(index))
        .route(declare("/orgs/{id}/sso"), post(connect))
        .route(declare("/orgs/{id}/sso/disconnect"), post(disconnect))
        .verify_authorized()
}

fn on(state: &AppState) -> Result<(), AppError> {
    if AuthConfig::from_state(state).org_sso_on() {
        Ok(())
    } else {
        Err(AppError::NotFound("Not found".into()))
    }
}

/// `GET /demo/orgs`: the organizations whoever asks owns, with their connections.
async fn index(
    State(state): State<AppState>,
    _user: CurrentUser,
    authz: Authz,
    db: ScopedDb,
    v: View,
) -> Result<Response, AppError> {
    on(&state)?;
    let mine = authz.filter::<Org>("o", OrgAction::Manage);
    let rows = sql!("SELECT o.id, o.name FROM demo_orgs o WHERE {mine} ORDER BY o.id")
        .all(&db)
        .await?;
    let mut orgs = Vec::new();
    for row in &rows {
        let (id, name): (i64, String) = (row.try_get("", "id")?, row.try_get("", "name")?);
        let connection = org_sso::find(&state, id).await.map_err(refused)?;
        orgs.push(serde_json::json!({
            "id": id,
            "name": name,
            "connection": connection.map(|c| serde_json::json!({
                "name": c.name,
                "issuer": c.issuer,
                "client_id": c.client_id,
                "callback_url": c.callback_url,
                "domains": c.domains.iter().map(|d| d.domain.as_str()).collect::<Vec<_>>(),
            })),
        }));
    }
    Ok(v.render("demo/orgs/index", serde_json::json!({ "orgs": orgs })))
}

#[rwfw_macros::input(authorize = can_on(OrgAction::Manage, Org, "id"))]
#[derive(serde::Deserialize, Validate)]
pub struct ConnectForm {
    pub name: String,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
}

/// `POST /demo/orgs/{id}/sso`: the owner connects the organization's provider, or changes it.
async fn connect(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
    input: ConnectForm,
) -> Result<Redirect, AppError> {
    on(&state)?;
    authz.find::<Org>(&db, id, OrgAction::Manage).await?;
    let given = Connection::new(
        input.name,
        input.issuer,
        input.client_id,
        input.client_secret,
    );
    org_sso::connect(&state, id, given).await.map_err(refused)?;
    Ok(Redirect::to(&route!("/demo/orgs")))
}

async fn disconnect(
    State(state): State<AppState>,
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<Redirect, AppError> {
    on(&state)?;
    authz.find::<Org>(&db, id, OrgAction::Manage).await?;
    let tx = db.begin().await?;
    org_sso::disconnect(&state, &tx, id)
        .await
        .map_err(refused)?;
    tx.commit().await?;
    Ok(Redirect::to(&route!("/demo/orgs")))
}

/// What the form shows beside the field that did not serve.
fn refused(error: OrgSsoError) -> AppError {
    let field = match &error {
        OrgSsoError::Name => "name",
        OrgSsoError::ClientId => "client_id",
        OrgSsoError::ClientSecret => "client_secret",
        OrgSsoError::Issuer
        | OrgSsoError::Provider
        | OrgSsoError::SharedIssuer
        | OrgSsoError::TooMany
        | OrgSsoError::OtherIssuer => "issuer",
        _ => return AppError::Internal(error.into()),
    };
    AppError::Validation(HashMap::from([(
        field.to_string(),
        vec![error.to_string()],
    )]))
}
