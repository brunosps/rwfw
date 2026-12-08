use crate::config::{AuthConfig, PasswordLoginOn};
use crate::strategies::local::LocalAuthStrategy;
use crate::use_cases::login_user::{LoginUserInput, LoginUserUseCase};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use std::collections::HashMap;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

/// GET /auth/login - Show login page. It renders even with every sign-in route
/// off, so an app can override the template; the default one hides what is off.
async fn get(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    v: View,
) -> Response {
    let return_to = query.get("return_to").and_then(|value| safe_return_to(value));
    let config = AuthConfig::from_state(&state);
    v.render(
        "auth/login",
        serde_json::json!({
            "passwordLogin": config.password_login,
            "registration": config.registration,
            "ssoProviders": config.login_providers(),
            "return_to": return_to
        }),
    )
}

/// POST /auth/login - Process login. 404 when `auth.password_login` is off (`PasswordLoginOn`);
/// a form with errors (a wrong password included) goes back to the login page.
async fn post(
    _on: PasswordLoginOn,
    State(state): State<AppState>,
    input: LoginUserInput,
) -> Result<Response, AppError> {
    let config = AuthConfig::from_state(&state);
    let strategy = LocalAuthStrategy::new();
    let return_to = input.return_to.as_deref().and_then(safe_return_to);
    let target = return_to.as_deref().unwrap_or("/home").to_string();

    let output = LoginUserUseCase.execute(&strategy, &state.db, input).await?;
    let ttl = config.session_ttl;
    let token = rwfw_core::auth::create_session(&state.db, output.user_id, ttl, None, None)
        .await
        .map_err(AppError::Internal)?;
    let mut response = Redirect::to(&target).into_response();
    rwfw_core::auth::append_set_cookie(
        &mut response,
        rwfw_core::auth::session_cookie(&token, ttl, !state.config.is_development()),
    );
    Ok(response)
}

fn safe_return_to(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with('/') && !value.starts_with("//") && !value.contains("://") {
        Some(value.to_string())
    } else {
        None
    }
}
