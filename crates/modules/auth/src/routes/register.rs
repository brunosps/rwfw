use crate::config::AuthConfig;
use crate::repositories::user_repo::UserRepository;
use crate::use_cases::register_user::{RegisterUserInput, RegisterUserUseCase};
use axum::extract::{Form, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use std::collections::HashMap;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

/// GET /auth/register - Show registration page. It renders even with
/// `auth.registration` off, so an app can override the template; the default
/// one then says registration is closed.
async fn get(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    v: View,
) -> Response {
    let return_to = query.get("return_to").and_then(|value| safe_return_to(value));
    let email = query.get("email").cloned().unwrap_or_default();
    let config = AuthConfig::from_state(&state);
    v.render(
        "auth/register",
        serde_json::json!({
            "registration": config.registration,
            "return_to": return_to,
            "old": { "email": email }
        }),
    )
}

/// POST /auth/register - Process registration. 404 when `auth.registration` is off.
async fn post(
    State(state): State<AppState>,
    v: View,
    Form(input): Form<RegisterUserInput>,
) -> Response {
    let config = AuthConfig::from_state(&state);
    if !config.registration {
        return StatusCode::NOT_FOUND.into_response();
    }
    let repo = UserRepository::new(state.db.clone());
    let use_case = RegisterUserUseCase;
    let should_assign_admin = rwfw_core::auth::user_count(&state.db)
        .await
        .map(|count| count == 0)
        .unwrap_or(false);

    let name = input.name.clone();
    let email = input.email.clone();
    let return_to = input.return_to.as_deref().and_then(safe_return_to);
    let target = return_to.as_deref().unwrap_or("/home").to_string();

    match use_case.execute(&repo, input).await {
        Ok(output) => {
            if should_assign_admin {
                if let Err(error) =
                    rwfw_core::auth::assign_role(&state.db, output.user.id, "admin").await
                {
                    return AppError::Internal(error).into_response();
                }
            }

            let ttl = config.session_ttl;
            match rwfw_core::auth::create_session(&state.db, output.user.id, ttl, None, None).await {
                Ok(token) => {
                    let mut response = Redirect::to(&target).into_response();
                    rwfw_core::auth::append_set_cookie(
                        &mut response,
                        rwfw_core::auth::session_cookie(&token, ttl, !state.config.is_development()),
                    );
                    response
                }
                Err(error) => AppError::Internal(error).into_response(),
            }
        }
        Err(AppError::Validation(errors)) => v.render_status(
            StatusCode::UNPROCESSABLE_ENTITY,
            "auth/register",
            serde_json::json!({
                "registration": true,
                "errors": rwfw_core::validation::first_messages(errors),
                "old": { "name": name, "email": email },
                "return_to": return_to
            }),
        ),
        Err(error) => error.into_response(),
    }
}

fn safe_return_to(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with('/') && !value.starts_with("//") && !value.contains("://") {
        Some(value.to_string())
    } else {
        None
    }
}
