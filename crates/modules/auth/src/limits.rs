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
}

/// What a refusal is about, for its message.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Attempts {
    SignIn,
    SignUp,
}

impl Attempts {
    fn noun(self) -> (&'static str, &'static str) {
        match self {
            Attempts::SignIn => ("sign-in", "Sign-in"),
            Attempts::SignUp => ("sign-up", "Sign-up"),
        }
    }
}

/// "Too many sign-in attempts. Try again in 3 minutes.": in seconds under a minute, always
/// rounded up.
pub(crate) fn too_many(attempts: Attempts, wait: Option<Duration>) -> String {
    let (noun, _) = attempts.noun();
    let Some(wait) = wait else {
        return format!("Too many {noun} attempts.");
    };
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    let (n, unit) = if secs < 60 {
        (secs.max(1), "second")
    } else {
        (secs.div_ceil(60), "minute")
    };
    let plural = if n == 1 { "" } else { "s" };
    format!("Too many {noun} attempts. Try again in {n} {unit}{plural}.")
}

/// The message of a refusal, as the page shows it.
pub(crate) fn message(limited: &Limited, attempts: Attempts) -> String {
    if limited.is_unavailable() {
        let (_, title) = attempts.noun();
        return format!("{title} is temporarily unavailable. Try again in a moment.");
    }
    too_many(attempts, limited.retry_after())
}

/// The answer to a refusal of a form: the 429 (or the 503 of a limit that fails closed while its
/// database fails) with the message on the `email` field. The shared-props layer turns it into a
/// redirect back to the page for a form posted from one, as a wrong password; other requests keep
/// the JSON.
pub(crate) fn refused(limited: Limited, attempts: Attempts) -> Response {
    let errors = HashMap::from([("email".to_string(), vec![message(&limited, attempts)])]);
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
        let limits = &state.limits;
        let email = email.to_lowercase();
        limits
            .rate(LOGIN_IP)
            .hit_ip(ip)
            .await
            .map_err(|limited| refused(limited, Attempts::SignIn))?;
        let pair = limits
            .rate(LOGIN_EMAIL_IP)
            .hit_with_ip(&email, ip)
            .await
            .map_err(|limited| refused(limited, Attempts::SignIn))?;
        let account = match limits.rate(LOGIN_EMAIL).hit(&email).await {
            Ok(hit) => hit,
            Err(limited) => {
                pair.undo().await;
                return Err(refused(limited, Attempts::SignIn));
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
            .map_err(|limited| refused(limited, Attempts::SignUp))?;
        Ok(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_is_in_minutes_or_seconds_rounded_up() {
        let at = |secs: f64| too_many(Attempts::SignIn, Some(Duration::from_secs_f64(secs)));
        assert_eq!(at(0.2), "Too many sign-in attempts. Try again in 1 second.");
        assert_eq!(
            at(59.0),
            "Too many sign-in attempts. Try again in 59 seconds."
        );
        assert_eq!(
            at(59.5),
            "Too many sign-in attempts. Try again in 1 minute."
        );
        assert_eq!(
            at(60.0),
            "Too many sign-in attempts. Try again in 1 minute."
        );
        assert_eq!(
            at(61.0),
            "Too many sign-in attempts. Try again in 2 minutes."
        );
        assert_eq!(
            at(899.0),
            "Too many sign-in attempts. Try again in 15 minutes."
        );
        assert_eq!(
            too_many(Attempts::SignUp, None),
            "Too many sign-up attempts."
        );
    }
}
