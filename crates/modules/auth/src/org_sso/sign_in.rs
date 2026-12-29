//! The way back from an organization's provider (R36): one transaction from the check of the
//! domains to the session, so that a refusal of the app's function keeps nothing.

use rwfw_core::app::AppState;
use sea_orm::TransactionTrait;
use uuid::Uuid;

use super::rules::{self, Answer, Denied};
use super::{OnSignIn, OrgSignIn, Row};
use crate::entry::{self, Method};
use crate::repositories::oauth_repo::ExternalIdentity;
use crate::sso::{self, Refusal, Resolved, Source};

/// How a sign-in ended.
#[derive(Debug)]
pub(crate) enum Settled {
    /// The session's token.
    In(String),
    /// The organization disconnected its provider meanwhile.
    Gone,
    /// The provider does not speak for this person.
    Denied(Denied),
    /// The table of `sso::resolve` refused.
    Refused(Refusal),
    /// The app's [`OnSignIn`] said no.
    ByTheApp,
}

/// Sign in whoever the provider of `connection` answered for.
///
/// The connection is locked first, and its domains are read again: they may have changed while the
/// person was at the provider. Then the email's key and the account, as every flow of mod-auth.
pub(crate) async fn settle(
    state: &AppState,
    connection: Uuid,
    answer: Answer,
    session: Option<&str>,
) -> anyhow::Result<Settled> {
    let rule = state.get::<OnSignIn>()?;
    let txn = state.db.begin().await?;
    let Some(row) = Row::share(&txn, connection).await? else {
        return Ok(Settled::Gone);
    };
    let domains = row.domains(&txn).await?;
    let email = match rules::speaks_for(&row.issuer, &answer, &domains) {
        Ok(email) => email,
        Err(denied) => return Ok(Settled::Denied(denied)),
    };
    // The id is the issuer too, which nobody reads: the person may have the identity of the
    // app's own Google button and the company's, and `UNIQUE (issuer, subject)` takes both.
    let provider = row.id.to_string();
    let name = answer
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&email);
    let identity = ExternalIdentity {
        issuer: provider.clone(),
        subject: answer.subject,
        // The domain is the company's: its provider is who confirms the mailbox.
        email_verified: true,
        name: name.chars().take(255).collect(),
        claims: answer.claims,
        provider,
        email,
    };
    let source = Source::Org { domains: &domains };
    let (user_id, created, blocked) =
        match sso::resolve_in(state, &txn, &identity, source, session).await? {
            Resolved::Account {
                user_id,
                created,
                blocked,
            } => (user_id, created, blocked),
            Resolved::Refused(refusal) => return Ok(Settled::Refused(refusal)),
        };
    // A blocked account only gets to `/auth/blocked` (R40): the app does not hear of it.
    if !blocked {
        let person = OrgSignIn {
            tx: &txn,
            org: &row.org,
            user_id,
            email: &identity.email,
            name: &identity.name,
            claims: &identity.claims,
            created,
        };
        let lets_in = rule
            .ask(person)
            .await
            .map_err(|error| anyhow::anyhow!("the app's OnSignIn failed: {error}"))?;
        if !lets_in {
            return Ok(Settled::ByTheApp);
        }
    }
    let method = Method::OrgSso {
        connection: &identity.provider,
    };
    let token = entry::enter(state, &txn, user_id, method).await?;
    txn.commit().await?;
    tracing::info!(user_id = %user_id, org = %row.org, created, "Signed in by the organization's provider");
    Ok(Settled::In(token))
}
