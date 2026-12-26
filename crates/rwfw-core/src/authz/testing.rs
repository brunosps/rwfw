//! What an app's tests check of its policies.
//!
//! [`matrix`] is the role × action table, for a snapshot. With the `testing` feature,
//! `assert_filter_matches` compares the SQL filter of a list with the check of each row.

use super::{Authz, Load, Named, Policy};
use crate::error::AppError;
use crate::sql::{Sql, sql};
#[cfg(feature = "testing")]
use {
    super::guests::GuestAccess,
    super::{Grant, Principal},
    crate::scope::Scope,
    crate::testing::TestApp,
    std::panic::Location,
    uuid::Uuid,
};

/// The matrix role × action, by name, for a snapshot: a renamed variant breaks the app's test.
pub fn matrix<P: Policy>() -> Vec<(&'static str, Vec<(&'static str, bool)>)> {
    <P::Role as Named>::ALL
        .iter()
        .map(|role| {
            let row = <P::Action as Named>::ALL
                .iter()
                .map(|action| (action.name(), P::allows(*role, *action)))
                .collect();
            (role.name(), row)
        })
        .collect()
}

/// A row where [`Authz::filter`] and [`Authz::find`] disagree.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disagreement<I> {
    pub id: I,
    /// What the filter says: the row is in the list.
    pub in_filter: bool,
    /// What the check says: `find` lets the principal through.
    pub found: bool,
}

/// Compare `authz.filter::<P>(.., action)` with `authz.find::<P>(.., action)` on every row of
/// the type's table, for the principal of `authz`: the rows where they differ, none when they
/// agree. A `find` that fails for another reason than a refusal fails the comparison.
///
/// [`assert_filter_matches`] is this, for each user of a test.
#[doc(hidden)]
pub async fn filter_vs_find<P: Load>(
    authz: &Authz,
    db: &impl sea_orm::ConnectionTrait,
    action: P::Action,
) -> Result<Vec<Disagreement<P::Id>>, AppError> {
    let table = Sql::ident(P::TABLE);
    let column = Sql::ident(P::ID_COLUMN);
    let mut rows = Vec::new();
    for row in sql!("SELECT {column} AS rwfw_id FROM {table}")
        .all(db)
        .await?
    {
        rows.push(<P::Id as super::AuthzId>::read(&row, "rwfw_id")?);
    }
    let condition = authz.filter::<P>("rwfw_cmp", action);
    let mut listed = std::collections::HashSet::new();
    let query =
        sql!("SELECT rwfw_cmp.{column} AS rwfw_id FROM {table} AS rwfw_cmp WHERE {condition}");
    for row in query.all(db).await? {
        listed.insert(<P::Id as super::AuthzId>::read(&row, "rwfw_id")?);
    }
    let mut differences = Vec::new();
    for id in rows {
        let found = match authz.find::<P>(db, id.clone(), action).await {
            Ok(_) => true,
            Err(error) if error.parts().0.is_server_error() => return Err(error),
            Err(_) => false,
        };
        let in_filter = listed.contains(&id);
        if found != in_filter {
            differences.push(Disagreement {
                id,
                in_filter,
                found,
            });
        }
    }
    Ok(differences)
}

/// Fail the test unless, for each of `users`, [`Authz::filter`] lists exactly the rows of the
/// type's table that [`Authz::find`] lets through for `action`. It catches a
/// [`refine`](Policy::refine) without its [`refine_sql`](Policy::refine_sql). The failure names
/// the user, the action and each row where the two disagree.
///
/// A user with a row in `auth_users` is read as a request reads them (the global `admin`, the
/// email to confirm); any other id is a plain user. It reads on the app's own connection, in a
/// transaction of [`Scope::unscoped`](crate::scope::Scope::unscoped), so on Postgres it sees
/// every row of a table with row-level security. The framework's table keeps a tenant in each
/// membership and the filter reads one tenant's: for a type whose resources have a
/// [`tenant`](super::Resource::tenant), use [`assert_filter_matches_in`].
///
/// ```ignore
/// assert_filter_matches::<Project>(&app, &[ana.id, ben.id], ProjectAction::Publish).await;
/// ```
#[cfg(feature = "testing")]
#[track_caller]
pub fn assert_filter_matches<'a, P: Load>(
    app: &'a TestApp,
    users: &'a [Uuid],
    action: P::Action,
) -> impl Future<Output = ()> + 'a {
    assert_in::<P>(app, None, users, action, Location::caller())
}

/// [`assert_filter_matches`] as a request of `tenant`: the transaction's scope has the tenant
/// and the user, and the filter reads that tenant's memberships of the framework's table. It
/// compares the rows the scope sees. Give it the tenant of those rows: where no row-level
/// security hides them (SQLite), a row of another tenant on which the user has a role shows as
/// a difference, because the check reads the row's tenant and the filter the request's.
#[cfg(feature = "testing")]
#[track_caller]
pub fn assert_filter_matches_in<'a, P: Load>(
    app: &'a TestApp,
    tenant: &'a str,
    users: &'a [Uuid],
    action: P::Action,
) -> impl Future<Output = ()> + 'a {
    assert_in::<P>(app, Some(tenant), users, action, Location::caller())
}

#[cfg(feature = "testing")]
async fn assert_in<P: Load>(
    app: &TestApp,
    tenant: Option<&str>,
    users: &[Uuid],
    action: P::Action,
    caller: &'static Location<'static>,
) {
    assert!(
        !users.is_empty(),
        "{caller}: assert_filter_matches compares nothing without a user"
    );
    let mut lines = Vec::new();
    for &user in users {
        let differences = app
            .clock()
            .scope(differences_of::<P>(app, tenant, user, action))
            .await
            .unwrap_or_else(|error| {
                panic!("{caller}: assert_filter_matches, user {user}: {error:?}")
            });
        lines.extend(
            differences
                .iter()
                .map(|difference| difference.line::<P>(format!("user {user}"), action)),
        );
    }
    agree(lines, caller);
}

#[cfg(feature = "testing")]
impl<I: std::fmt::Debug> Disagreement<I> {
    fn line<P: Policy>(&self, who: impl std::fmt::Display, action: P::Action) -> String {
        let says = if self.in_filter {
            "the filter lists it and find refuses it"
        } else {
            "find lets it through and the filter leaves it out"
        };
        format!(
            "  {who}, action {}, {} {:?}: {says}",
            action.name(),
            P::KIND,
            self.id
        )
    }
}

#[cfg(feature = "testing")]
fn agree(lines: Vec<String>, caller: &Location<'_>) {
    assert!(
        lines.is_empty(),
        "{caller}: the filter and find disagree (a refine without its refine_sql?):\n{}",
        lines.join("\n")
    );
}

/// [`assert_filter_matches`] for a guest with `grants` ([`TestApp::guest`] gives one), as a request
/// of a route with `.guests()`: in the tenant of the first grant, when it has one. With `account`,
/// that user is signed in too, and answers where a role of theirs allows the action.
///
/// ```ignore
/// let grant = app.guest(&quote, QuoteRole::Filler).await;
/// assert_filter_matches_guest::<Quote>(&app, &[grant], None, QuoteAction::Fill).await;
/// ```
#[cfg(feature = "testing")]
#[track_caller]
pub fn assert_filter_matches_guest<'a, P: Load>(
    app: &'a TestApp,
    grants: &'a [Grant],
    account: Option<Uuid>,
    action: P::Action,
) -> impl Future<Output = ()> + 'a {
    let caller = Location::caller();
    async move {
        let Some(guest) = GuestAccess::new(String::new(), grants.to_vec()) else {
            panic!("{caller}: assert_filter_matches_guest compares nothing without a grant");
        };
        let who = guest.guest().email;
        let compared = async {
            let tenant = grants[0].tenant.as_deref();
            let mut authz = match account {
                Some(user) => authz_of(app, tenant, user).await?,
                None => {
                    let principal = Principal::Guest(guest.guest());
                    Authz::new(app.state(), principal, tenant.map(str::to_string))
                }
            };
            authz.guest = Some(std::sync::Arc::new(guest));
            compare::<P>(app, &authz, tenant, account, action).await
        };
        let differences = app.clock().scope(compared).await.unwrap_or_else(|error| {
            panic!("{caller}: assert_filter_matches_guest, {who}: {error:?}")
        });
        let lines = differences
            .iter()
            .map(|difference| difference.line::<P>(format!("guest {who}"), action))
            .collect();
        agree(lines, caller);
    }
}

/// [`assert_filter_matches`] for an API token ([`TestApp::token`] and [`TestApp::my_token`] give
/// one), as a request of a route with `.tokens()`: in the token's tenant, with nobody as the user.
///
/// ```ignore
/// let token = app.token(&project, ProjectRole::Author).await;
/// assert_filter_matches_token::<Project>(&app, &token, ProjectAction::Publish).await;
/// ```
#[cfg(feature = "testing")]
#[track_caller]
pub fn assert_filter_matches_token<'a, P: Load>(
    app: &'a TestApp,
    token: &'a crate::testing::TestToken,
    action: P::Action,
) -> impl Future<Output = ()> + 'a {
    let caller = Location::caller();
    async move {
        let hash = crate::auth::token_hash(&token.value);
        let compared = async {
            let found = crate::api_tokens::store::find(app.db(), &hash).await?;
            let Some(found) = found else {
                panic!("{caller}: assert_filter_matches_token: no live token has this value");
            };
            let access = crate::api_tokens::TokenAccess::new(found.key, hash.clone());
            let access = std::sync::Arc::new(access);
            let tenant = access.tenant();
            let authz = Authz::of_token(app.state(), access.clone(), None);
            compare::<P>(app, &authz, tenant, None, action).await
        };
        let differences = app.clock().scope(compared).await.unwrap_or_else(|error| {
            panic!("{caller}: assert_filter_matches_token, {token:?}: {error:?}")
        });
        let lines = differences
            .iter()
            .map(|difference| difference.line::<P>(format!("{token:?}"), action))
            .collect();
        agree(lines, caller);
    }
}

#[cfg(feature = "testing")]
async fn differences_of<P: Load>(
    app: &TestApp,
    tenant: Option<&str>,
    user: Uuid,
    action: P::Action,
) -> Result<Vec<Disagreement<P::Id>>, AppError> {
    let authz = authz_of(app, tenant, user).await?;
    compare::<P>(app, &authz, tenant, Some(user), action).await
}

/// The checks of `user`, read as a request reads them when they have a row in `auth_users`.
#[cfg(feature = "testing")]
async fn authz_of(app: &TestApp, tenant: Option<&str>, user: Uuid) -> Result<Authz, AppError> {
    let state = app.state();
    // Read before the transaction opens, so a small pool is enough.
    let known = crate::auth::existing_users(&state.db, &[user])
        .await?
        .is_some_and(|found| found.contains(&user));
    if known {
        return Authz::of_user_id(state, user, tenant).await;
    }
    let principal = Principal::User {
        id: user,
        admin: false,
    };
    Ok(Authz::new(state, principal, tenant.map(str::to_string)))
}

/// [`filter_vs_find`] in a transaction with the scope of the request.
#[cfg(feature = "testing")]
async fn compare<P: Load>(
    app: &TestApp,
    authz: &Authz,
    tenant: Option<&str>,
    user: Option<Uuid>,
    action: P::Action,
) -> Result<Vec<Disagreement<P::Id>>, AppError> {
    let scope = match tenant {
        Some(tenant) => Scope::new().tenant(tenant),
        None => Scope::unscoped("authz::testing::assert_filter_matches"),
    };
    let scope = match user {
        Some(user) => scope.user(user),
        None => scope,
    };
    let tx = scope.begin(&app.state().db).await?;
    let differences = filter_vs_find::<P>(authz, &tx, action).await?;
    tx.rollback().await?;
    Ok(differences)
}
