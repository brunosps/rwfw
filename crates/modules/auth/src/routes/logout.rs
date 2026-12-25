use crate::config::AuthConfig;
use crate::strategies::oidc;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use std::time::Duration;
use rwfw_macros::route;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::post(post)
}

/// POST /auth/logout — Log out.
///
/// Always clears the local session. For SSO sessions it then performs
/// RP-initiated logout (OIDC `end_session_endpoint`) so the IdP session is
/// terminated too — otherwise "Sign in with <provider>" would silently
/// re-authenticate. Any failure (provider removed, no `end_session_endpoint`,
/// network/timeout) falls back to a local-only logout: logout must never hang
/// on IdP reachability.
///
/// A guest of this browser leaves too (R34): the next person at a shared computer finds neither.
///
/// The response carries `Cache-Control: no-store`. The default layout posts
/// this form without Turbo (`data-turbo="false"`), so the page after it loads
/// from scratch.
async fn post(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let mut response = logout(&state, &headers).await;
    crate::guests::leave(&state, &headers, &mut response).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn logout(state: &AppState, headers: &HeaderMap) -> Response {
    let mut oidc_logout: Option<(String, String)> = None;
    if let Some(token) = rwfw_core::auth::extract_session_token(headers) {
        oidc_logout = rwfw_core::auth::session_oidc(&state.db, &token)
            .await
            .ok()
            .flatten();
        match rwfw_core::auth::delete_session(&state.db, &token).await {
            // The live pages of this session stop; the other sessions of the person stay
            // (docs/STREAMS.md).
            Ok(Some(user_id)) => {
                let message = rwfw_core::bus::Message::new(rwfw_core::streams::SIGNED_OUT, user_id);
                if let Err(error) = state.bus.publish(message).await {
                    tracing::warn!(error = %error, "Failed to publish auth.signed_out");
                }
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(error = %error, "Failed to delete auth session"),
        }
    }

    if let Some((provider, id_token)) = oidc_logout {
        let config = AuthConfig::from_state(state);
        if let Some(provider_config) = config.oidc.providers.get(&provider) {
            let base = config
                .oidc
                .redirect_base_url
                .as_deref()
                .unwrap_or("http://localhost:3000")
                .trim_end_matches('/');
            let post_logout = format!("{base}/auth/login");
            let lookup = tokio::time::timeout(
                Duration::from_secs(5),
                oidc::end_session_url(provider_config, &id_token, &post_logout),
            )
            .await;
            if let Ok(Ok(Some(url))) = lookup {
                let mut response = Redirect::to(&url).into_response();
                rwfw_core::auth::append_set_cookie(
                    &mut response,
                    rwfw_core::auth::expired_session_cookie(),
                );
                return response;
            }
            tracing::warn!(provider = %provider, "RP-initiated logout unavailable; local logout only");
        }
    }

    let mut response = Redirect::to(&route!("/auth/login")).into_response();
    rwfw_core::auth::append_set_cookie(&mut response, rwfw_core::auth::expired_session_cookie());
    response
}
