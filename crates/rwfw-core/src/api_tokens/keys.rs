//! The tokens of a resource, for the page that manages them: with the `Policy` of R33
//! ([`Authz::tokens`], [`Authz::my_tokens`]) or with the rules of the app ([`of_resource`],
//! [`of_person`]).

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseTransaction, TransactionTrait};
use uuid::Uuid;

use super::error::TokenError;
use super::info::{self, TokenInfo};
use super::issue::{Asker, Desk, Rules};
use super::kind::Target;
use super::secret::Secret;
use super::{live, store};
use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::authz::{Actor, Authz, Named, Policy, Principal, guests};
use crate::error::AppError;
use crate::sql::sql;

/// A token to create: a name for people, the role, and how long it lasts.
#[derive(Clone, Debug)]
pub struct NewToken<R> {
    pub(super) name: String,
    role: R,
    pub(super) days: Option<u32>,
    pub(super) no_tenant: bool,
}

impl<R> NewToken<R> {
    pub fn new(name: impl Into<String>, role: R) -> Self {
        NewToken {
            name: name.into(),
            role,
            days: None,
            no_tenant: false,
        }
    }

    /// How many days it lasts, up to `api_tokens.max_ttl_days`. Without it,
    /// `api_tokens.ttl_days`.
    pub fn days(mut self, days: u32) -> Self {
        self.days = Some(days);
        self
    }

    /// The resource has no tenant on purpose, in an app whose own scope resolver does not say
    /// whether it gives one (`ScopeResolver::names_tenant`).
    pub fn no_tenant(mut self) -> Self {
        self.no_tenant = true;
        self
    }
}

/// How to rotate. The old value ends now, unless [`overlap`](Self::overlap) says otherwise.
#[derive(Clone, Debug)]
pub struct Rotate {
    pub(super) seen: String,
    pub(super) overlap: Option<u32>,
    pub(super) leaked: bool,
}

impl Rotate {
    /// The start of the value the page showed ([`TokenInfo::hint`]), from a hidden field: a second
    /// click finds another value there and rotates nothing.
    pub fn seen(hint: impl Into<String>) -> Self {
        Rotate {
            seen: hint.into(),
            overlap: None,
            leaked: false,
        }
    }

    /// The old value serves `hours` more, up to 24 and never past its own date. A value that no
    /// longer served, since its owner changed the password, ends now all the same.
    pub fn overlap(mut self, hours: u32) -> Self {
        self.overlap = Some(hours);
        self
    }

    /// Someone else has the value: every one before the new ends now, whatever `overlap` says.
    pub fn leaked(mut self) -> Self {
        self.leaked = true;
        self
    }
}

/// A token just created or rotated, with the only look at its value.
#[derive(Debug)]
#[non_exhaustive]
pub struct Created {
    pub id: Uuid,
    pub secret: Secret,
    pub expires_at: DateTime<Utc>,
}

/// The rules of a type with a `Policy`.
struct PolicyRules<'a, P: Policy> {
    authz: Authz,
    resource: &'a P,
    /// What whoever creates a token of the resource has to be allowed.
    action: Option<P::Action>,
}

impl<P: Policy> Rules for PolicyRules<'_, P> {
    async fn allow(
        &self,
        tx: &DatabaseTransaction,
        role: &str,
        personal: bool,
    ) -> Result<(), TokenError> {
        let fresh = self.authz.fresh_account(tx).await?;
        if !matches!(fresh.principal(), Principal::User { .. }) {
            return Err(TokenError::SessionEnded);
        }
        if let Some(action) = self.action.filter(|_| !personal) {
            by_the_account(fresh.check_impl(tx, self.resource, action).await?)?;
        }
        let roles = fresh.account_roles(tx, self.resource).await?;
        let may = if personal {
            roles.iter().any(|held| held.name() == role)
        } else {
            may_issue::<P>(&self.authz, &roles, role)
        };
        may.then_some(()).ok_or(TokenError::RoleNotAllowed)
    }
}

/// Whether a person with `roles` gives `role` to a token of the resource: all that the role allows,
/// on every type under the resource, one of theirs allows too, or `Policy::token_roles` says so.
/// The global `admin` lends nothing.
fn may_issue<P: Policy>(authz: &Authz, roles: &[P::Role], role: &str) -> bool {
    let held: Vec<&str> = roles.iter().map(|role| role.name()).collect();
    authz.state.authz.covers(P::KIND, &held, role)
        || roles.iter().any(|held| {
            P::token_roles(*held)
                .iter()
                .any(|given| given.name() == role)
        })
}

/// The account answered, and not a guest's grant next to it.
fn by_the_account(actor: Actor) -> Result<(), TokenError> {
    match actor {
        Actor::User(_) => Ok(()),
        _ => Err(TokenError::SessionRequired),
    }
}

/// The tokens of `resource`, for whoever may do the action given to [`Authz::tokens`]; or only
/// the person's own there, from [`Authz::my_tokens`].
pub struct Keys<'a, P: Policy, C> {
    desk: Desk<'a, C>,
    rules: PolicyRules<'a, P>,
    roles: Vec<P::Role>,
}

impl<P: Policy, C> Keys<'_, P, C> {
    /// The roles this person may give to a token here, for the `select` of the form.
    pub fn roles(&self) -> &[P::Role] {
        &self.roles
    }
}

impl<P: Policy, C: ConnectionTrait + TransactionTrait> Keys<'_, P, C> {
    pub async fn create(&self, token: NewToken<P::Role>) -> Result<Created, TokenError> {
        let role = token.role.name();
        self.desk.create(&self.rules, &token, role).await
    }

    /// The tokens, the live ones first and the last created before: of the resource and the
    /// personal ones of everyone on it, or the person's own.
    pub async fn list(&self) -> Result<Vec<TokenInfo>, AppError> {
        list(&self.desk).await
    }

    /// Put a new value in the token `id`, which keeps its id, name, role and resource. The validity
    /// starts again with the same length.
    pub async fn rotate(&self, id: Uuid, how: Rotate) -> Result<Created, TokenError> {
        self.desk.rotate(&self.rules, id, how).await
    }

    /// End the token `id`, for good. `false` when it had been revoked before.
    pub async fn revoke(&self, id: Uuid) -> Result<bool, TokenError> {
        self.desk.revoke(id).await
    }

    /// Someone looked at a token of the resource in review ([`TokenState::Review`]) and it stays:
    /// the mark goes.
    ///
    /// [`TokenState::Review`]: super::TokenState::Review
    pub async fn keep(&self, id: Uuid) -> Result<(), TokenError> {
        self.desk.keep(&self.rules, id).await
    }
}

async fn list<C>(desk: &Desk<'_, C>) -> Result<Vec<TokenInfo>, AppError>
where
    C: ConnectionTrait + TransactionTrait,
{
    let mut which = store::on(&desk.target);
    if desk.personal {
        let user = desk.asker.user;
        which = sql!("{which} AND t.user_id = {user}");
    }
    info::list(&desk.state, desk.db, which, None).await
}

impl Authz {
    /// The API tokens of `resource` (R35), for whoever may `action` there: a person signed in, who
    /// creates them, rotates them and revokes them.
    ///
    /// ```ignore
    /// let keys = authz.tokens(&db, &project, ProjectAction::ManageKeys).await?;
    /// let new = keys.create(NewToken::new("Site agent", ProjectRole::Author).days(90)).await?;
    /// ```
    pub async fn tokens<'a, P, C>(
        &self,
        db: &'a C,
        resource: &'a P,
        action: P::Action,
    ) -> Result<Keys<'a, P, C>, TokenError>
    where
        P: Policy,
        C: ConnectionTrait + TransactionTrait,
    {
        self.mark();
        let asker = self.asker()?;
        by_the_account(self.check_impl(db, resource, action).await?)?;
        let held = self.account_roles(db, resource).await?;
        let roles = P::Role::ALL
            .iter()
            .copied()
            .filter(|role| may_issue::<P>(self, &held, role.name()))
            .collect();
        self.keys(db, resource, asker, Some(action), roles)
    }

    /// The person's own API tokens on `resource`, with a role they have there: directly, by a
    /// group or inherited. A 404 for whoever has none.
    pub async fn my_tokens<'a, P, C>(
        &self,
        db: &'a C,
        resource: &'a P,
    ) -> Result<Keys<'a, P, C>, TokenError>
    where
        P: Policy,
        C: ConnectionTrait + TransactionTrait,
    {
        self.mark();
        let asker = self.asker()?;
        let roles = self.account_roles(db, resource).await?;
        if roles.is_empty() {
            return Err(TokenError::NotFound);
        }
        self.keys(db, resource, asker, None, roles)
    }

    fn keys<'a, P: Policy, C>(
        &self,
        db: &'a C,
        resource: &'a P,
        asker: Asker,
        action: Option<P::Action>,
        roles: Vec<P::Role>,
    ) -> Result<Keys<'a, P, C>, TokenError> {
        let state = &self.state;
        needs_on(state)?;
        // The same types take a guest's grant: registered, and with no PARENT.
        match guests::store::Target::of(resource).check(state) {
            Ok(()) | Err(guests::store::TargetError::NoTenant(_)) => {}
            Err(problem) => {
                return Err(internal(format!("no API token: {problem}")));
            }
        }
        Ok(Keys {
            desk: Desk {
                state: state.clone(),
                db,
                asker,
                target: Target::of(resource),
                personal: action.is_none(),
            },
            rules: PolicyRules {
                authz: self.clone(),
                resource,
                action,
            },
            roles,
        })
    }

    /// The person signed in, by the session of the request.
    fn asker(&self) -> Result<Asker, TokenError> {
        match self.principal() {
            Principal::User { id, .. } => Asker::new(*id, self.session.as_ref()),
            Principal::Token(_) => Err(TokenError::Other(super::answers::insufficient_scope())),
            Principal::Guest(_) => Err(TokenError::SessionRequired),
            Principal::Anonymous => Err(TokenError::Other(self.nobody())),
        }
    }
}

fn internal(text: String) -> TokenError {
    TokenError::Other(AppError::Internal(anyhow::anyhow!("api_tokens: {text}")))
}

fn needs_on(state: &AppState) -> Result<(), TokenError> {
    if state.api_tokens.is_on() {
        Ok(())
    } else {
        Err(internal(
            "the section is off: set api_tokens.enabled".into(),
        ))
    }
}

/// The rules of a [`Kind`](super::Kind): the app has already said who may, and the type says
/// whether an owner has the role.
struct KindRules<'a> {
    state: AppState,
    target: &'a Target,
    user: Uuid,
}

impl Rules for KindRules<'_> {
    async fn allow(
        &self,
        tx: &DatabaseTransaction,
        role: &str,
        personal: bool,
    ) -> Result<(), TokenError> {
        let known = self.state.api_tokens.kind(&self.target.kind);
        let may = known.is_some_and(|kind| kind.roles.contains(&role))
            && (!personal
                || live::owner_holds(&self.state, tx, self.target, role, self.user).await?);
        may.then_some(()).ok_or(TokenError::RoleNotAllowed)
    }
}

/// The tokens of a [`Target`], where the rules are the app's: [`of_resource`] and [`of_person`].
/// The roles are texts, the ones of its [`Kind`](super::Kind).
pub struct KindKeys<'a, C> {
    desk: Desk<'a, C>,
}

impl<C: ConnectionTrait + TransactionTrait> KindKeys<'_, C> {
    fn rules(&self) -> KindRules<'_> {
        KindRules {
            state: self.desk.state.clone(),
            target: &self.desk.target,
            user: self.desk.asker.user,
        }
    }

    /// As [`Keys::create`].
    pub async fn create(&self, token: NewToken<impl AsRef<str>>) -> Result<Created, TokenError> {
        let role = token.role.as_ref();
        self.desk.create(&self.rules(), &token, role).await
    }

    /// As [`Keys::list`].
    pub async fn list(&self) -> Result<Vec<TokenInfo>, AppError> {
        list(&self.desk).await
    }

    /// As [`Keys::rotate`].
    pub async fn rotate(&self, id: Uuid, how: Rotate) -> Result<Created, TokenError> {
        self.desk.rotate(&self.rules(), id, how).await
    }

    /// As [`Keys::revoke`].
    pub async fn revoke(&self, id: Uuid) -> Result<bool, TokenError> {
        self.desk.revoke(id).await
    }

    /// As [`Keys::keep`].
    pub async fn keep(&self, id: Uuid) -> Result<(), TokenError> {
        self.desk.keep(&self.rules(), id).await
    }
}

/// The tokens of `target`, in an app with rules of its own. **The app checks first**, in the same
/// transaction and with the resource's row locked (`FOR KEY SHARE` on Postgres, so nobody deletes it
/// meanwhile), that `user` may manage them and give the role: here only the session, the
/// [`Kind`](super::Kind) and the limits are checked. It refuses a type of `RwfwApp::resource`,
/// whose way is [`Authz::tokens`].
pub fn of_resource<'a, C>(
    state: &AppState,
    db: &'a C,
    user: &CurrentUser,
    target: &Target,
) -> Result<KindKeys<'a, C>, TokenError> {
    kind_keys(state, db, user, target, false)
}

/// The tokens of `user` on `target`, in an app with rules of its own. The
/// [`Kind::owner_holds`](super::Kind::owner_holds) of the type says whether they have the role; a
/// type without it takes no personal token.
pub fn of_person<'a, C>(
    state: &AppState,
    db: &'a C,
    user: &CurrentUser,
    target: &Target,
) -> Result<KindKeys<'a, C>, TokenError> {
    kind_keys(state, db, user, target, true)
}

fn kind_keys<'a, C>(
    state: &AppState,
    db: &'a C,
    user: &CurrentUser,
    target: &Target,
    personal: bool,
) -> Result<KindKeys<'a, C>, TokenError> {
    needs_on(state)?;
    let name = &target.kind;
    if state.authz.types.contains_key(name.as_str()) {
        return Err(internal(format!(
            "`{name}` has a Policy: use authz.tokens(..) or authz.my_tokens(..)"
        )));
    }
    let Some(kind) = state.api_tokens.kind(name) else {
        return Err(internal(format!(
            "`{name}` is not declared: add a Kind with RwfwApp::api_tokens"
        )));
    };
    if personal && !kind.takes_personal() {
        return Err(internal(format!(
            "`{name}` takes no personal token: give its Kind an `owner_holds`"
        )));
    }
    Ok(KindKeys {
        desk: Desk {
            state: state.clone(),
            db,
            asker: Asker::of(user)?,
            target: target.clone(),
            personal,
        },
    })
}

/// The tokens a person owns, created or saw the value of, on every resource: the page of their
/// account.
pub fn mine<'a, C>(
    state: &AppState,
    db: &'a C,
    user: &CurrentUser,
) -> Result<Mine<'a, C>, TokenError> {
    needs_on(state)?;
    Ok(Mine {
        state: state.clone(),
        db,
        asker: Asker::of(user)?,
    })
}

/// See [`mine`].
pub struct Mine<'a, C> {
    state: AppState,
    db: &'a C,
    asker: Asker,
}

impl<C: ConnectionTrait + TransactionTrait> Mine<'_, C> {
    pub async fn list(&self) -> Result<Vec<TokenInfo>, AppError> {
        let user = self.asker.user;
        let which = sql!(
            "(t.user_id = {user} OR (t.user_id IS NULL AND \
              (t.created_by = {user} OR t.secret_by = {user} OR t.previous_by = {user})))"
        );
        info::list(&self.state, self.db, which, None).await
    }

    /// End a personal token of theirs. One of a resource is for whoever manages it:
    /// [`TokenError::NotFound`].
    pub async fn revoke(&self, id: Uuid) -> Result<bool, TokenError> {
        let user = self.asker.user;
        let row = sql!(
            "SELECT t.tenant_id, t.resource_kind, t.resource_id FROM rwfw_api_tokens t \
              WHERE t.id = {id} AND t.user_id = {user}"
        )
        .optional(self.db)
        .await?
        .ok_or(TokenError::NotFound)?;
        let target = Target {
            tenant: row.try_get("", "tenant_id")?,
            kind: row.try_get("", "resource_kind")?,
            id: row.try_get("", "resource_id")?,
        };
        let desk = Desk {
            state: self.state.clone(),
            db: self.db,
            asker: self.asker.clone(),
            target,
            personal: true,
        };
        desk.revoke(id).await
    }
}

/// Revoke the personal tokens of `user` on `target`, for good, from the app's own code and with no
/// session: when it takes the role and does not want them back with it. How many. Call it after the
/// role is gone, in the same transaction: it waits for a token that is being created there.
pub async fn revoke_for(
    db: &impl ConnectionTrait,
    target: &Target,
    user: Uuid,
    reason: &str,
) -> Result<u64, AppError> {
    store::lock_target(db, target).await?;
    let on = store::on(target);
    let which = sql!("{on} AND t.user_id = {user}");
    Ok(store::revoke(db, which, None, Some(reason)).await?)
}

/// The resource of `target` was deleted: revoke all of its tokens, in the same transaction, or
/// another resource that takes the id would open to them. How many. [`Authz::forget`] does it too,
/// for a type whose memberships are the framework's.
///
/// Delete the resource's row first and call this after: a request of a token that wrote to the
/// resource holds the row, and asks for the token at its commit. The other way around the two wait
/// for each other, and Postgres ends one of them.
pub async fn forget(db: &impl ConnectionTrait, target: &Target) -> Result<u64, AppError> {
    store::lock_target(db, target).await?;
    let on = store::on(target);
    Ok(store::revoke(db, on, None, Some("resource deleted")).await?)
}
