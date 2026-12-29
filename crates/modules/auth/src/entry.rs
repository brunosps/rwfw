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
use rwfw_core::auth::NewSession;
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
    /// The provider of the person's organization, by the id of its connection. The logout ends
    /// the session here only: the one at the company is of all its systems.
    OrgSso {
        connection: &'a str,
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
            Method::OrgSso { .. } => "org_sso",
            Method::Other(name) => name,
        }
    }
}

/// Sign `user_id` in, on `conn` (a transaction that proves who they are, when there is one), and
/// give the session's token: [`signed_in`] puts its cookie on the answer, after the commit.
///
/// The sign-in counts as a confirmation (`rwfw_core::auth::Confirmed`). The session of an account
/// with a second factor owes the code: it opens nothing, and any page sends the person to
/// `/auth/second-factor/code`.
pub async fn enter(
    state: &AppState,
    conn: &impl ConnectionTrait,
    user_id: Uuid,
    method: Method<'_>,
) -> anyhow::Result<String> {
    let ttl = AuthConfig::from_state(state).session_ttl;
    let (provider, id_token) = match method {
        Method::Sso { provider, id_token } => (Some(provider), Some(id_token)),
        Method::OrgSso { connection } => (Some(connection), None),
        _ => (None, None),
    };
    let mut new = NewSession::by(method.as_str());
    new.oidc_provider = provider;
    new.id_token = id_token;
    new.confirmed = true;
    rwfw_core::auth::create_session_with(conn, user_id, ttl, new).await
}

/// Take the session of `token` out. Its live pages stop; the other sessions of the person stay
/// (docs/STREAMS.md).
pub(crate) async fn end_session(state: &AppState, token: &str) {
    match rwfw_core::auth::delete_session(&state.db, token).await {
        Ok(Some(user_id)) => {
            let message = rwfw_core::bus::Message::new(rwfw_core::streams::SIGNED_OUT, user_id);
            if let Err(error) = state.bus.publish(message).await {
                tracing::warn!(error = %error, "Failed to publish auth.signed_out");
            }
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(error = %error, "Failed to delete auth session"),
    }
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
            Method::OrgSso { connection: "id" },
        ];
        let mut names: Vec<&str> = all.iter().map(|method| method.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all.len());
        assert!(!names.contains(&"other"), "what create_session writes");
        assert_eq!(Method::Other("device").as_str(), "device");
    }
}
