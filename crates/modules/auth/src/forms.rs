//! The forms of the R22a pages. Each route counts its limits before the form is read, and the
//! pages of a link check who is signed in themselves (`SignedIn`), so the forms let anyone in.
//! A `message` is a key of the module's catalogs, translated when the request is answered.

use validator::Validate;

/// "Forgot your password?"
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct ForgotPasswordInput {
    #[validate(email(message = "auth.errors.invalid_email"))]
    pub email: String,
}

/// A new password, on the page of a reset or an invite link.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct NewPasswordInput {
    #[validate(length(min = 8, message = "auth.errors.password_too_short"))]
    pub password: String,
    #[validate(must_match(other = "password", message = "auth.errors.passwords_mismatch"))]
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
    #[validate(email(message = "auth.errors.invalid_email"))]
    pub email: Option<String>,
}

/// The change of the account's email: the new one and the current password.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct ChangeEmailInput {
    #[validate(email(message = "auth.errors.invalid_email"))]
    pub email: String,
    #[validate(length(min = 1, message = "auth.errors.password_required"))]
    pub password: String,
}
