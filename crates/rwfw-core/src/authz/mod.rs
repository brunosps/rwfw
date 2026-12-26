//! Authorization by resource: a role on a project, on a vault, on an organization, besides the
//! global roles of `auth` (`docs/AUTH.md`).
//!
//! - **The code declares** the roles and the actions (enums with the derives [`Role`] and
//!   [`Action`]), the matrix between them ([`Policy::allows`]) and the cuts that are not about
//!   the role ([`Policy::refine`], with its SQL half in [`Policy::refine_sql`]).
//! - **The database keeps** only who has which role, in the app's own table, declared at the
//!   boot with [`Memberships`] (or in the framework's `rwfw_memberships`).
//! - **One way to ask**, the same in the handler, the `#[input]`, the channel, the socket, the
//!   job and the template: [`Authz`]. From the declaration the framework writes the check and
//!   the SQL filter of a list, and `testing::assert_filter_matches` compares the two.
//! - **A guest** ([`guests`]) has no account: a grant gives a role on one resource to whoever opens
//!   a link in an email, on the routes the app marks with `.guests()`.

pub(crate) mod admin;
pub(crate) mod boot;
mod check;
mod engine;
pub mod guests;
mod memberships;
pub(crate) mod points;
mod query;
#[cfg(test)]
mod sql_tests;
pub mod testing;
mod verify;

use std::borrow::Cow;
use std::fmt::Debug;

use axum::http::StatusCode;
use uuid::Uuid;

use crate::api_tokens::TokenActor;
use crate::error::AppError;
use crate::sql::Sql;

#[doc(hidden)]
pub use admin::run_for_test;
#[doc(hidden)]
pub use boot::index_warnings;
pub use check::{Access, Authz, Change};
pub use guests::{Actor, Grant, Guest, Guests};
pub use memberships::{Groups, Memberships, TableMemberships};
pub use rwfw_macros::{AuthzAction as Action, AuthzRole as Role};
pub(crate) use verify::{Logged, Marker, VerifyMode, broken, forgot, route_of};
pub use verify::{Refused, VerifyAuthorized};

pub(crate) use check::Registry;
pub(crate) use memberships::Registration;

/// Who asks: nobody signed in, a user, a guest or an API token.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Principal {
    Anonymous,
    /// A user; `admin` is the global `admin` role of `auth`, which passes a check by resource
    /// only where the type says so ([`Policy::admin_passes`]).
    User {
        id: Uuid,
        admin: bool,
    },
    /// Whoever opened a link in an email, on a route with `.guests()` (R34), and no account is
    /// signed in; in a [`Policy::refine`], also with one, when the grant is what answers.
    Guest(Guest),
    /// A program with an API token, on a route with `.tokens()` (R35).
    Token(TokenActor),
}

impl Principal {
    /// The user of an admitted [`CurrentUser`](crate::auth::CurrentUser).
    pub fn user(user: &crate::auth::CurrentUser) -> Self {
        Principal::User {
            id: user.id,
            admin: user.has_role("admin"),
        }
    }

    /// The signed-in account. `None` for a guest and for an API token, which may have an account
    /// behind them ([`Who::user_id`]).
    pub fn user_id(&self) -> Option<Uuid> {
        match self {
            Principal::User { id, .. } => Some(*id),
            Principal::Anonymous | Principal::Guest(_) | Principal::Token(_) => None,
        }
    }

    /// The guest, when it is one.
    pub fn guest(&self) -> Option<&Guest> {
        match self {
            Principal::Guest(guest) => Some(guest),
            _ => None,
        }
    }

    /// The API token, when it is one.
    pub fn token(&self) -> Option<&TokenActor> {
        match self {
            Principal::Token(token) => Some(token),
            _ => None,
        }
    }

    pub fn is_admin(&self) -> bool {
        matches!(self, Principal::User { admin: true, .. })
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for uuid::Uuid {}
    impl Sealed for i32 {}
    impl Sealed for i64 {}
    impl Sealed for String {}
}

/// What an id is in the database, for the queries that compare it with text.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdKind {
    Uuid,
    Int,
    Text,
}

/// The type of a resource's id: `Uuid`, `i32`, `i64` or `String`.
pub trait AuthzId:
    sealed::Sealed + Clone + Eq + std::hash::Hash + Debug + Send + Sync + 'static
{
    #[doc(hidden)]
    const KIND: IdKind;
    /// The id as a bind parameter.
    fn value(&self) -> sea_orm::Value;
    /// The id as `rwfw_memberships.resource_id` keeps it: a `Uuid` without hyphens and in lower
    /// case, an integer in decimal, a `String` as it is.
    fn canonical(&self) -> String;
    /// The id of a [`canonical`](Self::canonical) text.
    fn parse_canonical(text: &str) -> Option<Self>;
    /// The id read back from a row.
    fn read(row: &sea_orm::QueryResult, column: &str) -> Result<Self, sea_orm::DbErr>;
    /// The id read back from a row, `None` when the column is `NULL`.
    fn read_opt(row: &sea_orm::QueryResult, column: &str) -> Result<Option<Self>, sea_orm::DbErr>;
}

impl AuthzId for Uuid {
    const KIND: IdKind = IdKind::Uuid;
    fn value(&self) -> sea_orm::Value {
        (*self).into()
    }
    fn canonical(&self) -> String {
        self.simple().to_string()
    }
    fn parse_canonical(text: &str) -> Option<Self> {
        Uuid::parse_str(text).ok()
    }
    fn read(row: &sea_orm::QueryResult, column: &str) -> Result<Self, sea_orm::DbErr> {
        row.try_get("", column)
    }
    fn read_opt(row: &sea_orm::QueryResult, column: &str) -> Result<Option<Self>, sea_orm::DbErr> {
        row.try_get("", column)
    }
}

/// An integer id from a column of any width: Postgres decodes only the exact one, and the
/// column of a foreign key may be narrower than the key.
fn read_int(row: &sea_orm::QueryResult, column: &str) -> Result<Option<i64>, sea_orm::DbErr> {
    let first = match row.try_get::<Option<i64>>("", column) {
        Ok(id) => return Ok(id),
        Err(error) => error,
    };
    if let Ok(id) = row.try_get::<Option<i32>>("", column) {
        return Ok(id.map(i64::from));
    }
    if let Ok(id) = row.try_get::<Option<i16>>("", column) {
        return Ok(id.map(i64::from));
    }
    Err(first)
}

fn null_id(column: &str) -> sea_orm::DbErr {
    sea_orm::DbErr::Type(format!("the id `{column}` is NULL"))
}

impl AuthzId for i32 {
    const KIND: IdKind = IdKind::Int;
    fn value(&self) -> sea_orm::Value {
        (*self).into()
    }
    fn canonical(&self) -> String {
        self.to_string()
    }
    fn parse_canonical(text: &str) -> Option<Self> {
        text.parse().ok()
    }
    fn read(row: &sea_orm::QueryResult, column: &str) -> Result<Self, sea_orm::DbErr> {
        Self::read_opt(row, column)?.ok_or_else(|| null_id(column))
    }
    fn read_opt(row: &sea_orm::QueryResult, column: &str) -> Result<Option<Self>, sea_orm::DbErr> {
        read_int(row, column)?
            .map(|id| {
                i32::try_from(id).map_err(|_| {
                    sea_orm::DbErr::Type(format!("the id `{column}` is {id}, not an i32"))
                })
            })
            .transpose()
    }
}

impl AuthzId for i64 {
    const KIND: IdKind = IdKind::Int;
    fn value(&self) -> sea_orm::Value {
        (*self).into()
    }
    fn canonical(&self) -> String {
        self.to_string()
    }
    fn parse_canonical(text: &str) -> Option<Self> {
        text.parse().ok()
    }
    fn read(row: &sea_orm::QueryResult, column: &str) -> Result<Self, sea_orm::DbErr> {
        Self::read_opt(row, column)?.ok_or_else(|| null_id(column))
    }
    fn read_opt(row: &sea_orm::QueryResult, column: &str) -> Result<Option<Self>, sea_orm::DbErr> {
        read_int(row, column)
    }
}

impl AuthzId for String {
    const KIND: IdKind = IdKind::Text;
    fn value(&self) -> sea_orm::Value {
        self.clone().into()
    }
    fn canonical(&self) -> String {
        self.clone()
    }
    fn parse_canonical(text: &str) -> Option<Self> {
        Some(text.to_string())
    }
    fn read(row: &sea_orm::QueryResult, column: &str) -> Result<Self, sea_orm::DbErr> {
        row.try_get("", column)
    }
    fn read_opt(row: &sea_orm::QueryResult, column: &str) -> Result<Option<Self>, sea_orm::DbErr> {
        row.try_get("", column)
    }
}

/// A thing roles are given on: a row of the app's `TABLE`.
pub trait Resource: Send + Sync + Sized + 'static {
    /// Unique in the app: the boot refuses two types with the same. It names the type in the
    /// framework's table, the CLI and the log.
    const KIND: &'static str;
    const TABLE: &'static str;
    const ID_COLUMN: &'static str = "id";
    type Id: AuthzId;

    fn id(&self) -> Self::Id;

    /// The tenant of the row. The framework's table keeps it with the membership
    /// ([`Memberships::framework`]), and a check reads the memberships of the tenant the
    /// checked resource gives. So a type whose root ([`Memberships::root`]) or whose type above
    /// (`.inherit`) is in the framework's table gives the same tenant as that row. Without it the
    /// checks of the first find no role, and the second loses the inherited roles. Unused when
    /// every table of the chain is the app's.
    fn tenant(&self) -> Option<String> {
        None
    }
}

/// A name the database keeps: the role of a membership, the action of a check. The derives
/// [`Role`] and [`Action`] write it for an enum of unit variants, in `snake_case` or by
/// `#[authz(name = "..")]`.
pub trait Named: Copy + Eq + Debug + Send + Sync + 'static {
    const ALL: &'static [Self];
    fn name(self) -> &'static str;
    fn from_name(name: &str) -> Option<Self>;
}

/// The rule of a resource type: which role may do which action, and what else cuts.
pub trait Policy: Resource {
    /// The type that keeps the memberships: `Self`, or the top of the chain of [`PARENT`]s.
    ///
    /// [`PARENT`]: Policy::PARENT
    type Root: Policy<Role = Self::Role>;
    type Role: Named;
    type Action: Named;

    /// The action whoever may not do gets a 404, as for a row that does not exist.
    const VIEW: Self::Action;

    /// The parent the roles are read on, by a column of this type's table. The boot checks the
    /// chain ends at [`Root`](Policy::Root).
    const PARENT: Option<Parent> = None;

    fn allows(role: Self::Role, action: Self::Action) -> bool;

    /// Whether the global `admin` passes `action` on this type without a role. Whoever may do
    /// something sees the resource: the boot refuses an action the admin passes without
    /// [`VIEW`](Policy::VIEW).
    fn admin_passes(action: Self::Action) -> bool {
        let _ = action;
        false
    }

    /// Whether an API token (R35) with a role that allows `action` may do it: nothing, until the
    /// type says so, action by action. The boot refuses an action without [`VIEW`](Policy::VIEW).
    /// Leave out what gives access to others: inviting, roles, and the tokens themselves.
    fn token_passes(action: Self::Action) -> bool {
        let _ = action;
        false
    }

    /// The roles that whoever has `creator` gives to a token of the resource besides the ones that
    /// allow nothing `creator` does not: the exception to "no token stronger than its maker". Only
    /// for a type without a [`PARENT`](Policy::PARENT).
    fn token_roles(creator: Self::Role) -> &'static [Self::Role] {
        let _ = creator;
        &[]
    }

    /// A cut that is not about the role (an archived project, a draft): it runs once the role
    /// allowed, with the resource loaded, and only restricts. Pure: no database.
    ///
    /// Every check of another action runs it for [`VIEW`](Policy::VIEW) first: what it hides
    /// takes no action either. Hide with [`Denied::not_found`], and mind that its code goes in
    /// the answer.
    fn refine(&self, who: &Who<Self::Role>, action: Self::Action) -> Result<(), Denied> {
        let _ = (who, action);
        Ok(())
    }

    /// The SQL half of [`refine`](Policy::refine), for [`Authz::filter`]: a condition on
    /// `alias`'s columns, or `None` when `refine` cuts nothing for `action`.
    ///
    /// [`VIEW`](Policy::VIEW)'s condition joins the one of every other action, as in the check.
    ///
    /// In the filter, `who.roles()` comes empty: `refine_sql` looks at the principal and at the
    /// row's columns. A cut that depends on the role goes in the `allows` of a child type.
    fn refine_sql(who: &Who<Self::Role>, action: Self::Action, alias: &'static str) -> Option<Sql> {
        let _ = (who, action, alias);
        None
    }
}

/// How a type that checks by id reads its row: what [`Authz::find`] and the checks by id need.
pub trait Load: Policy {
    fn load(
        db: &impl sea_orm::ConnectionTrait,
        id: Self::Id,
    ) -> impl std::future::Future<Output = Result<Option<Self>, AppError>> + Send;
}

/// The parent of a child type, by a column of the child's table: `Parent::of::<Project>("project_id")`.
#[derive(Clone, Copy, Debug)]
pub struct Parent {
    pub(crate) kind: &'static str,
    pub(crate) table: &'static str,
    pub(crate) id_column: &'static str,
    /// The child's column with the parent's id.
    pub(crate) column: &'static str,
    /// The parent's own parent.
    pub(crate) up: fn() -> Option<Parent>,
}

impl Parent {
    pub const fn of<P: Policy>(column: &'static str) -> Parent {
        Parent {
            kind: P::KIND,
            table: P::TABLE,
            id_column: P::ID_COLUMN,
            column,
            up: parent_of::<P>,
        }
    }
}

fn parent_of<P: Policy>() -> Option<Parent> {
    P::PARENT
}

/// Who asks, with the roles they have on the resource: what [`Policy::refine`] reads.
#[derive(Clone, Debug)]
pub struct Who<R> {
    principal: Principal,
    roles: Vec<R>,
}

impl<R: Named> Who<R> {
    pub fn new(principal: Principal, roles: Vec<R>) -> Self {
        Self { principal, roles }
    }

    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// The account that asks; for a guest, the account behind the grant, and for an API token its
    /// owner, when there is one: "who wrote it does not approve it" holds through them too. `None`
    /// is not a person: compare it with a column by [`is`](Self::is).
    pub fn user_id(&self) -> Option<Uuid> {
        match &self.principal {
            Principal::Guest(guest) => guest.account,
            Principal::Token(token) => token.owner,
            principal => principal.user_id(),
        }
    }

    /// Whether the one who asks is `account`, a column that may be `NULL`. Never true of `None`:
    /// what a token of the resource wrote has no author, and is not another token's.
    pub fn is(&self, account: Option<Uuid>) -> bool {
        account.is_some() && self.user_id() == account
    }

    /// The API token that asks, when it is one.
    pub fn token(&self) -> Option<&TokenActor> {
        self.principal.token()
    }

    pub fn is_admin(&self) -> bool {
        self.principal.is_admin()
    }

    /// The union of the roles: the person's, their groups' and the inherited ones.
    pub fn roles(&self) -> &[R] {
        &self.roles
    }

    pub fn has(&self, role: R) -> bool {
        self.roles.contains(&role)
    }
}

/// A refusal of [`Policy::refine`]: a status, a stable code and the sentence for the user. It
/// answers as [`AppError::public`], so the JSON carries the code and the error page the text.
#[derive(Clone, Debug)]
pub struct Denied {
    status: StatusCode,
    code: Cow<'static, str>,
    message: Option<String>,
}

impl Denied {
    pub fn new(status: StatusCode, code: impl Into<Cow<'static, str>>) -> Self {
        Self {
            status,
            code: code.into(),
            message: None,
        }
    }

    /// A 403 with the app's code and sentence.
    pub fn forbidden(code: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, code).message(message)
    }

    /// A 404: the resource does not exist for whoever asks (a draft the role may not see).
    pub fn not_found(code: impl Into<Cow<'static, str>>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code)
    }

    /// A 409: the resource is in a state the action does not fit (an archived project).
    pub fn conflict(code: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code).message(message)
    }

    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    /// The sentence, for `access.why`.
    pub fn text(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

impl From<Denied> for AppError {
    fn from(denied: Denied) -> Self {
        let error = AppError::public(denied.status, denied.code);
        match denied.message {
            Some(message) => error.message(message),
            None => error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_denial_answers_with_its_status_code_and_sentence() {
        let error = AppError::from(Denied::conflict("project_archived", "It is archived."));
        let (status, body, _) = error.parts();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "project_archived");
        assert_eq!(body["error"], "It is archived.");
    }

    #[test]
    fn a_uuid_is_canonical_without_hyphens() {
        let id = Uuid::parse_str("6F9619FF-8B86-D011-B42D-00C04FC964FF").unwrap();
        assert_eq!(id.canonical(), "6f9619ff8b86d011b42d00c04fc964ff");
        assert_eq!(42i64.canonical(), "42");
    }
}
