//! What the core knows of the second step of a sign-in (R39): the state of a session, and the
//! gate that sends a person to the page it owes. mod-auth has the pages, the codes and the rest.
//!
//! A session is in one of four states:
//!
//! - it is **blocked** (R40): the account is, and the session is nobody, whatever else it owes;
//! - it **owes the code**: the account has a second factor and the session did not pass it. It is
//!   nobody: [`find_current_user_by_hash`](super::find_current_user_by_hash) does not give its
//!   user, so nothing that reads one sees it, and it lasts [`HALF_TTL`];
//! - it **owes the setup**: `auth.second_factor.required_roles` asks a second factor of the person,
//!   and the session passed none. [`admit`](super::admit) refuses it;
//! - it is complete.

use std::time::Duration;

use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};

use super::CurrentUser;
use crate::error::AppError;

/// How long a session may owe the code.
pub const HALF_TTL: Duration = Duration::from_secs(10 * 60);
/// Where a session that owes the code goes.
pub const CODE_PATH: &str = "/auth/second-factor/code";
/// Where a session that owes the setup goes.
pub const SETUP_PATH: &str = "/auth/second-factor/setup";
/// Where the session of a blocked account goes.
pub const BLOCKED_PATH: &str = "/auth/blocked";
/// How far ahead of the clock a time written by another instance may be.
const AHEAD: chrono::Duration = chrono::Duration::seconds(60);

/// The rules of `auth.second_factor` and `auth.confirm_ttl`, read at the boot.
#[derive(Debug, Clone)]
pub struct SecondFactorRules {
    pub(crate) enabled: bool,
    pub(crate) required_roles: Vec<String>,
    pub(crate) confirm_ttl: Duration,
}

impl Default for SecondFactorRules {
    fn default() -> Self {
        Self {
            enabled: false,
            required_roles: Vec::new(),
            confirm_ttl: Duration::from_secs(15 * 60),
        }
    }
}

impl SecondFactorRules {
    /// `auth.second_factor.enabled`: people may turn it on, and some have to.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The global roles that have to have a second factor; `*` is everybody.
    pub fn required_roles(&self) -> &[String] {
        &self.required_roles
    }

    /// How long a confirmation is worth (`auth.confirm_ttl`).
    pub fn confirm_ttl(&self) -> Duration {
        self.confirm_ttl
    }

    /// Whether a person with `roles` has to have a second factor.
    pub fn obliges<S: AsRef<str>>(&self, roles: &[S]) -> bool {
        self.enabled
            && self
                .required_roles
                .iter()
                .any(|asked| asked == "*" || roles.iter().any(|role| role.as_ref() == asked))
    }
}

/// What a session owes before it is anybody's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Owes {
    /// The code of the second factor the account has.
    Code,
    /// A second factor: the person has to turn one on.
    Setup,
    /// Nothing it can give: the account is blocked.
    Blocked,
}

impl Owes {
    /// The page it goes to.
    pub fn path(self) -> &'static str {
        match self {
            Owes::Code => CODE_PATH,
            Owes::Setup => SETUP_PATH,
            Owes::Blocked => BLOCKED_PATH,
        }
    }

    /// The `code` of the 403 in JSON.
    pub fn code(self) -> &'static str {
        match self {
            Owes::Code => "second_factor_required",
            Owes::Setup => "second_factor_setup_required",
            Owes::Blocked => "account_blocked",
        }
    }

    pub(crate) fn error(self) -> AppError {
        AppError::public(StatusCode::FORBIDDEN, self.code())
            .details(serde_json::json!({ "next": self.path() }))
    }
}

/// Request extension: a session that owes something, and whose it is. No [`CurrentUser`] goes with
/// it. Only the pages of the second step, the confirmation, the block and the sign-out read it.
#[derive(Debug, Clone)]
pub struct HalfSession {
    pub user: CurrentUser,
    pub owes: Owes,
}

/// What the row of a session says of the second step and of the confirmation.
#[derive(Debug, Clone)]
pub(crate) struct Steps {
    /// The account has a second factor.
    pub account_has: bool,
    /// The session passed the second step.
    pub passed: bool,
    /// When the session started.
    pub started: Option<DateTime<Utc>>,
    /// When its person confirmed last ([`Confirmed`](super::Confirmed)).
    pub confirmed_at: Option<DateTime<Utc>>,
}

impl Steps {
    pub(crate) fn owes_code(&self) -> bool {
        self.account_has && !self.passed
    }

    /// Whether a session that owes the code may still give it.
    pub(crate) fn in_time(&self, now: DateTime<Utc>) -> bool {
        self.started
            .is_some_and(|started| within(started, now, HALF_TTL))
    }
}

/// Whether `at` is in the last `ttl` before `now`. A time of the future is not: a clock that went
/// back does not make a session or a confirmation last longer.
pub(crate) fn within(at: DateTime<Utc>, now: DateTime<Utc>, ttl: Duration) -> bool {
    let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::MAX);
    at <= now + AHEAD && now.signed_duration_since(at) < ttl
}

/// Whether the pages of `path` stay open to a session that owes something. They see nobody, but
/// those of the second step, the confirmation and the sign-out. The login sends on, as the rest
/// does: an app's own guard sends to it.
fn open(method: &Method, path: &str) -> bool {
    let entry = matches!(*method, Method::GET | Method::HEAD)
        && matches!(path, "/auth/login" | "/auth/register");
    path.starts_with("/auth/") && !entry
}

/// Whether the gate leaves the request alone: the page is open, or another credential decides it (a
/// program's `Authorization`, the cookie of a `guest`). What the session is worth does not change:
/// [`find_current_user_by_hash`](super::find_current_user_by_hash) and [`admit`](super::admit)
/// refuse it all the same, and a guard that then sends to the login finds the gate there.
pub(crate) fn leaves_alone(method: &Method, uri: &Uri, headers: &HeaderMap, guest: bool) -> bool {
    let path = uri.path();
    open(method, path)
        || ((guest || headers.contains_key(header::AUTHORIZATION)) && !path.starts_with("/auth/"))
}

/// `page?return_to=back`.
pub(crate) fn go(page: &str, back: Option<&str>) -> Response {
    let location = match back {
        Some(back) => {
            let query = serde_urlencoded::to_string([("return_to", back)]).unwrap_or_default();
            format!("{page}?{query}")
        }
        None => page.to_string(),
    };
    super::refused(axum::response::Redirect::to(&location).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_roles_and_the_switch() {
        let mut rules = SecondFactorRules {
            enabled: true,
            required_roles: vec!["admin".into()],
            ..Default::default()
        };
        assert!(rules.obliges(&["editor", "admin"]));
        assert!(!rules.obliges(&["editor"]));
        assert!(!rules.obliges::<&str>(&[]));
        rules.required_roles = vec!["*".into()];
        assert!(rules.obliges::<&str>(&[]));
        rules.enabled = false;
        assert!(!rules.obliges(&["admin"]), "off obliges nobody");
    }

    #[test]
    fn a_time_of_the_future_is_not_recent() {
        let now = Utc::now();
        let ttl = Duration::from_secs(600);
        let ago = |secs| now - chrono::Duration::seconds(secs);
        assert!(within(now, now, ttl));
        assert!(within(ago(599), now, ttl));
        assert!(!within(ago(600), now, ttl));
        assert!(within(ago(-30), now, ttl), "another instance's clock");
        assert!(!within(ago(-3600), now, ttl));
    }

    #[test]
    fn the_login_sends_on_and_the_rest_of_auth_is_open() {
        let get = Method::GET;
        for path in ["/auth/login", "/auth/register", "/", "/home", "/authors"] {
            assert!(!open(&get, path), "{path}");
        }
        for path in [
            CODE_PATH,
            SETUP_PATH,
            BLOCKED_PATH,
            "/auth/confirm",
            "/auth/link/x",
        ] {
            assert!(open(&get, path), "{path}");
        }
        assert!(open(&Method::POST, "/auth/login"), "signing in as another");
    }
}
