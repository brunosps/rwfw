use crate::config::{AuthConfig, RegistrationOpen};
use crate::jobs::{LinkRequest, Request};
use crate::limits::{self, Attempts, SignUpCounted};
use crate::pages::Asked;
use rwfw_core::auth::EmailConfirmation;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::view::RedirectExt;
use crate::repositories::user_repo::UserRepository;
use crate::use_cases::register_user::{RegisterUserInput, RegisterUserUseCase};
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

/// GET /auth/register - Show registration page. It renders even with
/// `auth.registration` off, so an app can override the template; the default
/// one then says registration is closed.
async fn get(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    v: View,
) -> Response {
    let return_to = query.get("return_to").and_then(|value| rwfw_core::flash::local_path(value));
    // The email typed on the login page, unless a failed sign-up left `old` input.
    let email = query.get("email").cloned().unwrap_or_default();
    let config = AuthConfig::from_state(&state);
    v.render(
        "auth/register",
        serde_json::json!({
            "registration": config.registration,
            "return_to": return_to,
            "email": email
        }),
    )
}

/// POST /auth/register - Process registration. 404 when `auth.registration` is off
/// (`RegistrationOpen`); a form with errors (a taken email included) goes back to the sign-up page.
///
/// `SignUpCounted` counts the sign-up in `auth.register.ip` before the form is read.
async fn post(
    _open: RegistrationOpen,
    _counted: SignUpCounted,
    State(state): State<AppState>,
    asked: Asked,
    locale: Locale,
    input: RegisterUserInput,
) -> Result<Response, AppError> {
    if state.email_confirmation() != EmailConfirmation::Off {
        return confirmed_later(&state, &asked, &locale, input).await;
    }
    let config = AuthConfig::from_state(&state);
    let repo = UserRepository::new(state.db.clone());
    let should_assign_admin = rwfw_core::auth::user_count(&state.db)
        .await
        .map(|count| count == 0)
        .unwrap_or(false);
    let return_to = input.return_to.as_deref().and_then(rwfw_core::flash::local_path);
    let target = return_to.as_deref().unwrap_or("/home").to_string();

    let output = RegisterUserUseCase.execute(&repo, input).await?;
    if should_assign_admin {
        rwfw_core::auth::assign_role(&state.db, output.user.id, "admin")
            .await
            .map_err(AppError::Internal)?;
    }

    let ttl = config.session_ttl;
    let token = rwfw_core::auth::create_session(&state.db, output.user.id, ttl, None, None)
        .await
        .map_err(AppError::Internal)?;
    let mut response = Redirect::to(&target).into_response();
    rwfw_core::auth::append_set_cookie(
        &mut response,
        rwfw_core::auth::session_cookie(&token, ttl, !state.config.is_development()),
    );
    Ok(response)
}

/// A sign-up with the confirmation on: count the email, hash the password here, and let the
/// worker decide (`auth.link_request`). Nobody signs in, the answer is the same with and
/// without an account, and the owner of an address that has one gets a mail instead.
async fn confirmed_later(
    state: &AppState,
    asked: &Asked,
    locale: &Locale,
    input: RegisterUserInput,
) -> Result<Response, AppError> {
    if let Err(refused) = limits::by_email(
        state,
        &input.email,
        limits::REGISTER_EMAIL,
        Attempts::SignUp,
        "email",
    )
    .await
    {
        return Ok(refused);
    }
    let password_hash = rwfw_core::auth::hash_password_async(&input.password).await?;
    let email = input.email.trim().to_string();
    let request = LinkRequest::new(
        &state.config,
        Request::Signup {
            email: email.clone(),
            name: input.name,
            password_hash,
        },
    );
    state
        .jobs
        .enqueue(request)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    if asked.json {
        return Ok(crate::pages::json(
            axum::http::StatusCode::ACCEPTED,
            serde_json::json!({ "status": "check_email" }),
        ));
    }
    Ok(
        Redirect::to(&rwfw_macros::route!("/auth/email/sent")).with_success(
            locale.t_with(i18n::key!("auth.flash.check_email"), &[("email", &email)]),
        ),
    )
}
