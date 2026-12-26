//! The notice of the tokens to review: someone who saw the value of a token of a resource changed
//! the password or the email. The token goes on, and whoever manages it has to know.

use std::any::TypeId;

use sea_orm::TransactionTrait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::info::{self, TokenInfo, TokenState};
use super::kind::Target;
use crate::app::AppState;
use crate::bus::Message;
use crate::config::AppConfig;
use crate::events::Event;
use crate::jobs::{Enqueue, Job, JobConnection, JobContext, JobError};
use crate::scope::Scope;
use crate::sql::{Sql, sql};
use crate::streams::ChannelError;

/// `user` saw the value of `tokens`, which are of a resource and still serve, and then changed the
/// password or the email, or the account is gone. Dispatched from a job, once for each tenant and
/// in its scope, after the change committed. Only the app knows who manages each resource, so a
/// `#[listener]` of the app tells them:
///
/// ```ignore
/// #[listener(name = "projects.review_tokens")]
/// async fn review_tokens(event: &ApiTokensNeedReview, ctx: &EventContext<'_>) -> Result<(), AppError> {
///     for token in event.tokens.iter().filter(|token| token.kind == Project::KIND) {
///         let project: Uuid = token.target().resource()?;
///         // notify the managers of `project`
///     }
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ApiTokensNeedReview {
    pub user: Uuid,
    pub tokens: Vec<TokenToReview>,
}

/// A token of [`ApiTokensNeedReview`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TokenToReview {
    pub id: Uuid,
    pub name: String,
    pub role: String,
    pub tenant: Option<String>,
    /// The type of the resource.
    pub kind: String,
    /// The resource's id as the table keeps it; [`Target::resource`] reads it by its type.
    pub resource_id: String,
}

impl TokenToReview {
    pub fn target(&self) -> Target {
        Target {
            tenant: self.tenant.clone().unwrap_or_default(),
            kind: self.kind.clone(),
            id: self.resource_id.clone(),
        }
    }
}

impl From<TokenInfo> for TokenToReview {
    fn from(token: TokenInfo) -> Self {
        TokenToReview {
            id: token.id,
            name: token.name,
            role: token.role,
            tenant: token.tenant,
            kind: token.kind,
            resource_id: token.resource_id,
        }
    }
}

impl Event for ApiTokensNeedReview {
    const NAME: &'static str = "ApiTokensNeedReview";

    fn broadcasts(&self) -> Result<Vec<Message>, ChannelError> {
        Ok(Vec::new())
    }
}

/// Whether the app listens: without it nothing is enqueued, and the pages still show the mark.
pub(super) fn is_heard() -> bool {
    !crate::events::listeners_of(TypeId::of::<ApiTokensNeedReview>()).is_empty()
}

/// The live tokens of a resource with a value `user` saw.
fn seen_by(user: Uuid) -> Sql {
    let now = Sql::now();
    sql!(
        "t.user_id IS NULL AND t.revoked_at IS NULL AND t.expires_at > {now} \
         AND (t.secret_by = {user} OR (t.previous_by = {user} AND t.previous_expires_at > {now}))"
    )
}

/// Tell the app which tokens of its resources `user` saw the value of, in the transaction that
/// changed their password or email, or deleted the account. mod-auth calls it where it writes
/// `credentials_changed_at`; an app with an end of account of its own calls it there.
///
/// It enqueues one job for each tenant. Whatever fails is logged: it never undoes the change.
pub async fn notify_review<C: JobConnection>(state: &AppState, db: &C, user: Uuid) {
    if !state.api_tokens.is_on() || !is_heard() {
        return;
    }
    if let Err(error) = enqueue(state, db.__connection(), user).await {
        tracing::error!(
            target: "rwfw::api_tokens",
            %user,
            %error,
            "nobody was told which API tokens to review; their pages show the mark"
        );
    }
}

async fn enqueue<C>(state: &AppState, db: &C, user: Uuid) -> anyhow::Result<()>
where
    C: TransactionTrait,
{
    // A savepoint: on Postgres a statement that fails would take the caller's transaction along.
    let tx = db.begin().await?;
    let done = async {
        let which = seen_by(user);
        let rows = sql!("SELECT DISTINCT t.tenant_id FROM rwfw_api_tokens t WHERE {which}")
            .all(&tx)
            .await?;
        for row in rows {
            let tenant: String = row.try_get("", "tenant_id")?;
            let scope = match tenant.as_str() {
                "" => Scope::new(),
                tenant => Scope::new().tenant(tenant),
            };
            let job = Enqueue::from(Review { user }).scope(scope);
            state.jobs.enqueue_in(&tx, job).await?;
        }
        anyhow::Ok(())
    }
    .await;
    match done {
        Ok(()) => tx.commit().await?,
        Err(error) => {
            tx.rollback().await?;
            return Err(error);
        }
    }
    Ok(())
}

/// The dispatch, in the tenant of the job's scope.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Review {
    user: Uuid,
}

fn on(config: &AppConfig) -> bool {
    is_heard() && config.api_tokens().is_ok_and(|config| config.enabled)
}

impl Job for Review {
    const NAME: &'static str = "rwfw.api_tokens_review";
    const HAS_ON_DEAD: bool = false;
    const WHEN: Option<fn(&AppConfig) -> bool> = Some(on);

    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let tenant = ctx.scope().tenant_id().unwrap_or_default().to_string();
        let which = seen_by(self.user);
        let which = sql!("{which} AND t.tenant_id = {tenant}");
        // Rotated or kept since: nothing to say of it.
        let tokens: Vec<TokenToReview> = info::list(ctx.state(), ctx.db(), which, None)
            .await?
            .into_iter()
            .filter(|token| token.state == TokenState::Review)
            .map(TokenToReview::from)
            .collect();
        if tokens.is_empty() {
            return Ok(());
        }
        let event = ApiTokensNeedReview {
            user: self.user,
            tokens,
        };
        ctx.state().dispatch(ctx.db(), event).await?;
        Ok(())
    }
}

inventory::submit! {
    crate::jobs::JobRegistration::new::<Review>("Review", module_path!())
}
