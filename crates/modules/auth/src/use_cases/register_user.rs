use crate::models::user;
use crate::repositories::user_repo::{CreateUser, UserRepository};
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use std::collections::HashMap;
use validator::Validate;

/// The sign-up form: anyone may send it (the route answers 404 first when registration is closed,
/// see `RegistrationOpen`). The page validates it live (`data-controller="precognition"`), the
/// taken email included.
#[rwfw_macros::input(authorize = anyone, check = email_is_free)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct RegisterUserInput {
    #[validate(length(min = 1, max = 255, message = "Name is required"))]
    pub name: String,
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
    #[validate(length(min = 8, message = "Password must be at least 8 characters"))]
    pub password: String,
    #[validate(must_match(other = "password", message = "Passwords do not match"))]
    pub password_confirmation: String,
    pub return_to: Option<String>,
}

/// "Email already taken", on submit and live. Only for a well-formed email, and only when the
/// email is one of the fields being validated. The use case checks again for two sign-ups at
/// once.
async fn email_is_free(
    input: &RegisterUserInput,
    auth: &mut Authorize<'_>,
) -> Result<(), AppError> {
    if !auth.validates("email") || !validator::ValidateEmail::validate_email(&input.email) {
        return Ok(());
    }
    // With the confirmation on, the sign-up answers the same with and without an account: the
    // owner of the address gets a mail instead.
    if auth.state().email_confirmation() != rwfw_core::auth::EmailConfirmation::Off {
        return Ok(());
    }
    // The live check counts in `auth.register.check.ip`; a submit already counted in
    // `auth.register.ip` (`SignUpCounted`).
    if rwfw_core::precognition::is_precognitive(&auth.parts().headers)
        && let Some(ip) = auth.parts().extensions.get::<ClientIp>()
        && let Err(limited) = auth
            .state()
            .limits
            .rate(crate::limits::REGISTER_CHECK_IP)
            .hit_ip(ip)
            .await
    {
        let message = crate::limits::message(&limited, crate::limits::Attempts::SignUp);
        return Err(AppError::TooManyRequests {
            retry_after: limited.retry_after(),
            errors: HashMap::from([("email".to_string(), vec![message])]),
        });
    }
    let repo = UserRepository::new(auth.state().db.clone());
    if repo
        .find_by_email(&input.email)
        .await
        .map_err(AppError::Internal)?
        .is_some()
    {
        return Err(email_taken());
    }
    Ok(())
}

fn email_taken() -> AppError {
    AppError::Validation(HashMap::from([(
        "email".to_string(),
        vec!["Email already taken".to_string()],
    )]))
}

pub struct RegisterUserOutput {
    pub user: user::Model,
}

pub struct RegisterUserUseCase;

impl RegisterUserUseCase {
    pub async fn execute(
        &self,
        repo: &UserRepository,
        input: RegisterUserInput,
    ) -> Result<RegisterUserOutput, AppError> {
        // `#[input]` checks these rules for the route. A caller that builds the input itself (a
        // seed, an admin screen, a test) gets them here: name, email, password length and the
        // confirmation (`must_match`).
        input
            .validate()
            .map_err(rwfw_core::validation::into_app_error)?;

        // `email_is_free` checked the email for the route; this covers a sign-up with the same
        // email that got in between, and a caller that skips the route.
        if repo
            .find_by_email(&input.email)
            .await
            .map_err(AppError::Internal)?
            .is_some()
        {
            return Err(email_taken());
        }

        // Create user
        let user = repo
            .create(CreateUser {
                name: input.name,
                email: input.email,
                password: input.password,
            })
            .await
            .map_err(AppError::from)?;

        tracing::info!(user_id = %user.id, "User registered");
        Ok(RegisterUserOutput { user })
    }
}
