//! Where the scope of a request comes from: the app's [`ScopeResolver`], or the user alone.
//!
//! The ready ones take the tenant from the path, a header or the signed-in user. A tenant from
//! the path or a header is only a claim, so [`from_path`] and [`from_header`] become a resolver
//! only with `.check(..)`, the app's test that the user belongs to it.

use std::fmt::Display;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::str::FromStr;

use axum::extract::{FromRequestParts, RawPathParams};

use super::Scope;
use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::authz::{Authz, Load, Principal};
use crate::error::AppError;
use crate::input::Authorize;

/// Gives the scope of a request: `RwfwApp::new(config).scope(resolver)`. It runs once per
/// request, the first time something asks for the scope (a [`ScopedDb`](super::ScopedDb), the
/// [`Scope`] extractor, `auth.db()`), with the same [`Authorize`] that `#[input(authorize)]`
/// sees. On a route with `.guests()`, a request with an account and a guest's cookie runs it once
/// more, before the handler. With an API token (R35) the scope has the token's tenant and no user,
/// whatever it gives; `auth.token()` is for the keys of the app's own it sets.
///
/// ```ignore
/// struct Broker;
///
/// impl ScopeResolver for Broker {
///     async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
///         let Some(client) = auth.parts().extensions.get::<Autenticado>() else {
///             return Ok(Scope::new());
///         };
///         Ok(Scope::new().set("app.cliente", client.cliente_id))
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not resolve a scope",
    label = "a tenant from the path or a header needs `.check(..)`",
    note = "check the tenant against the user before it reaches the database: \
            `scope::from_path::<Uuid>(\"vault_id\").check(is_member)` (docs/TENANCY.md)"
)]
pub trait ScopeResolver: Send + Sync + 'static {
    fn resolve(
        &self,
        auth: &mut Authorize<'_>,
    ) -> impl Future<Output = Result<Scope, AppError>> + Send;

    /// Whether the scopes it gives may have a tenant: then a grant to a guest needs the tenant of
    /// its resource. The framework's own say it; one of the app's may.
    fn names_tenant(&self) -> bool {
        false
    }
}

type ResolveFuture<'a> = Pin<Box<dyn Future<Output = Result<Scope, AppError>> + Send + 'a>>;

/// A [`ScopeResolver`] behind a pointer, as the app keeps it.
pub(crate) trait ErasedResolver: Send + Sync {
    fn resolve_boxed<'a, 'p>(&'a self, auth: &'a mut Authorize<'p>) -> ResolveFuture<'a>;
    fn names_tenant(&self) -> bool;
}

impl<R: ScopeResolver> ErasedResolver for R {
    fn resolve_boxed<'a, 'p>(&'a self, auth: &'a mut Authorize<'p>) -> ResolveFuture<'a> {
        Box::pin(self.resolve(auth))
    }

    fn names_tenant(&self) -> bool {
        ScopeResolver::names_tenant(self)
    }
}

/// The scope without a resolver: the signed-in user, or nothing.
pub(crate) fn user_scope(user: Option<&CurrentUser>) -> Scope {
    match user {
        Some(user) => Scope::new().user(user.id),
        None => Scope::new(),
    }
}

/// What a `.check(..)` gets: the tenant the request claims, the signed-in user, if any, and the
/// app.
#[derive(Clone)]
pub struct TenantCheck<T> {
    pub tenant: T,
    pub user: Option<CurrentUser>,
    pub state: AppState,
}

/// What the function of [`from_user`] gets.
#[derive(Clone)]
pub struct UserLookup {
    pub user: CurrentUser,
    pub state: AppState,
}

/// Where a claimed tenant comes from. Sealed: [`FromPath`] and [`FromHeader`].
pub trait TenantSource: Send + Sync + 'static + sealed::Sealed {
    type Tenant: Display + Clone + Send + Sync + 'static;

    /// The tenant the request names, `None` when it names none.
    fn claim(
        &self,
        auth: &mut Authorize<'_>,
    ) -> impl Future<Output = Result<Option<Self::Tenant>, AppError>> + Send;
}

mod sealed {
    pub trait Sealed {}
    impl<T> Sealed for super::FromPath<T> {}
    impl<T> Sealed for super::FromHeader<T> {}
}

/// The tenant in a route parameter: `scope::from_path::<Uuid>("vault_id").check(is_member)`.
///
/// - a route without the parameter gives a scope without a tenant, with the user;
/// - a parameter that does not parse as `T` gives 404;
/// - a check that answers `false` gives 404: to whom is not a member, the tenant does not exist,
///   as the policies would show; an `Err` from the check goes out as it is.
pub fn from_path<T>(name: &'static str) -> FromPath<T> {
    FromPath {
        name,
        tenant: PhantomData,
    }
}

/// The tenant in a header: `scope::from_header::<Uuid>("x-tenant-id").check(is_member)`. A
/// request without the header gets a scope without a tenant; one that does not parse, 400. The
/// check works as in [`from_path`].
pub fn from_header<T>(name: &'static str) -> FromHeader<T> {
    FromHeader {
        name,
        tenant: PhantomData,
    }
}

/// See [`from_path`]. A resolver only with [`check`](Self::check).
pub struct FromPath<T> {
    name: &'static str,
    tenant: PhantomData<fn() -> T>,
}

/// See [`from_header`]. A resolver only with [`check`](Self::check).
pub struct FromHeader<T> {
    name: &'static str,
    tenant: PhantomData<fn() -> T>,
}

macro_rules! checkable {
    ($source:ident) => {
        impl<T> $source<T> {
            /// The app's test that the user belongs to the tenant the request names.
            pub fn check<F, Fut>(self, check: F) -> Checked<Self, F>
            where
                F: Fn(TenantCheck<T>) -> Fut + Send + Sync + 'static,
                Fut: Future<Output = Result<bool, AppError>> + Send,
            {
                Checked {
                    source: self,
                    check,
                }
            }
        }
    };
}
checkable!(FromPath);
checkable!(FromHeader);

macro_rules! member {
    ($source:ident) => {
        impl<T> $source<T>
        where
            T: FromStr + Display + Clone + Send + Sync + 'static,
        {
            /// The user belongs to the tenant when they may `VIEW` the resource `R` the tenant
            /// names (R33): `R::Id` is the tenant's type, and the check is
            /// `require_id::<R>(tenant, R::VIEW)` in a scope with that tenant. It asks for a role
            /// the type knows, an active membership and the `refine`. Whoever is not a member,
            /// or was removed, or is nobody, gets 404; a `Denied` of the `refine` goes out as it
            /// is, as an `Err` of a `.check(..)` does.
            ///
            /// A guest (R34) enters on a route with `.guests()` alone, by a live grant on anything
            /// of the tenant. The scope then has the tenant and no user. An account that is signed in
            /// and is no member is not there for that request: only the grant answers.
            ///
            /// ```ignore
            /// RwfwApp::new(config)
            ///     .resource::<Org>(Memberships::table("org_members").resource("org_id")
            ///         .user("user_id").role("role"))
            ///     .scope(scope::from_path::<Uuid>("org_id").member::<Org>())
            /// ```
            pub fn member<R>(self) -> impl ScopeResolver
            where
                R: Load<Id = T>,
            {
                Member {
                    source: self,
                    resource: PhantomData::<fn() -> R>,
                }
            }
        }
    };
}
member!(FromPath);
member!(FromHeader);

/// The resolver of `member::<R>()`.
struct Member<S, R> {
    source: S,
    resource: PhantomData<fn() -> R>,
}

impl<S, R> ScopeResolver for Member<S, R>
where
    S: TenantSource,
    R: Load<Id = S::Tenant>,
{
    async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
        let user = auth.user().cloned();
        let scope = user_scope(user.as_ref());
        let Some(tenant) = self.source.claim(auth).await? else {
            return Ok(scope);
        };
        if let Some(token) = auth.token_access() {
            return token.claim(&tenant.to_string());
        }
        let check = TenantCheck {
            tenant: tenant.clone(),
            user,
            state: auth.state().clone(),
        };
        if is_member::<R, _>(check).await? {
            return Ok(scope.tenant(tenant));
        }
        let text = tenant.to_string();
        if auth.guest().is_some_and(|guest| guest.enters(&text)) {
            return Ok(Scope::new().tenant(tenant).guest_only());
        }
        Err(AppError::NotFound("Not found".into()))
    }

    fn names_tenant(&self) -> bool {
        true
    }
}

/// The check of `member::<R>()`.
async fn is_member<R, T>(check: TenantCheck<T>) -> Result<bool, AppError>
where
    R: Load<Id = T>,
    T: Display + Clone + Send + Sync + 'static,
{
    let Some(user) = check.user.as_ref() else {
        return Ok(false);
    };
    let tenant = check.tenant.to_string();
    let scope = Scope::new().user(user.id).tenant(&tenant);
    let tx = scope.begin(&check.state.db).await?;
    let authz = Authz::new(&check.state, Principal::user(user), Some(tenant));
    let answer = authz
        .require_id::<R>(&tx, check.tenant.clone(), R::VIEW)
        .await;
    // Only reads: nothing to keep.
    let _ = tx.rollback().await;
    membership(answer)
}

/// What a `require_id` of the tenant's resource says of the membership: a 404 or a 403 (or the
/// anonymous's refusal) is "not a member"; any other error goes out as it is.
fn membership(answer: Result<(), AppError>) -> Result<bool, AppError> {
    match answer {
        Ok(()) => Ok(true),
        Err(
            AppError::NotFound(_)
            | AppError::Forbidden(_)
            | AppError::Unauthenticated { .. }
            | AppError::Unauthorized(_),
        ) => Ok(false),
        Err(error) => Err(error),
    }
}

impl<T> TenantSource for FromPath<T>
where
    T: FromStr + Display + Clone + Send + Sync + 'static,
{
    type Tenant = T;

    async fn claim(&self, auth: &mut Authorize<'_>) -> Result<Option<T>, AppError> {
        let state = auth.state().clone();
        let Ok(params) = RawPathParams::from_request_parts(auth.parts_mut(), &state).await else {
            return Ok(None);
        };
        let Some(raw) = params
            .iter()
            .find(|(key, _)| *key == self.name)
            .map(|(_, value)| value.to_string())
        else {
            return Ok(None);
        };
        raw.parse::<T>()
            .map(Some)
            .map_err(|_| AppError::NotFound("Not found".into()))
    }
}

impl<T> TenantSource for FromHeader<T>
where
    T: FromStr + Display + Clone + Send + Sync + 'static,
{
    type Tenant = T;

    async fn claim(&self, auth: &mut Authorize<'_>) -> Result<Option<T>, AppError> {
        let Some(value) = auth.parts().headers.get(self.name) else {
            return Ok(None);
        };
        value
            .to_str()
            .ok()
            .and_then(|text| text.trim().parse::<T>().ok())
            .map(Some)
            .ok_or_else(|| AppError::BadRequest(format!("the `{}` header is invalid", self.name)))
    }
}

/// A tenant source with its check: a [`ScopeResolver`].
pub struct Checked<S, F> {
    source: S,
    check: F,
}

impl<S, F, Fut> ScopeResolver for Checked<S, F>
where
    S: TenantSource,
    F: Fn(TenantCheck<S::Tenant>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<bool, AppError>> + Send,
{
    async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
        let user = auth.user().cloned();
        let scope = user_scope(user.as_ref());
        let Some(tenant) = self.source.claim(auth).await? else {
            return Ok(scope);
        };
        // The app's test is about a person: a token has one tenant, and it is this one or not.
        if let Some(token) = auth.token_access() {
            return token.claim(&tenant.to_string());
        }
        let check = TenantCheck {
            tenant: tenant.clone(),
            user,
            state: auth.state().clone(),
        };
        if (self.check)(check).await? {
            Ok(scope.tenant(tenant))
        } else {
            Err(AppError::NotFound("Not found".into()))
        }
    }

    fn names_tenant(&self) -> bool {
        true
    }
}

/// The tenant of the signed-in user, for apps with one tenant per user: the function finds it
/// (`account_members`, for instance), so the lookup is the check. Without a user, or when the
/// function answers `None`, the scope has no tenant.
///
/// ```ignore
/// RwfwApp::new(config).scope(scope::from_user(account_of))
///
/// async fn account_of(lookup: UserLookup) -> Result<Option<Uuid>, AppError> { .. }
/// ```
pub fn from_user<T, F, Fut>(lookup: F) -> FromUser<F, T>
where
    F: Fn(UserLookup) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Option<T>, AppError>> + Send,
    T: Display + Send + 'static,
{
    FromUser {
        lookup,
        tenant: PhantomData,
    }
}

/// See [`from_user`].
pub struct FromUser<F, T> {
    lookup: F,
    tenant: PhantomData<fn() -> T>,
}

impl<F, Fut, T> ScopeResolver for FromUser<F, T>
where
    F: Fn(UserLookup) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Option<T>, AppError>> + Send,
    T: Display + Send + 'static,
{
    async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
        let Some(user) = auth.user().cloned() else {
            return Ok(Scope::new());
        };
        let scope = Scope::new().user(user.id);
        let lookup = UserLookup {
            user,
            state: auth.state().clone(),
        };
        Ok(match (self.lookup)(lookup).await? {
            Some(tenant) => scope.tenant(tenant),
            None => scope,
        })
    }

    fn names_tenant(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authz::Denied;

    #[test]
    fn who_cannot_view_the_tenants_resource_is_not_a_member() {
        assert!(matches!(membership(Ok(())), Ok(true)));
        for refused in [
            AppError::NotFound("x".into()),
            AppError::Forbidden("x".into()),
            AppError::Unauthorized("x".into()),
            AppError::Unauthenticated { pending: false },
        ] {
            assert!(matches!(membership(Err(refused)), Ok(false)));
        }
    }

    #[test]
    fn a_denial_of_the_refine_and_a_failed_query_go_out_as_they_are() {
        let archived = AppError::from(Denied::conflict(
            "org_closed",
            "The organization is closed.",
        ));
        assert!(matches!(
            membership(Err(archived)),
            Err(AppError::Public(_))
        ));
        assert!(matches!(
            membership(Err(AppError::Internal(anyhow::anyhow!("db down")))),
            Err(AppError::Internal(_))
        ));
    }
}
