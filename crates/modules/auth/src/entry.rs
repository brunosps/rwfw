//! The one way in (R34): every sign-in of mod-auth makes its session here, so the session says how
//! and when it started (`CurrentUser::auth_method`, `authenticated_at`). An app with a way in of its
//! own (its invite, a device's code) uses it too, in place of `rwfw_core::auth::create_session`:
//!
//! ```ignore
//! let txn = state.db.begin().await?;
//! // .. the app checks the person ..
//! let session = mod_auth::entry::enter(&state, &txn, user_id, Method::Invite).await?;
//! txn.commit().await?;
//! Ok(mod_auth::entry::signed_in(&state, Redirect::to("/home").into_response(), &session))
//! ```

use rwfw_core::app::AppState;
use sea_orm::ConnectionTrait;
use uuid::Uuid;

use crate::config::AuthConfig;

pub use crate::pages::signed_in;

/// How a person signed in: `auth_sessions.auth_method`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Method<'a> {
    Password,
    /// A sign-up that signs in at once.
    SignUp,
    /// The link that confirmed the email.
    EmailConfirmation,
    /// "Send me a link to sign in".
    EmailLink,
    /// An invite that signs in.
    Invite,
    /// The provider, and the raw `id_token` the logout sends back to it.
    Sso {
        provider: &'a str,
        id_token: &'a str,
    },
    /// A way in of the app: a short name of its own.
    Other(&'a str),
}

impl<'a> Method<'a> {
    pub fn as_str(self) -> &'a str {
        match self {
            Method::Password => "password",
            Method::SignUp => "sign_up",
            Method::EmailConfirmation => "email_confirmation",
            Method::EmailLink => "email_link",
            Method::Invite => "invite",
            Method::Sso { .. } => "sso",
            Method::Other(name) => name,
        }
    }
}

/// Sign `user_id` in, on `conn` (a transaction that proves who they are, when there is one), and
/// give the session's token: [`signed_in`] puts its cookie on the answer, after the commit.
pub async fn enter(
    state: &AppState,
    conn: &impl ConnectionTrait,
    user_id: Uuid,
    method: Method<'_>,
) -> anyhow::Result<String> {
    let ttl = AuthConfig::from_state(state).session_ttl;
    let (provider, id_token) = match method {
        Method::Sso { provider, id_token } => (Some(provider), Some(id_token)),
        _ => (None, None),
    };
    rwfw_core::auth::create_session_by(conn, user_id, ttl, method.as_str(), provider, id_token)
        .await
}

#[cfg(test)]
mod tests {
    use super::Method;

    #[test]
    fn a_method_has_a_name_of_its_own() {
        let all = [
            Method::Password,
            Method::SignUp,
            Method::EmailConfirmation,
            Method::EmailLink,
            Method::Invite,
            Method::Sso {
                provider: "kc",
                id_token: "x",
            },
        ];
        let mut names: Vec<&str> = all.iter().map(|method| method.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all.len());
        assert!(!names.contains(&"other"), "what create_session writes");
        assert_eq!(Method::Other("device").as_str(), "device");
    }
}
