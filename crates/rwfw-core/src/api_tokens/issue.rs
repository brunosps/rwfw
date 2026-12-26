//! Creating, rotating and revoking: one transaction each, that locks the account of whoever asks
//! and then the resource (to create) or the token, and reads the session again behind the locks, and
//! the role too where a value is made or kept. A request that was held in the middle creates nothing
//! once the password changed.

use std::future::Future;

use chrono::{DateTime, Duration, Utc};
use sea_orm::{ConnectionTrait, DatabaseTransaction, TransactionTrait};
use uuid::Uuid;

use super::error::TokenError;
use super::keys::{Created, NewToken, Rotate};
use super::kind::Target;
use super::secret::Secret;
use super::store::{self, NewKey};
use super::{ISSUED, MAX_ON_RESOURCE, MAX_OVERLAP_HOURS, MAX_PERSONAL};
use crate::app::AppState;
use crate::auth::{CurrentUser, SessionRef};
use crate::error::AppError;

const MAX_NAME: usize = 100;

/// The person who asks, by the session of the request. Nobody else has one.
#[derive(Clone)]
pub(super) struct Asker {
    pub(super) user: Uuid,
    session: SessionRef,
}

impl Asker {
    pub(super) fn new(user: Uuid, session: Option<&SessionRef>) -> Result<Self, TokenError> {
        let session = session.cloned().ok_or(TokenError::SessionRequired)?;
        Ok(Asker { user, session })
    }

    pub(super) fn of(user: &CurrentUser) -> Result<Self, TokenError> {
        Asker::new(user.id, user.session())
    }
}

/// Which role whoever asks may give, read in the transaction, without the cache of the request.
pub(super) trait Rules: Sync {
    fn allow(
        &self,
        tx: &DatabaseTransaction,
        role: &str,
        personal: bool,
    ) -> impl Future<Output = Result<(), TokenError>> + Send;
}

/// The writes on the tokens of one resource, by one person.
pub(super) struct Desk<'a, C> {
    pub(super) state: AppState,
    pub(super) db: &'a C,
    pub(super) asker: Asker,
    pub(super) target: Target,
    /// Only the personal tokens of the asker.
    pub(super) personal: bool,
}

impl<C: ConnectionTrait + TransactionTrait> Desk<'_, C> {
    /// The transaction of a write, with the account locked and the session read again.
    async fn open(&self) -> Result<DatabaseTransaction, TokenError> {
        let tx = self.db.begin().await?;
        if !store::session_lives(&tx, self.asker.user, self.asker.session.hash()).await? {
            tx.rollback().await?;
            return Err(TokenError::SessionEnded);
        }
        Ok(tx)
    }

    /// Commit what `work` did, or undo it.
    async fn close<T>(
        &self,
        tx: DatabaseTransaction,
        done: Result<T, TokenError>,
    ) -> Result<T, TokenError> {
        match done {
            Ok(done) => {
                tx.commit().await?;
                Ok(done)
            }
            Err(error) => {
                tx.rollback().await?;
                Err(error)
            }
        }
    }

    /// One of what a person creates and rotates in an hour.
    async fn count(&self) -> Result<crate::limits::Hit, TokenError> {
        self.state
            .limits
            .rate(ISSUED)
            .hit(&self.asker.user.to_string())
            .await
            .map_err(|limited| TokenError::Other(limited.into()))
    }

    /// A resource without a tenant in an app that has them would make a token that reads the
    /// tables without row-level security of everyone.
    fn check_tenant(&self, no_tenant: bool) -> Result<(), TokenError> {
        let scoping = self.state.scoping();
        if !self.target.tenant.is_empty()
            || !scoping.has_resolver()
            || (no_tenant && !scoping.names_tenant())
        {
            return Ok(());
        }
        Err(TokenError::Other(AppError::Internal(anyhow::anyhow!(
            "api_tokens: the app has a scope resolver and this `{}` says no tenant: implement \
             Resource::tenant (or Target::tenant); where the resolver gives none, say it with \
             NewToken::no_tenant",
            self.target.kind
        ))))
    }

    /// Commit a value that was made, or undo it: one that was refused is not one of the hour's.
    async fn finish(
        &self,
        hit: crate::limits::Hit,
        tx: DatabaseTransaction,
        secret: Secret,
        made: Result<(Uuid, DateTime<Utc>), TokenError>,
    ) -> Result<Created, TokenError> {
        match self.close(tx, made).await {
            Ok((id, expires_at)) => Ok(Created {
                id,
                secret,
                expires_at,
            }),
            Err(error) => {
                hit.undo().await;
                Err(error)
            }
        }
    }

    pub(super) async fn create<R>(
        &self,
        rules: &impl Rules,
        token: &NewToken<R>,
        role: &str,
    ) -> Result<Created, TokenError> {
        let name = token.name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME {
            return Err(TokenError::NameInvalid);
        }
        let config = &self.state.api_tokens.config;
        let days = token.days.unwrap_or(config.ttl_days);
        if !(1..=config.max_ttl_days).contains(&days) {
            return Err(TokenError::DaysOutOfRange {
                max: config.max_ttl_days,
            });
        }
        self.check_tenant(token.no_tenant)?;
        let secret = Secret::generate(config.prefix());
        let expires_at = crate::clock::now() + Duration::days(i64::from(days));

        let hit = self.count().await?;
        let tx = self.open().await?;
        let made = self
            .create_in(&tx, rules, name, role, expires_at, &secret)
            .await
            .map(|id| (id, expires_at));
        self.finish(hit, tx, secret, made).await
    }

    async fn create_in(
        &self,
        tx: &DatabaseTransaction,
        rules: &impl Rules,
        name: &str,
        role: &str,
        expires_at: DateTime<Utc>,
        secret: &Secret,
    ) -> Result<Uuid, TokenError> {
        store::lock_target(tx, &self.target).await?;
        rules.allow(tx, role, self.personal).await?;
        let user = self.asker.user;
        let (every, theirs) = store::count(tx, &self.target, user).await?;
        if self.personal && theirs >= MAX_PERSONAL {
            return Err(TokenError::TooMany { max: MAX_PERSONAL });
        }
        if every >= MAX_ON_RESOURCE {
            return Err(TokenError::TooMany {
                max: MAX_ON_RESOURCE,
            });
        }
        let owner = self.personal.then_some(user);
        if store::name_taken(tx, &self.target, owner, name).await? {
            return Err(TokenError::NameTaken);
        }
        let id = Uuid::now_v7();
        store::insert(
            tx,
            NewKey {
                id,
                target: &self.target,
                name,
                role,
                owner,
                created_by: Some(user),
                expires_at,
                hash: secret.hash(),
                hint: secret.hint(),
            },
        )
        .await?;
        Ok(id)
    }

    /// The token `id` of the resource, locked. In a desk of the asker's own, one of another is not
    /// there.
    async fn locked(
        &self,
        tx: &DatabaseTransaction,
        id: Uuid,
    ) -> Result<store::Locked, TokenError> {
        store::lock(tx, &self.target, id)
            .await?
            .filter(|token| !self.personal || token.owner == Some(self.asker.user))
            .ok_or(TokenError::NotFound)
    }

    pub(super) async fn rotate(
        &self,
        rules: &impl Rules,
        id: Uuid,
        ask: Rotate,
    ) -> Result<Created, TokenError> {
        if ask
            .overlap
            .is_some_and(|hours| !(1..=MAX_OVERLAP_HOURS).contains(&hours))
        {
            return Err(TokenError::OverlapOutOfRange {
                max: MAX_OVERLAP_HOURS,
            });
        }
        let secret = Secret::generate(self.state.api_tokens.config.prefix());
        let hit = self.count().await?;
        let tx = self.open().await?;
        let made = self
            .rotate_in(&tx, rules, id, &ask, &secret)
            .await
            .map(|expires_at| (id, expires_at));
        self.finish(hit, tx, secret, made).await
    }

    async fn rotate_in(
        &self,
        tx: &DatabaseTransaction,
        rules: &impl Rules,
        id: Uuid,
        ask: &Rotate,
        secret: &Secret,
    ) -> Result<DateTime<Utc>, TokenError> {
        let token = self.locked(tx, id).await?;
        let user = self.asker.user;
        // The new value shows to whoever rotates.
        if token.owner.is_some_and(|owner| owner != user) {
            return Err(TokenError::NotYours);
        }
        let now = crate::clock::now();
        if token.revoked || token.expires_at <= now {
            return Err(TokenError::Ended);
        }
        rules.allow(tx, &token.role, token.owner.is_some()).await?;
        if token.hint != ask.seen {
            return Err(TokenError::AlreadyRotated);
        }
        let most = Duration::days(i64::from(self.state.api_tokens.config.max_ttl_days));
        let expires_at = now + (token.expires_at - token.secret_at).min(most);
        // Hours more only for a value that served until now: a change of password killed it.
        let served = token.owner.is_none() || token.mark_kept;
        let overlap = ask
            .overlap
            .filter(|_| served && !ask.leaked)
            .map(|hours| (now + Duration::hours(i64::from(hours))).min(token.expires_at));
        store::rotate(
            tx,
            id,
            user,
            (secret.hash(), secret.hint()),
            expires_at,
            overlap,
        )
        .await?;
        Ok(expires_at)
    }

    /// Whether it was live until now.
    pub(super) async fn revoke(&self, id: Uuid) -> Result<bool, TokenError> {
        let tx = self.open().await?;
        let done = async {
            self.locked(&tx, id).await?;
            let which = crate::sql::sql!("t.id = {id}");
            let revoked = store::revoke(&tx, which, Some(self.asker.user), None).await?;
            Ok(revoked > 0)
        }
        .await;
        self.close(tx, done).await
    }

    pub(super) async fn keep(&self, rules: &impl Rules, id: Uuid) -> Result<(), TokenError> {
        let tx = self.open().await?;
        let done = async {
            let token = self.locked(&tx, id).await?;
            if token.owner.is_some() {
                return Err(TokenError::NotYours);
            }
            if token.revoked || token.expires_at <= crate::clock::now() {
                return Err(TokenError::Ended);
            }
            rules.allow(&tx, &token.role, false).await?;
            store::keep(&tx, id).await?;
            Ok(())
        }
        .await;
        self.close(tx, done).await
    }
}
