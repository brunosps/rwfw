//! `/auth/sso`: "Sign in with your company's account" (`auth.org_sso`). The email says which
//! organization the person is of, and the browser goes to its provider.
//!
//! The sign-in starts by a form with the CSRF token, never by a link: the provider of an
//! organization is of a customer of the app, and a ready link would put whoever opened it in an
//! account of the customer's, without a sign of it.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::{RedirectExt, View};
use rwfw_macros::route;
use serde_json::json;
use std::collections::HashMap;

use crate::config::{AuthConfig, OrgSsoOn};
use crate::forms::OrgSsoInput;
use crate::limits::{self, Attempts};
use crate::org_sso::{Row, brief, rules};
use crate::pages::Session;
use crate::repositories::oauth_repo::{CreateLoginState, OauthRepository};
use crate::sso;
use crate::strategies::oidc;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

/// GET: the form, with the email of whoever is signed in: they come back here after typing their
/// password, to link the company's account.
async fn get(
    _on: OrgSsoOn,
    session: Session,
    Query(query): Query<HashMap<String, String>>,
    v: View,
) -> Response {
    let email = session.user().map(|user| user.email.clone());
    let return_to = query
        .get("return_to")
        .and_then(|value| rwfw_core::flash::local_path(value));
    v.render(
        "auth/sso",
        json!({ "email": email, "return_to": return_to }),
    )
}

/// POST: count by address; find the connection by the domain of the email; and go to its
/// provider. A domain nobody confirmed says so on the field.
async fn post(
    _on: OrgSsoOn,
    State(state): State<AppState>,
    ip: ClientIp,
    headers: HeaderMap,
    locale: Locale,
    input: OrgSsoInput,
) -> Result<Response, AppError> {
    if let Err(refused) =
        limits::by_ip(&state, &ip, limits::ORG_SSO_IP, Attempts::SignIn, "email").await
    {
        return Ok(refused);
    }
    let email = input.email.trim();
    let connection = match rules::domain_of(email) {
        Some(domain) => Row::of_domain(&state.db, &domain).await?,
        None => None,
    };
    let Some(connection) = connection else {
        return Err(AppError::Validation(HashMap::from([(
            "email".to_string(),
            vec![i18n::key!("auth.errors.no_company").to_string()],
        )])));
    };

    let provider = connection.id.to_string();
    let back = AuthConfig::from_state(&state).callback_url(&provider);
    let started = async {
        let client = connection.client(&state.config)?;
        let auth = oidc::org_authorization_url(&state, &client, &back, email).await?;
        let cookie = sso::state_cookie(&auth.state, sso::secure_cookie(&state, &headers));
        OauthRepository::new(state.db.clone())
            .save_login_state(CreateLoginState {
                provider,
                state: auth.state,
                nonce: auth.nonce,
                pkce_verifier: auth.pkce_verifier,
                return_to: input
                    .return_to
                    .as_deref()
                    .and_then(rwfw_core::flash::local_path),
                expires_at: (rwfw_core::clock::now() + chrono::Duration::minutes(10))
                    .fixed_offset(),
            })
            .await?;
        anyhow::Ok((auth.authorization_url, cookie))
    };
    match started.await {
        Ok((url, cookie)) => {
            let mut response = Redirect::to(&url).into_response();
            rwfw_core::auth::append_set_cookie(&mut response, cookie);
            Ok(response)
        }
        Err(error) => {
            tracing::warn!(
                org = %connection.org,
                connection = %connection.id,
                error = %brief(&error),
                "Failed to start a sign-in by an organization's provider"
            );
            let message = locale.t(i18n::key!("auth.flash.sso_start_failed"));
            Ok(Redirect::to(&route!("/auth/login")).with_error(message))
        }
    }
}
