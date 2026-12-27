use crate::strategies::local::{LocalAuthStrategy, not_blocked};
use crate::strategies::{AuthError, AuthRequest, AuthResult, AuthStrategy};
use rwfw_core::error::AppError;
use rwfw_core::i18n;
use validator::Validate;

/// The login form: anyone may send it (the route answers 404 first when password login is off,
/// see `PasswordLoginOn`). A wrong password comes back from the use case as a validation error,
/// and the form goes back with the email kept.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct LoginUserInput {
    #[validate(email(message = "auth.errors.invalid_email"))]
    pub email: String,
    #[validate(length(min = 1, message = "auth.errors.password_required"))]
    pub password: String,
    pub return_to: Option<String>,
}

pub struct LoginUserOutput {
    pub user_id: sea_orm::prelude::Uuid,
    pub name: String,
    pub email: String,
}

pub struct LoginUserUseCase;

impl LoginUserUseCase {
    /// The person of an email and a password, for a door of the app's own. A blocked account gets
    /// the 403 `account_blocked`, with any strategy.
    pub async fn execute(
        &self,
        strategy: &dyn AuthStrategy,
        db: &sea_orm::DatabaseConnection,
        input: LoginUserInput,
    ) -> Result<LoginUserOutput, AppError> {
        let req = request(input)?;
        let result = strategy.authenticate(db, &req).await.map_err(refusal)?;
        not_blocked(db, result.user_id).await.map_err(refusal)?;
        Ok(logged_in(result))
    }

    /// [`execute`](Self::execute) by the account's password, with the hash it matched.
    pub(crate) async fn by_password(
        &self,
        db: &sea_orm::DatabaseConnection,
        input: LoginUserInput,
    ) -> Result<(LoginUserOutput, String), AppError> {
        let req = request(input)?;
        let (result, hash) = LocalAuthStrategy::new()
            .check(db, &req)
            .await
            .map_err(refusal)?;
        Ok((logged_in(result), hash))
    }
}

fn request(input: LoginUserInput) -> Result<AuthRequest, AppError> {
    input
        .validate()
        .map_err(rwfw_core::validation::into_app_error)?;
    Ok(AuthRequest {
        email: input.email,
        password: input.password,
    })
}

fn logged_in(result: AuthResult) -> LoginUserOutput {
    tracing::info!(user_id = %result.user_id, "User logged in");
    LoginUserOutput {
        user_id: result.user_id,
        name: result.name,
        email: result.email,
    }
}

/// Only wrong credentials say "Invalid email or password"; a failure of the database keeps its 500
/// (and the password check busy, its 503).
fn refusal(error: AuthError) -> AppError {
    match error {
        AuthError::InvalidCredentials => invalid_credentials(),
        AuthError::Infra(error) => error,
    }
}

pub(crate) fn invalid_credentials() -> AppError {
    AppError::Validation(
        [(
            "email".into(),
            vec![i18n::key!("auth.errors.invalid_credentials").into()],
        )]
        .into_iter()
        .collect(),
    )
}
