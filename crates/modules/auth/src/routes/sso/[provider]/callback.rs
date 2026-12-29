use crate::config::AuthConfig;
use crate::models::oauth_login_state::Model as LoginState;
use crate::org_sso::sign_in::{Settled, settle};
use crate::org_sso::{self, Row, brief};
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
use uuid::Uuid;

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
        // Anybody opens this address, with whatever they write in it.
        tracing::warn!(
            provider = %brief(&provider),
            error = %brief(&error),
            description = ?query.error_description.as_ref().map(brief),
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

    // The id of an organization's connection, or the name of a provider of the config.
    let connection = org_sso::connection_id(&provider).filter(|_| config.org_sso_on());
    let provider_config = config.oidc.providers.get(&provider);
    if connection.is_none() && provider_config.is_none() {
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.unknown_provider")));
    }
    let limit = match connection {
        Some(_) => crate::limits::ORG_SSO_IP,
        None => crate::limits::SSO_IP,
    };

    // The browser that started the sign-in finishes it.
    if !sso::state_matches(&headers, &returned_state) {
        let _ = state.limits.rate(limit).hit_ip(&ip).await;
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
        let _ = state.limits.rate(limit).hit_ip(&ip).await;
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.sso_expired_state")));
    };

    if let Some(connection) = connection {
        return from_an_org(&state, &headers, &session, &locale, connection, code, saved_state).await;
    }
    let Some(provider_config) = provider_config else {
        return Redirect::to(&route!("/auth/login")).with_error(locale.t(i18n::key!("auth.flash.unknown_provider")));
    };
    let redirect_url = config.callback_url(&provider);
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

    let user_id = match sso::resolve(&state, &identity, provider_config.require_verified_email, session.token()).await {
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

    signed_in(&state, &headers, &locale, &token, saved_state.return_to.as_deref())
}

/// The person is in: the session's cookie, and the page they wanted.
fn signed_in(
    state: &AppState,
    headers: &HeaderMap,
    locale: &Locale,
    token: &str,
    return_to: Option<&str>,
) -> Response {
    let ttl = AuthConfig::from_state(state).session_ttl;
    let mut response = Redirect::to(return_to.unwrap_or("/home"))
        .with_success(locale.t(i18n::key!("auth.flash.signed_in_sso")));
    rwfw_core::auth::append_set_cookie(
        &mut response,
        rwfw_core::auth::session_cookie(token, ttl, sso::secure_cookie(state, headers)),
    );
    response
}

/// The answer of an organization's provider (R36), with the `state` already taken. The person is
/// told what helps them; what went wrong with the provider goes to the log.
async fn from_an_org(
    state: &AppState,
    headers: &HeaderMap,
    session: &Session,
    locale: &Locale,
    connection: Uuid,
    code: String,
    saved: LoginState,
) -> Response {
    let to_login = |message: String| Redirect::to(&route!("/auth/login")).with_error(message);
    let failed = |error: anyhow::Error| {
        tracing::warn!(
            connection = %connection,
            error = %brief(&error),
            "A sign-in by an organization's provider failed"
        );
        to_login(locale.t(i18n::key!("auth.flash.sso_failed")))
    };
    let row = match Row::by_id(&state.db, connection).await {
        Ok(Some(row)) => row,
        // Disconnected while the person was there.
        Ok(None) => return to_login(locale.t(i18n::key!("auth.flash.unknown_provider"))),
        Err(error) => return failed(error.into()),
    };
    let back = AuthConfig::from_state(state).callback_url(&connection.to_string());
    let answered = async {
        let client = row.client(&state.config)?;
        oidc::org_exchange_code(state, &client, &back, &code, &saved.nonce, &saved.pkce_verifier)
            .await
    };
    let answer = match answered.await {
        Ok(answer) => answer,
        Err(error) => return failed(error),
    };
    match settle(state, connection, answer, session.token()).await {
        Ok(Settled::In(token)) => {
            signed_in(state, headers, locale, &token, saved.return_to.as_deref())
        }
        Ok(Settled::Gone) => to_login(locale.t(i18n::key!("auth.flash.unknown_provider"))),
        Ok(Settled::Denied(denied)) => {
            tracing::warn!(
                org = %row.org,
                connection = %connection,
                ?denied,
                "An organization's provider answered for somebody it does not speak for"
            );
            to_login(locale.t_with(
                i18n::key!("auth.flash.org_sso_denied"),
                &[("company", &row.name)],
            ))
        }
        Ok(Settled::Refused(refusal)) => {
            tracing::info!(connection = %connection, ?refusal, "SSO sign-in refused");
            let message = refusal.translated(locale, &row.name);
            // They sign in with the password, and come back to link the company's account.
            let to = match refusal {
                sso::Refusal::PasswordFirst => sso::login_then(&route!("/auth/sso")),
                _ => route!("/auth/login"),
            };
            Redirect::to(&to).with_error(message)
        }
        Ok(Settled::ByTheApp) => {
            tracing::info!(connection = %connection, "The app refused a sign-in by an organization's provider");
            to_login(locale.t(i18n::key!("auth.flash.org_sso_refused")))
        }
        Err(error) => failed(error),
    }
}
