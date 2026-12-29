use crate::accounts;
use crate::config::{AuthConfig, PasswordLoginOn};
use crate::entry::{self, Method};
use crate::limits::SignIn;
use crate::use_cases::login_user::{LoginUserInput, LoginUserUseCase, invalid_credentials};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use sea_orm::TransactionTrait;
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
    let return_to = query.get("return_to").and_then(|value| rwfw_core::flash::local_path(value));
    let config = AuthConfig::from_state(&state);
    v.render(
        "auth/login",
        serde_json::json!({
            "passwordLogin": config.password_login,
            "passwordReset": config.password_reset,
            "registration": config.registration,
            "loginLink": config.login_link,
            "ssoProviders": config.login_providers(),
            "orgSso": config.org_sso_on(),
            "return_to": return_to
        }),
    )
}

/// POST /auth/login - Process login. 404 when `auth.password_login` is off (`PasswordLoginOn`);
/// a form with errors (a wrong password included) goes back to the login page.
///
/// The attempt counts in the sign-in limits before the password is checked (`crate::limits`): a
/// refusal goes back to the page with "Too many sign-in attempts" on the email.
async fn post(
    _on: PasswordLoginOn,
    State(state): State<AppState>,
    ip: ClientIp,
    input: LoginUserInput,
) -> Result<Response, AppError> {
    let return_to = input.return_to.as_deref().and_then(rwfw_core::flash::local_path);
    let target = return_to.as_deref().unwrap_or("/home").to_string();

    let attempt = match SignIn::start(&state, &ip, &input.email).await {
        Ok(attempt) => attempt,
        Err(refused) => return Ok(refused),
    };
    let (output, hash) = match LoginUserUseCase.by_password(&state.db, input).await {
        Ok(checked) => {
            attempt.succeeded().await;
            checked
        }
        // The form validated before the handler: a validation error here is a wrong password,
        // which keeps its slots.
        Err(error @ AppError::Validation(_)) => return Err(error),
        Err(error) => {
            attempt.undo().await;
            return Err(error);
        }
    };
    // The check of the password takes a while, and a link may have changed it meanwhile and signed
    // every session out: with the account locked, the session is only for the password it has.
    let db_error = |error: sea_orm::DbErr| AppError::Internal(error.into());
    let txn = state.db.begin().await.map_err(db_error)?;
    let account = accounts::lock(&txn, output.user_id).await.map_err(db_error)?;
    if account.and_then(|account| account.password_hash) != Some(hash) {
        return Err(invalid_credentials());
    }
    let token = entry::enter(&state, &txn, output.user_id, Method::Password)
        .await
        .map_err(AppError::Internal)?;
    txn.commit().await.map_err(db_error)?;
    let response = Redirect::to(&target).into_response();
    Ok(entry::signed_in(&state, response, &token))
}
