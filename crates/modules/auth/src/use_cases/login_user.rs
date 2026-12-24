use crate::strategies::{AuthError, AuthRequest, AuthStrategy};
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
    pub async fn execute(
        &self,
        strategy: &dyn AuthStrategy,
        db: &sea_orm::DatabaseConnection,
        input: LoginUserInput,
    ) -> Result<LoginUserOutput, AppError> {
        input
            .validate()
            .map_err(rwfw_core::validation::into_app_error)?;

        let req = AuthRequest {
            email: input.email,
            password: input.password,
        };

        // Only wrong credentials say "Invalid email or password"; a failure of the database keeps
        // its 500 (and the password check busy, its 503).
        let result = strategy
            .authenticate(db, &req)
            .await
            .map_err(|error| match error {
                AuthError::InvalidCredentials => AppError::Validation(
                    [(
                        "email".into(),
                        vec![i18n::key!("auth.errors.invalid_credentials").into()],
                    )]
                    .into_iter()
                    .collect(),
                ),
                AuthError::Infra(error) => error,
            })?;

        tracing::info!(user_id = %result.user_id, "User logged in");
        Ok(LoginUserOutput {
            user_id: result.user_id,
            name: result.name,
            email: result.email,
        })
    }
}
