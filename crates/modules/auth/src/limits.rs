//! The rate limits of mod-auth (R21), on by default. All are sensitive: an address and an email
//! are personal data (LGPD), so their keys are stored as an HMAC (`RWFW_SECRET_KEY`).
//!
//! An app changes one in its config, `limits.rates.auth.login.ip: { limit: 50 }`, or turns it off
//! with `enabled: false`. The guide is `docs/LIMITS.md`; the reasoning, `docs/AUTH.md`.

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::{AppError, ValidationFailed};
use rwfw_core::i18n::{self, Locale};
use rwfw_core::limits::{Fail, Hit, Limited, Limits};
use rwfw_core::schedule::Units;

/// Every `POST /auth/login` whose form validates, by the client's address.
pub const LOGIN_IP: &str = "auth.login.ip";
/// Each sign-in attempt, by the email (lowercase) and the client's address together: the strict
/// lock, which leaves the account's owner alone when they come from another address.
pub const LOGIN_EMAIL_IP: &str = "auth.login.email_ip";
/// Each sign-in attempt, by the email (lowercase): the ceiling on guesses at one account from
/// every address.
pub const LOGIN_EMAIL: &str = "auth.login.email";
/// Every `POST /auth/register`, the form that does not validate included, by address.
pub const REGISTER_IP: &str = "auth.register.ip";
/// The live check of the sign-up email (`Precognition`), by address.
pub const REGISTER_CHECK_IP: &str = "auth.register.check.ip";
/// The start of an SSO sign-in, and a callback with an invalid `state`, by address.
pub const SSO_IP: &str = "auth.sso.ip";
/// The start of a sign-in with the company's account, and a callback of one with an invalid
/// `state`, by address. More than [`SSO_IP`]: an office comes out by one address.
pub const ORG_SSO_IP: &str = "auth.org_sso.ip";
/// Every `org_sso::connect`, by the organization: the server goes to an address its customer types.
pub const ORG_SSO_CONNECT: &str = "auth.org_sso.connect";
/// Every "Forgot your password?" sent, by address.
pub const FORGOT_IP: &str = "auth.password.forgot.ip";
/// Every "Forgot your password?" sent, by the email typed (its canonical form), with an account
/// or not.
pub const FORGOT_EMAIL: &str = "auth.password.forgot.email";
/// Every new password sent from a link, by address.
pub const RESET_IP: &str = "auth.password.reset.ip";
/// Every sign-up with the confirmation on, by the email.
pub const REGISTER_EMAIL: &str = "auth.register.email";
/// Every confirmation sent from a link, by address.
pub const CONFIRM_IP: &str = "auth.email.confirm.ip";
/// Every "Send me a link" of the confirmation, by address.
pub const RESEND_IP: &str = "auth.email.resend.ip";
/// Every "Send me a link" of the confirmation, by the email.
pub const RESEND_EMAIL: &str = "auth.email.resend.email";
/// Every change of email asked for, by the user: it checks the password, so it fails closed.
pub const CHANGE_USER: &str = "auth.email.change.user";
/// Every undo of a change of email sent, by address.
pub const REVERT_IP: &str = "auth.email.revert.ip";
/// Every mail someone not signed in asked for, by its recipient, in the worker: the flood of one
/// mailbox through every route together, but the sign-in links.
pub const MAIL_TO: &str = "auth.mail.to";
/// Every "Send me a link to sign in", by address.
pub const LINK_IP: &str = "auth.link.ip";
/// Every "Send me a link to sign in", by the email typed and the address together.
pub const LINK_EMAIL_IP: &str = "auth.link.email_ip";
/// Every sign-in link mailed, by its recipient, in the worker. Apart from `auth.mail.to`: a
/// stranger who asks for resets does not keep the owner from signing in.
pub const LINK_TO: &str = "auth.link.to";
/// Every POST of the page of a sign-in link or of an invite that signs in, by address.
pub const LINK_OPEN: &str = "auth.link.open";

/// Every POST of the page of a guest's link, by address.
pub const GUEST_OPEN: &str = "auth.guest.open";
/// Every "Send me a new link" of a guest, by address.
pub const GUEST_IP: &str = "auth.guest.again.ip";
/// Every "Send me a new link" of a guest, by the grant: in an hour, and in a day. How many links an
/// address gets, whoever asks, is `auth.guest_links_per_email`.
pub const GUEST_HOUR: &str = "auth.guest.again.hour";
pub const GUEST_DAY: &str = "auth.guest.again.day";

/// Each code of the second step typed, by the account and the address together.
pub const SECOND_FACTOR_IP: &str = "auth.second_factor.ip";
/// Each code of an authenticator typed, by the account, in a day: the ceiling on guesses from every
/// address. Only who passed the first step types one, and a recovery code does not count here.
pub const SECOND_FACTOR_DAY: &str = "auth.second_factor.day";

/// The declaration, from `Module::limits`.
pub fn declare(limits: &mut Limits) {
    limits.rate(LOGIN_IP, 20, 1.minutes()).sensitive();
    limits
        .rate(LOGIN_EMAIL_IP, 5, 15.minutes())
        .on_error(Fail::Closed)
        .sensitive();
    limits
        .rate(LOGIN_EMAIL, 100, 1.hours())
        .on_error(Fail::Closed)
        .sensitive();
    limits.rate(REGISTER_IP, 10, 15.minutes()).sensitive();
    limits.rate(REGISTER_CHECK_IP, 60, 1.minutes()).sensitive();
    limits.rate(SSO_IP, 30, 1.minutes()).sensitive();
    limits.rate(ORG_SSO_IP, 120, 1.minutes()).sensitive();
    limits.rate(ORG_SSO_CONNECT, 10, 10.minutes()).sensitive();
    limits.rate(FORGOT_IP, 10, 15.minutes()).sensitive();
    limits.rate(FORGOT_EMAIL, 5, 1.hours()).sensitive();
    limits.rate(RESET_IP, 20, 15.minutes()).sensitive();
    limits.rate(REGISTER_EMAIL, 5, 1.hours()).sensitive();
    limits.rate(CONFIRM_IP, 30, 1.minutes()).sensitive();
    limits.rate(RESEND_IP, 10, 15.minutes()).sensitive();
    limits.rate(RESEND_EMAIL, 3, 1.hours()).sensitive();
    limits
        .rate(CHANGE_USER, 5, 1.hours())
        .on_error(Fail::Closed)
        .sensitive();
    limits.rate(REVERT_IP, 10, 15.minutes()).sensitive();
    limits.rate(MAIL_TO, 5, 1.hours()).sensitive();
    limits.rate(LINK_IP, 60, 15.minutes()).sensitive();
    limits.rate(LINK_EMAIL_IP, 3, 15.minutes()).sensitive();
    limits.rate(LINK_TO, 10, 1.hours()).sensitive();
    limits.rate(LINK_OPEN, 30, 1.minutes()).sensitive();
    limits.rate(GUEST_OPEN, 30, 1.minutes()).sensitive();
    limits.rate(GUEST_IP, 20, 15.minutes()).sensitive();
    limits.rate(GUEST_HOUR, 3, 1.hours()).sensitive();
    limits.rate(GUEST_DAY, 10, 24.hours()).sensitive();
    limits
        .rate(SECOND_FACTOR_IP, 5, 15.minutes())
        .on_error(Fail::Closed)
        .sensitive();
    limits
        .rate(SECOND_FACTOR_DAY, 30, 24.hours())
        .on_error(Fail::Closed)
        .sensitive();
}

/// What a refusal is about, for its message.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Attempts {
    SignIn,
    SignUp,
    /// "Forgot your password?"
    Reset,
    /// A new password from a link.
    NewPassword,
    Confirm,
    Resend,
    Change,
    Revert,
    /// "Send me a link to sign in".
    Link,
    /// The page of a sign-in link.
    Open,
    /// The page of a guest's link.
    Guest,
    /// The code of the second step.
    SecondFactor,
}

impl Attempts {
    /// The keys of the refusal: with the wait, without one, and of a limit that is unavailable.
    /// Each sentence is whole in the catalog, one of each for each kind.
    fn keys(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Attempts::SignIn => (
                i18n::key!("auth.limits.sign_in.wait"),
                i18n::key!("auth.limits.sign_in.no_wait"),
                i18n::key!("auth.limits.sign_in.unavailable"),
            ),
            Attempts::SignUp => (
                i18n::key!("auth.limits.sign_up.wait"),
                i18n::key!("auth.limits.sign_up.no_wait"),
                i18n::key!("auth.limits.sign_up.unavailable"),
            ),
            Attempts::Reset => (
                i18n::key!("auth.limits.reset.wait"),
                i18n::key!("auth.limits.reset.no_wait"),
                i18n::key!("auth.limits.reset.unavailable"),
            ),
            Attempts::NewPassword => (
                i18n::key!("auth.limits.new_password.wait"),
                i18n::key!("auth.limits.new_password.no_wait"),
                i18n::key!("auth.limits.new_password.unavailable"),
            ),
            Attempts::Confirm => (
                i18n::key!("auth.limits.confirm.wait"),
                i18n::key!("auth.limits.confirm.no_wait"),
                i18n::key!("auth.limits.confirm.unavailable"),
            ),
            Attempts::Resend => (
                i18n::key!("auth.limits.resend.wait"),
                i18n::key!("auth.limits.resend.no_wait"),
                i18n::key!("auth.limits.resend.unavailable"),
            ),
            Attempts::Change => (
                i18n::key!("auth.limits.change.wait"),
                i18n::key!("auth.limits.change.no_wait"),
                i18n::key!("auth.limits.change.unavailable"),
            ),
            Attempts::Revert => (
                i18n::key!("auth.limits.revert.wait"),
                i18n::key!("auth.limits.revert.no_wait"),
                i18n::key!("auth.limits.revert.unavailable"),
            ),
            Attempts::Link => (
                i18n::key!("auth.limits.link.wait"),
                i18n::key!("auth.limits.link.no_wait"),
                i18n::key!("auth.limits.link.unavailable"),
            ),
            Attempts::Guest => (
                i18n::key!("auth.limits.guest.wait"),
                i18n::key!("auth.limits.guest.no_wait"),
                i18n::key!("auth.limits.guest.unavailable"),
            ),
            Attempts::SecondFactor => (
                i18n::key!("auth.limits.second_factor.wait"),
                i18n::key!("auth.limits.second_factor.no_wait"),
                i18n::key!("auth.limits.second_factor.unavailable"),
            ),
            Attempts::Open => (
                i18n::key!("auth.limits.sign_in.wait"),
                i18n::key!("auth.limits.sign_in.no_wait"),
                i18n::key!("auth.limits.sign_in.unavailable"),
            ),
        }
    }
}

/// The wait as the message says it: in seconds under a minute, in minutes from there, always
/// rounded up. The number and the key of its plural text.
fn wait_amount(wait: Duration) -> (u64, &'static str) {
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    if secs < 60 {
        (secs.max(1), i18n::key!("auth.duration.second"))
    } else {
        (secs.div_ceil(60), i18n::key!("auth.duration.minute"))
    }
}

/// "Too many sign-in attempts. Try again in 3 minutes.", in `locale`.
pub(crate) fn too_many(locale: &Locale, attempts: Attempts, wait: Option<Duration>) -> String {
    let (with_wait, no_wait, _) = attempts.keys();
    let Some(wait) = wait else {
        return locale.t(no_wait);
    };
    let (n, unit) = wait_amount(wait);
    let wait = locale.t_n(unit, i64::try_from(n).unwrap_or(i64::MAX), &[]);
    locale.t_with(with_wait, &[("wait", &wait)])
}

/// The message of a refusal, as the page shows it.
pub(crate) fn message(locale: &Locale, limited: &Limited, attempts: Attempts) -> String {
    if limited.is_unavailable() {
        let (_, _, unavailable) = attempts.keys();
        return locale.t(unavailable);
    }
    too_many(locale, attempts, limited.retry_after())
}

/// The answer to a refusal of a form: the 429 (or the 503 of a limit that fails closed while its
/// database fails) with the message on the `email` field. The shared-props layer turns it into a
/// redirect back to the page for a form posted from one, as a wrong password; other requests keep
/// the JSON.
pub(crate) fn refused(state: &AppState, limited: Limited, attempts: Attempts) -> Response {
    refused_on(state, limited, attempts, "email")
}

/// [`refused`] with the message on `field`.
pub(crate) fn refused_on(
    state: &AppState,
    limited: Limited,
    attempts: Attempts,
    field: &str,
) -> Response {
    let message = message(&crate::locale_of(state), &limited, attempts);
    let errors = HashMap::from([(field.to_string(), vec![message])]);
    if limited.is_unavailable() {
        let mut response = AppError::from(limited).into_response();
        response.extensions_mut().insert(ValidationFailed(errors));
        return response;
    }
    AppError::TooManyRequests {
        retry_after: limited.retry_after(),
        errors,
    }
    .into_response()
}

/// One sign-in attempt, counted before the password is checked: the slots are taken in the
/// UPSERT, so 50 attempts at once on one email check the password 5 times at most.
pub(crate) struct SignIn {
    state: AppState,
    ip: ClientIp,
    email: String,
    pair: Hit,
    account: Hit,
}

impl SignIn {
    /// Count the attempt in the three limits, or answer the refusal. A refusal of the account's
    /// ceiling gives the pair's slot back: that attempt never happened.
    pub(crate) async fn start(
        state: &AppState,
        ip: &ClientIp,
        email: &str,
    ) -> Result<Self, Response> {
        state
            .limits
            .rate(LOGIN_IP)
            .hit_ip(ip)
            .await
            .map_err(|limited| refused(state, limited, Attempts::SignIn))?;
        Self::for_account(state, ip, email).await
    }

    /// The two limits of the account, without the address's: a password typed on a link's page
    /// (the confirmation) counts as a sign-in of the account.
    pub(crate) async fn for_account(
        state: &AppState,
        ip: &ClientIp,
        email: &str,
    ) -> Result<Self, Response> {
        let limits = &state.limits;
        let email = rwfw_core::auth::email_key(email);
        let pair = limits
            .rate(LOGIN_EMAIL_IP)
            .hit_with_ip(&email, ip)
            .await
            .map_err(|limited| refused(state, limited, Attempts::SignIn))?;
        let account = match limits.rate(LOGIN_EMAIL).hit(&email).await {
            Ok(hit) => hit,
            Err(limited) => {
                pair.undo().await;
                return Err(refused(state, limited, Attempts::SignIn));
            }
        };
        Ok(Self {
            state: state.clone(),
            ip: ip.clone(),
            email,
            pair,
            account,
        })
    }

    /// The right password: the pair starts over, and the success does not count in the
    /// account's ceiling.
    pub(crate) async fn succeeded(self) {
        let limits = &self.state.limits;
        limits
            .rate(LOGIN_EMAIL_IP)
            .reset_with_ip(&self.email, &self.ip)
            .await;
        self.account.undo().await;
    }

    /// A failure that is not an attempt (the database, the password check busy): both slots go
    /// back.
    pub(crate) async fn undo(self) {
        self.pair.undo().await;
        self.account.undo().await;
    }
}

/// A link's form was sent: the email's sign-in limits start over for this address, as after the
/// right password. Who proved the mailbox is not left locked out.
pub(crate) async fn reset_sign_in(state: &AppState, ip: &ClientIp, email: &str) {
    let email = rwfw_core::auth::email_key(email);
    state
        .limits
        .rate(LOGIN_EMAIL_IP)
        .reset_with_ip(&email, ip)
        .await;
    state.limits.rate(LOGIN_EMAIL).reset(&email).await;
}

/// Count `name` by the client's address: the refusal is the form's answer, with the message on
/// `field`.
pub(crate) async fn by_ip(
    state: &AppState,
    ip: &ClientIp,
    name: &str,
    attempts: Attempts,
    field: &str,
) -> Result<(), Response> {
    state
        .limits
        .rate(name)
        .hit_ip(ip)
        .await
        .map(|_| ())
        .map_err(|limited| refused_on(state, limited, attempts, field))
}

/// Count `name` by an email's canonical form.
pub(crate) async fn by_email(
    state: &AppState,
    email: &str,
    name: &str,
    attempts: Attempts,
    field: &str,
) -> Result<(), Response> {
    state
        .limits
        .rate(name)
        .hit(&rwfw_core::auth::email_key(email))
        .await
        .map(|_| ())
        .map_err(|limited| refused_on(state, limited, attempts, field))
}

/// Count `name` by an email's canonical form and the address together.
pub(crate) async fn by_email_ip(
    state: &AppState,
    email: &str,
    ip: &ClientIp,
    name: &str,
    attempts: Attempts,
    field: &str,
) -> Result<(), Response> {
    state
        .limits
        .rate(name)
        .hit_with_ip(&rwfw_core::auth::email_key(email), ip)
        .await
        .map(|_| ())
        .map_err(|limited| refused_on(state, limited, attempts, field))
}

/// An extractor that counts a POST in a limit by address before its form is read: the refusal
/// goes back to the page with the message on a field.
macro_rules! counted_by_ip {
    ($(#[$doc:meta])* $name:ident, $limit:expr, $attempts:expr, $field:expr) => {
        $(#[$doc])*
        pub struct $name;

        impl FromRequestParts<AppState> for $name {
            type Rejection = Response;

            async fn from_request_parts(
                parts: &mut Parts,
                state: &AppState,
            ) -> Result<Self, Response> {
                let ip = ClientIp::from_request_parts(parts, state)
                    .await
                    .map_err(IntoResponse::into_response)?;
                by_ip(state, &ip, $limit, $attempts, $field).await?;
                Ok(Self)
            }
        }
    };
}

counted_by_ip!(
    /// `POST /auth/password/reset/{token}`: `auth.password.reset.ip`.
    NewPasswordCounted,
    RESET_IP,
    Attempts::NewPassword,
    "password"
);
counted_by_ip!(
    /// `POST /auth/email/confirm/{token}`: `auth.email.confirm.ip`.
    ConfirmCounted,
    CONFIRM_IP,
    Attempts::Confirm,
    "password"
);
counted_by_ip!(
    /// `POST /auth/email/revert/{token}`: `auth.email.revert.ip`.
    RevertCounted,
    REVERT_IP,
    Attempts::Revert,
    "email"
);
counted_by_ip!(
    /// `POST /auth/link/{token}` and `POST /auth/invite/{token}`: `auth.link.open`.
    LinkOpened,
    LINK_OPEN,
    Attempts::Open,
    "email"
);

counted_by_ip!(
    /// `POST /auth/guest/{token}`: `auth.guest.open`.
    GuestOpened,
    GUEST_OPEN,
    Attempts::Guest,
    "email"
);
counted_by_ip!(
    /// `POST /auth/guest` and `POST /auth/guest/{token}/again`: `auth.guest.again.ip`.
    GuestAsked,
    GUEST_IP,
    Attempts::Link,
    "email"
);

/// Extractor of `POST /auth/register`, before the form's input: it counts every sign-up sent in
/// `auth.register.ip`, the form that does not validate included (the taken email answers from
/// inside the form's extractor, before the handler). A live validation goes through without
/// counting; `auth.register.check.ip` counts it.
pub struct SignUpCounted;

impl FromRequestParts<AppState> for SignUpCounted {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        if rwfw_core::precognition::is_precognitive(&parts.headers) {
            return Ok(Self);
        }
        let ip = ClientIp::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        state
            .limits
            .rate(REGISTER_IP)
            .hit_ip(&ip)
            .await
            .map_err(|limited| refused(state, limited, Attempts::SignUp))?;
        Ok(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sentences themselves are checked against the catalog in
    /// `crates/rwfw-app/tests/auth_i18n.rs`.
    #[test]
    fn the_wait_is_in_minutes_or_seconds_rounded_up() {
        let at = |secs: f64| wait_amount(Duration::from_secs_f64(secs));
        assert_eq!(at(0.2), (1, "auth.duration.second"));
        assert_eq!(at(59.0), (59, "auth.duration.second"));
        assert_eq!(at(59.5), (1, "auth.duration.minute"));
        assert_eq!(at(60.0), (1, "auth.duration.minute"));
        assert_eq!(at(61.0), (2, "auth.duration.minute"));
        assert_eq!(at(899.0), (15, "auth.duration.minute"));
        assert_eq!(at(700.0), (12, "auth.duration.minute"));
    }
}
