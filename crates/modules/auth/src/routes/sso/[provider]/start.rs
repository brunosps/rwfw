use crate::config::AuthConfig;
use crate::limits;
use crate::sso;
use crate::repositories::oauth_repo::{CreateLoginState, OauthRepository};
use crate::strategies::oidc;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::RedirectExt;
use std::collections::HashMap;
use rwfw_macros::route;

/// `no_prefetch`: starting a login calls the IdP and stores an OIDC state row,
/// so a hover over the link must not do it.
pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).layer(axum::middleware::from_fn(rwfw_core::view::no_prefetch))
}

/// Counts in `auth.sso.ip`: each start calls the IdP (or its kept documents) and stores a state
/// row.
async fn get(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    ip: ClientIp,
    headers: HeaderMap,
    locale: Locale,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let config = AuthConfig::from_state(&state);
    if !config.sso {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Err(limited) = state.limits.rate(limits::SSO_IP).hit_ip(&ip).await {
        let message = limits::message(&locale, &limited, limits::Attempts::SignIn);
        return Redirect::to(&route!("/auth/login")).with_error(&message);
    }
    let Some(provider_config) = config.oidc.providers.get(&provider) else {
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.unknown_provider")));
    };

    let redirect_url = callback_url(config.oidc.redirect_base_url.as_deref(), &provider);
    let auth = match oidc::authorization_url(&state.cache, provider_config, &redirect_url).await {
        Ok(auth) => auth,
        Err(error) => {
            tracing::warn!(error = %error, provider = %provider, "Failed to start OIDC login");
            return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_start_failed")));
        }
    };

    let repo = OauthRepository::new(state.db.clone());
    let return_to = query.get("return_to").and_then(|value| rwfw_core::flash::local_path(value));
    let cookie = sso::state_cookie(&auth.state, sso::secure_cookie(&state, &headers));
    if let Err(error) = repo
        .save_login_state(CreateLoginState {
            provider: provider.clone(),
            state: auth.state,
            nonce: auth.nonce,
            pkce_verifier: auth.pkce_verifier,
            return_to,
            expires_at: (rwfw_core::clock::now() + chrono::Duration::minutes(10)).fixed_offset(),
        })
        .await
    {
        tracing::warn!(error = %error, provider = %provider, "Failed to persist OIDC state");
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_start_failed")));
    }

    let mut response = axum::response::Redirect::to(&auth.authorization_url).into_response();
    rwfw_core::auth::append_set_cookie(&mut response, cookie);
    response
}

fn callback_url(base_url: Option<&str>, provider: &str) -> String {
    let base_url = base_url.unwrap_or("http://localhost:3000").trim_end_matches('/');
    format!("{base_url}/auth/sso/{provider}/callback")
}
