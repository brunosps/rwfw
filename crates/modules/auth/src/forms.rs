//! The forms of the R22a pages. Each route counts its limits before the form is read, and the
//! pages of a link check who is signed in themselves (`SignedIn`), so the forms let anyone in.

use validator::Validate;

/// "Forgot your password?"
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct ForgotPasswordInput {
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
}

/// A new password, on the page of a reset or an invite link.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct NewPasswordInput {
    #[validate(length(min = 8, message = "Password must be at least 8 characters"))]
    pub password: String,
    #[validate(must_match(other = "password", message = "Passwords do not match"))]
    pub password_confirmation: String,
}

/// The confirmation of a link: the password, when the page asks for it.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, Default, serde::Deserialize, Validate)]
pub struct ConfirmInput {
    #[serde(default)]
    pub password: Option<String>,
}

/// "Send me a link": the email only when nobody is signed in.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, Default, serde::Deserialize, Validate)]
pub struct ResendInput {
    #[serde(default)]
    #[validate(email(message = "Invalid email address"))]
    pub email: Option<String>,
}

/// The change of the account's email: the new one and the current password.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct ChangeEmailInput {
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
    #[validate(length(min = 1, message = "Password is required"))]
    pub password: String,
}
