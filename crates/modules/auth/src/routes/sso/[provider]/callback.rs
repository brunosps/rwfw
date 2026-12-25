use crate::config::AuthConfig;
use crate::pages::Session;
use crate::sso;
use crate::repositories::oauth_repo::OauthRepository;
use crate::strategies::oidc;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::RedirectExt;
use serde::Deserialize;
use rwfw_macros::route;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Every answer takes the state cookie out.
async fn get(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    ip: ClientIp,
    session: Session,
    locale: Locale,
    Query(query): Query<CallbackQuery>,
) -> Response {
    let mut response = callback(state, provider, headers, ip, session, locale, query).await;
    rwfw_core::auth::append_set_cookie(&mut response, sso::expired_state_cookie());
    response
}

async fn callback(
    state: AppState,
    provider: String,
    headers: HeaderMap,
    ip: ClientIp,
    session: Session,
    locale: Locale,
    query: CallbackQuery,
) -> Response {
    let config = AuthConfig::from_state(&state);
    if !config.sso {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(error) = query.error {
        tracing::warn!(
            provider = %provider,
            error = %error,
            description = ?query.error_description,
            "OIDC provider returned an error"
        );
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_cancelled")));
    }

    let Some(code) = query.code else {
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_missing_code")));
    };
    let Some(returned_state) = query.state else {
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_missing_state")));
    };

    let Some(provider_config) = config.oidc.providers.get(&provider) else {
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.unknown_provider")));
    };

    // The browser that started the sign-in finishes it.
    if !sso::state_matches(&headers, &returned_state) {
        let _ = state.limits.rate(crate::limits::SSO_IP).hit_ip(&ip).await;
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_expired_state")));
    }

    let repo = OauthRepository::new(state.db.clone());
    let Some(saved_state) = (match repo.take_login_state(&provider, &returned_state).await {
        Ok(saved_state) => saved_state,
        Err(error) => {
            tracing::warn!(error = %error, provider = %provider, "Failed to load OIDC state");
            return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_invalid_state")));
        }
    }) else {
        // Not limited before: the IdP's code is single use and would be lost. A state that is not
        // ours counts in the start's limit.
        let _ = state.limits.rate(crate::limits::SSO_IP).hit_ip(&ip).await;
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_expired_state")));
    };

    let redirect_url = callback_url(config.oidc.redirect_base_url.as_deref(), &provider);
    let (identity, id_token) = match oidc::exchange_code(
        &state.cache,
        &provider,
        provider_config,
        &redirect_url,
        &code,
        &saved_state.nonce,
        &saved_state.pkce_verifier,
    )
    .await
    {
        Ok(pair) => pair,
        Err(error) => {
            tracing::warn!(error = %error, provider = %provider, "OIDC callback failed");
            return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_failed")));
        }
    };

    let signed_in = session.user().map(|user| user.id);
    let user_id = match sso::resolve(&state, &identity, provider_config.require_verified_email, signed_in).await {
        Ok(sso::Outcome::SignIn(user_id)) => user_id,
        Ok(sso::Outcome::Refused(refusal)) => {
            tracing::info!(provider = %provider, ?refusal, "SSO sign-in refused");
            let message = refusal.translated(&locale, &provider_config.display_name(&provider));
            let to = match refusal {
                sso::Refusal::PasswordFirst => {
                    sso::login_then(&route!("/auth/sso/{provider}/start", provider = provider))
                }
                _ => route!("/auth/login"),
            };
            return Redirect::to(&to).with_error(message);
        }
        Err(error) => {
            tracing::warn!(error = %error, provider = %provider, "Failed to resolve OIDC user");
            return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_not_allowed")));
        }
    };

    let ttl = config.session_ttl;
    let token = match sso::enter(&state, &identity, &id_token, user_id).await {
        Ok(Some(token)) => token,
        Ok(None) => {
            return Redirect::to(&route!("/auth/login"))
                .with_error(locale.t(i18n::key!("auth.flash.sso_not_allowed")));
        }
        Err(error) => {
            tracing::warn!(error = %error, provider = %provider, "Failed to create RWFW session");
            return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.session_failed")));
        }
    };

    let target = saved_state.return_to.as_deref().unwrap_or("/home");
    let mut response = Redirect::to(target).with_success(locale.t(i18n::key!("auth.flash.signed_in_sso")));
    rwfw_core::auth::append_set_cookie(
        &mut response,
        rwfw_core::auth::session_cookie(&token, ttl, sso::secure_cookie(&state, &headers)),
    );
    response
}

fn callback_url(base_url: Option<&str>, provider: &str) -> String {
    let base_url = base_url.unwrap_or("http://localhost:3000").trim_end_matches('/');
    format!("{base_url}/auth/sso/{provider}/callback")
}
