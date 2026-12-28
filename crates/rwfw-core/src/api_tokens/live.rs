//! Whether a token still serves: what the door asks first, and what a request that writes asks
//! again right before its commit.

use sea_orm::{ConnectionTrait, TransactionTrait};
use uuid::Uuid;

use super::kind::{OwnerCheck, Target};
use super::store::{self, Found, Key};
use crate::app::AppState;
use crate::auth::EmailConfirmation;
use crate::error::AppError;
use crate::scope::Scope;

/// Why a value does not serve, for the log. The program gets the same 401 for all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// No token has the value: wrong, revoked or rotated.
    Unknown,
    Expired,
    /// The hours the old value had after a rotation are over.
    Replaced,
    /// The owner's account is gone, or has to confirm its email.
    Account,
    /// The owner changed the password or the email.
    Credentials,
    /// The type is not declared, or does not know the role.
    Undeclared,
    /// The owner lost the role.
    Role,
}

impl Found {
    /// What stops it before anyone asks about the owner's role. The account of the owner stops it when
    /// it is gone, blocked (R40), or not confirmed where the app asks for it.
    pub(super) fn stop(&self, state: &AppState) -> Option<Stop> {
        let key = &self.key;
        if key.expires_at <= crate::clock::now() {
            return Some(Stop::Expired);
        }
        if !self.value_lives {
            return Some(Stop::Replaced);
        }
        if key.owner.is_some() {
            let pending =
                state.email_confirmation() == EmailConfirmation::Required && !self.owner_verified;
            if !self.owner_found || pending {
                return Some(Stop::Account);
            }
            if !self.mark_kept {
                return Some(Stop::Credentials);
            }
        }
        (!state.api_tokens.knows(state, &key.target.kind, &key.role)).then_some(Stop::Undeclared)
    }
}

/// Whether `owner` has `role` on `target`, which a personal token needs. In a transaction of its own
/// (a savepoint of `db`'s) with the tenant and the owner as the user, which the policies of the
/// app's tables may ask for.
pub(super) async fn owner_holds<C>(
    state: &AppState,
    db: &C,
    target: &Target,
    role: &str,
    owner: Uuid,
) -> Result<bool, AppError>
where
    C: ConnectionTrait + TransactionTrait,
{
    let tenant = target.tenant_id();
    let scope = match tenant {
        Some(tenant) => Scope::new().tenant(tenant),
        None => Scope::new(),
    };
    let tx = scope.user(owner).begin(db).await?;
    let check = OwnerCheck {
        db: &tx,
        state,
        user: owner,
        kind: &target.kind,
        resource_id: &target.id,
        role,
        tenant,
    };
    let holds = state.api_tokens.owner_holds(check).await;
    // Only reads: nothing to keep.
    tx.rollback().await?;
    holds
}

/// The token of `hash` read in `db`, up to the owner's role, which needs a transaction.
pub(super) async fn served(
    state: &AppState,
    db: &impl ConnectionTrait,
    hash: &str,
) -> Result<Result<Key, Stop>, AppError> {
    Ok(match store::find(db, hash).await? {
        None => Err(Stop::Unknown),
        Some(found) => match found.stop(state) {
            Some(stop) => Err(stop),
            None => Ok(found.key),
        },
    })
}
