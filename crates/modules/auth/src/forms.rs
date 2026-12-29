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

/// "Sign in with your company's account": the email says which company.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct OrgSsoInput {
    #[validate(email(message = "auth.errors.invalid_email"))]
    pub email: String,
    #[serde(default)]
    pub return_to: Option<String>,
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

/// The code of the second step, on the page that asks for it and on the one that sets it up.
#[rwfw_macros::input(authorize = anyone)]
#[derive(serde::Deserialize, Validate)]
pub struct CodeInput {
    #[serde(default)]
    #[validate(length(min = 1, message = "auth.errors.code_required"))]
    pub one_time_code: String,
    #[serde(default)]
    pub return_to: Option<String>,
}

/// The page of the second factor: what to do (`off` or `codes`), with a code.
#[rwfw_macros::input(authorize = anyone)]
#[derive(serde::Deserialize, Validate)]
pub struct SecondFactorInput {
    pub action: String,
    #[serde(default)]
    #[validate(length(min = 1, message = "auth.errors.code_required"))]
    pub one_time_code: String,
}

/// `/auth/confirm`: a code, the password, or nothing (sign in again), as the page asks.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Default, serde::Deserialize, Validate)]
pub struct ConfirmAgainInput {
    #[serde(default)]
    pub one_time_code: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub return_to: Option<String>,
}

/// "Send me a link to sign in".
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct LoginLinkRequestInput {
    #[validate(email(message = "auth.errors.invalid_email"))]
    pub email: String,
    #[serde(default)]
    pub return_to: Option<String>,
}

/// The page of a sign-in link: nothing, the account's password, or a new one in its place.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, Default, serde::Deserialize, Validate)]
pub struct LoginLinkInput {
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    #[validate(length(min = 8, message = "auth.errors.password_too_short"))]
    pub new_password: Option<String>,
    /// Checked by [`LoginLinkInput::confirmed`]: `must_match` does not compare two `Option`s.
    #[serde(default)]
    pub new_password_confirmation: Option<String>,
}

impl LoginLinkInput {
    /// The new password and its confirmation are the same text, or neither came.
    pub fn confirmed(&self) -> bool {
        self.new_password == self.new_password_confirmation
    }
}

/// The page of an invite that signs in: a button.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, Default, serde::Deserialize, Validate)]
pub struct InviteInput {}

/// The page of a guest's link: a button, and with another account signed in, whether it signs out
/// (`sign_out=1`).
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, Default, serde::Deserialize, Validate)]
pub struct GuestOpenInput {
    #[serde(default)]
    pub sign_out: Option<String>,
}

/// "Send me a new link", by a guest whose link was used.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, Default, serde::Deserialize, Validate)]
pub struct GuestAgainInput {}

/// "Send me a new link", by a guest whose access ended: which one, of the browser's.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct GuestGrantInput {
    pub grant: uuid::Uuid,
}

/// A guest leaves this browser: a button.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, Default, serde::Deserialize, Validate)]
pub struct GuestLeaveInput {}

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
