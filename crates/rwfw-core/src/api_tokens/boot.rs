//! What the app keeps of its API tokens, and the boot's checks of them.

use std::collections::HashMap;
use std::time::Duration;

use sea_orm::DatabaseConnection;

use super::config::ApiTokensConfig;
use super::kind::{Kind, OwnerCheck};
use super::{CALLS, ISSUED, ISSUED_PER_HOUR};
use crate::app::AppState;
use crate::error::AppError;

/// The section and the types of `RwfwApp::api_tokens`.
#[derive(Debug, Default)]
pub(crate) struct ApiTokens {
    pub(crate) config: ApiTokensConfig,
    kinds: HashMap<&'static str, Kind>,
}

impl ApiTokens {
    pub(crate) fn is_on(&self) -> bool {
        self.config.enabled
    }

    /// The limits of the calls and of the creations. The app may change them by name, in `limits:`.
    pub(crate) fn declare_limits(&self, limits: &mut crate::limits::Limits) {
        if !self.is_on() {
            return;
        }
        let module = std::mem::replace(&mut limits.module, "rwfw".to_string());
        if self.config.per_token > 0 {
            limits.rate(CALLS, self.config.per_token, Duration::from_secs(60));
        }
        limits.rate(ISSUED, ISSUED_PER_HOUR, Duration::from_secs(60 * 60));
        limits.module = module;
    }

    pub(crate) fn kind(&self, name: &str) -> Option<&Kind> {
        self.kinds.get(name)
    }

    /// Whether `role` is a role of the type `kind`, which takes tokens.
    pub(crate) fn knows(&self, state: &AppState, kind: &str, role: &str) -> bool {
        match (state.authz.types.get(kind), self.kinds.get(kind)) {
            (Some(registered), _) => {
                registered.parent.is_none() && registered.roles.contains(&role)
            }
            (None, Some(kind)) => kind.roles.contains(&role),
            (None, None) => false,
        }
    }

    pub(crate) async fn owner_holds(&self, check: OwnerCheck<'_>) -> Result<bool, AppError> {
        if let Some(registered) = check.state.authz.types.get(check.kind) {
            let roles = (registered.account_roles)(
                check.state,
                check.db,
                check.resource_id,
                check.tenant.unwrap_or_default(),
                check.user,
            )
            .await?;
            return Ok(roles.contains(&check.role));
        }
        match self.kinds.get(check.kind) {
            Some(kind) => kind.holds(check).await,
            None => Ok(false),
        }
    }
}

/// The checks of the boot, once the migrations ran.
pub(crate) async fn check(
    db: &DatabaseConnection,
    config: ApiTokensConfig,
    kinds: Vec<Kind>,
    registry: &crate::authz::Registry,
) -> anyhow::Result<ApiTokens> {
    let mut named = HashMap::new();
    for kind in kinds {
        let name = kind.name;
        if name.trim().is_empty() || kind.roles.is_empty() {
            anyhow::bail!("api_tokens: a Kind needs a name and at least one role (`{name}`)");
        }
        if registry.types.contains_key(name) {
            anyhow::bail!(
                "api_tokens: `{name}` is declared with RwfwApp::resource, whose Policy says what a \
                 token does (token_passes): take its Kind out"
            );
        }
        if named.insert(name, kind).is_some() {
            anyhow::bail!("api_tokens: the Kind `{name}` is declared twice");
        }
    }
    if config.enabled {
        for (table, why) in [
            ("rwfw_api_tokens", "run the app's migrate command"),
            ("auth_users", "the tokens need the accounts of mod-auth"),
            ("auth_sessions", "the tokens need the sessions of mod-auth"),
        ] {
            if !crate::auth::has_table(db, table).await? {
                anyhow::bail!("api_tokens is on and the table {table} does not exist: {why}");
            }
        }
        let policies = registry
            .all
            .iter()
            .any(|registration| !registration.token_actions.is_empty());
        if !policies && named.is_empty() {
            anyhow::bail!(
                "api_tokens is on and no type takes a token: implement Policy::token_passes, or \
                 declare a Kind with RwfwApp::api_tokens"
            );
        }
    }
    if config.enabled && !super::review::is_heard() {
        tracing::info!(
            target: "rwfw::api_tokens",
            "nobody listens to ApiTokensNeedReview: when someone who saw a token of a resource \
             changes the password, only the list of its tokens says so"
        );
    }
    Ok(ApiTokens {
        config,
        kinds: named,
    })
}
