//! Where an [`Authz`] comes from outside a handler: the `#[input]`'s rule, the channel's, the
//! socket's call and the job's context (R33, stage B).
//!
//! - In a request, the principal is the admitted [`CurrentUser`]: a pending user and nobody are
//!   the `Anonymous`, or the guest on a route with `.guests()`. The cache is the request's, shared
//!   with every other `Authz` of it, and the markers are the ones the layers put.
//! - Where there is only the user's id (a job, a socket) the user is read again, so the roles are
//!   the ones of the moment. A user that is gone, an id that is not a `Uuid` and a user who has
//!   to confirm the email are the `Anonymous`, and the first two say so with a `warn!`. A read
//!   that fails is an error, not the anonymous: a job tries again instead of dying refused.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use uuid::Uuid;

use super::check::Cache;
use super::guests::{Checked, GuestAccess, GuestOnly};
use super::{Authz, Marker, Principal};
use crate::api_tokens::TokenAccess;
use crate::app::AppState;
use crate::auth::{CurrentUser, EmailConfirmation, admit_in};
use crate::error::AppError;

impl Authz {
    /// The checks of the request `parts`: its admitted user, its cache and its marker. The
    /// tenant is the one of the scope when the request's scope was resolved already.
    pub(crate) fn of_parts(parts: &mut Parts, state: &AppState) -> Authz {
        let guest = parts.extensions.get::<Arc<GuestAccess>>().cloned();
        let left_out = parts.extensions.get::<GuestOnly>().is_some();
        let user = parts.extensions.get::<CurrentUser>().filter(|_| !left_out);
        let token = parts.extensions.get::<Arc<TokenAccess>>().cloned();
        let principal = match (&token, user, &guest) {
            (Some(token), ..) => Principal::Token(token.actor()),
            (None, Some(user), _) => Principal::user(user),
            (None, None, Some(guest)) => Principal::Guest(guest.guest()),
            (None, None, None) => Principal::Anonymous,
        };
        let session = user.and_then(CurrentUser::session).cloned();
        // A user who still has to confirm the email is refused with the confirmation's page.
        let principal_is_pending = principal == Principal::Anonymous
            && parts.extensions.get::<crate::auth::PendingUser>().is_some();
        let cache = match parts.extensions.get::<Arc<Cache>>() {
            Some(cache) => cache.clone(),
            None => {
                let cache = Arc::new(Cache::default());
                parts.extensions.insert(cache.clone());
                cache
            }
        };
        // An API token has one tenant, also before the request's scope is resolved.
        let tenant = match &token {
            Some(token) => token.tenant().map(str::to_string),
            None => crate::scope::resolved_tenant(parts),
        };
        Authz {
            principal,
            tenant,
            state: state.clone(),
            cache: Some(cache),
            fresh: false,
            marker: parts
                .extensions
                .get::<Marker>()
                .map(|marker| marker.0.clone()),
            guest,
            token,
            session,
            guest_marker: parts
                .extensions
                .get::<Checked>()
                .map(|checked| checked.0.clone()),
            pending: principal_is_pending,
            reads: Arc::default(),
        }
    }

    /// The checks of an API token, for work of its own (`ApiToken::run`). A check in them counts
    /// for the request the token came in.
    pub(crate) fn of_token(
        state: &AppState,
        token: Arc<TokenAccess>,
        marker: Option<Arc<AtomicBool>>,
    ) -> Authz {
        let tenant = token.tenant().map(str::to_string);
        Authz {
            token: Some(token.clone()),
            marker,
            ..Authz::new(state, Principal::Token(token.actor()), tenant)
        }
    }

    /// [`fresh`](Authz::fresh), with the account read again on `db` too: the global `admin` it has
    /// now, or the anonymous when it is gone.
    pub(crate) async fn fresh_account(
        &self,
        db: &impl sea_orm::ConnectionTrait,
    ) -> Result<Authz, AppError> {
        let mut fresh = self.fresh();
        if let Some(id) = self.principal.user_id() {
            let found = crate::auth::find_user_by_id(db, id).await?;
            fresh.principal = principal_of(found, self.state.email_confirmation());
        }
        Ok(fresh)
    }

    /// The checks of the user `id` as they are now: for a socket's call.
    pub(crate) async fn of_user_id(
        state: &AppState,
        id: Uuid,
        tenant: Option<&str>,
    ) -> Result<Authz, AppError> {
        let found = crate::auth::find_user_by_id(&state.db, id).await?;
        if found.is_none() {
            tracing::warn!(
                target: "rwfw::authz",
                user = %id,
                "the user is gone: the check runs as the anonymous"
            );
        }
        let principal = principal_of(found, state.email_confirmation());
        Ok(Authz::new(state, principal, tenant.map(str::to_string)))
    }

    /// The checks of the user a job's scope keeps, as text: `None` is nobody, and a text that is
    /// not a `Uuid` is the anonymous with a `warn!`.
    pub(crate) async fn of_stored_user(
        state: &AppState,
        user: Option<&str>,
        tenant: Option<&str>,
    ) -> Result<Authz, AppError> {
        let anonymous = || Authz::new(state, Principal::Anonymous, tenant.map(str::to_string));
        match user {
            None => Ok(anonymous()),
            Some(text) => match Uuid::parse_str(text.trim()) {
                Ok(id) => Authz::of_user_id(state, id, tenant).await,
                Err(_) => {
                    tracing::warn!(
                        target: "rwfw::authz",
                        user = text,
                        "the scope's user is not a Uuid: the check runs as the anonymous"
                    );
                    Ok(anonymous())
                }
            },
        }
    }
}

/// `authz: Authz` in a handler: the checks of the request, as `auth.authz()` gives them. The
/// request's scope is resolved first, so the tenant is the scope's; a resolver that refuses
/// refuses here as it would at the first `ScopedDb`.
impl<S> FromRequestParts<S> for Authz
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(state);
        crate::scope::resolve(parts, &state).await?;
        Ok(Authz::of_parts(parts, &state))
    }
}

/// The principal of a user read from the database: the `Anonymous` when it is gone, or when it
/// is pending (it has to confirm the email, as in a request).
pub(crate) fn principal_of(user: Option<CurrentUser>, mode: EmailConfirmation) -> Principal {
    match user.map(|user| admit_in(user, mode)) {
        Some(Ok(user)) => Principal::user(&user),
        Some(Err(_)) | None => Principal::Anonymous,
    }
}

/// Whether `error`, or a cause in its chain, is the refusal of a check by resource: a 404
/// (`NotFound`, which stands for "not visible" too), the anonymous's `Unauthenticated`, an
/// `Unauthorized`, a `Forbidden` or a `Denied` of the policy (a `Public` 4xx). A 429 is a limit, not a refusal.
/// In a job that asked for `ctx.authz()` it is a permanent failure.
pub(crate) fn is_refusal(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<AppError>())
        .any(|error| match error {
            AppError::NotFound(_)
            | AppError::Unauthenticated { .. }
            | AppError::Unauthorized(_)
            | AppError::Forbidden(_) => true,
            AppError::Public(_) => {
                let status = error.parts().0;
                status.is_client_error() && status != axum::http::StatusCode::TOO_MANY_REQUESTS
            }
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ana(verified: bool) -> CurrentUser {
        CurrentUser::new(Uuid::from_u128(7), "Ana", "ana@example.test")
            .roles(["admin"])
            .verified(verified)
    }

    #[test]
    fn the_refusals_of_a_check_are_permanent_for_a_job() {
        use super::super::Denied;
        let refusal = |error: AppError| is_refusal(&anyhow::Error::new(error));
        assert!(refusal(AppError::NotFound("x".into())));
        assert!(refusal(AppError::Unauthorized("x".into())));
        assert!(refusal(AppError::Unauthenticated { pending: false }));
        assert!(refusal(AppError::Unauthenticated { pending: true }));
        assert!(refusal(AppError::Forbidden("x".into())));
        assert!(refusal(Denied::conflict("archived", "No.").into()));
        assert!(refusal(Denied::not_found("draft").into()));
        // Not a refusal: a failure that another attempt may mend, or a limit.
        assert!(!refusal(AppError::Internal(anyhow::anyhow!("db down"))));
        assert!(!refusal(AppError::BadRequest("x".into())));
        assert!(!refusal(AppError::Unavailable { retry_after: None }));
        assert!(!refusal(
            Denied::new(axum::http::StatusCode::TOO_MANY_REQUESTS, "slow_down").into()
        ));
        // Found through a context.
        let wrapped = anyhow::Error::new(AppError::NotFound("x".into())).context("sending");
        assert!(is_refusal(&wrapped));
        assert!(!is_refusal(&anyhow::anyhow!("plain")));
    }

    #[test]
    fn a_user_that_is_gone_is_the_anonymous() {
        assert_eq!(
            principal_of(None, EmailConfirmation::default()),
            Principal::Anonymous
        );
    }

    #[test]
    fn a_user_is_the_principal_with_the_admin_role() {
        assert_eq!(
            principal_of(Some(ana(true)), EmailConfirmation::Required),
            Principal::User {
                id: Uuid::from_u128(7),
                admin: true
            }
        );
    }

    #[test]
    fn a_user_who_has_to_confirm_the_email_is_the_anonymous_only_where_it_is_required() {
        assert_eq!(
            principal_of(Some(ana(false)), EmailConfirmation::Required),
            Principal::Anonymous
        );
        assert_eq!(
            principal_of(Some(ana(false)), EmailConfirmation::Optional),
            Principal::User {
                id: Uuid::from_u128(7),
                admin: true
            }
        );
    }
}

/// A resource type for the unit tests of the checking points: `Doc`, with an `i32` id, that the
/// `Owner` edits and everyone views.
#[cfg(test)]
pub(crate) mod fixture {
    use sea_orm::ConnectionTrait;

    use crate::authz::{self, Denied, Load, Policy, Resource, Who};
    use crate::error::AppError;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
    pub(crate) enum DocRole {
        Owner,
        Reader,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
    pub(crate) enum DocAction {
        View,
        Edit,
    }

    #[derive(Debug)]
    pub(crate) struct Doc {
        pub(crate) id: i32,
        pub(crate) archived: bool,
    }

    impl Resource for Doc {
        const KIND: &'static str = "doc";
        const TABLE: &'static str = "docs";
        type Id = i32;
        fn id(&self) -> i32 {
            self.id
        }
    }

    impl Policy for Doc {
        type Root = Self;
        type Role = DocRole;
        type Action = DocAction;
        const VIEW: DocAction = DocAction::View;

        fn allows(role: DocRole, action: DocAction) -> bool {
            match action {
                DocAction::View => true,
                DocAction::Edit => role == DocRole::Owner,
            }
        }

        /// The global admin may view, not edit.
        fn admin_passes(action: DocAction) -> bool {
            action == DocAction::View
        }

        /// An archived document is read-only, whatever the role, with the sentence.
        fn refine(&self, _: &Who<DocRole>, action: DocAction) -> Result<(), Denied> {
            if self.archived && action != DocAction::View {
                return Err(Denied::conflict(
                    "doc_archived",
                    "The document is archived.",
                ));
            }
            Ok(())
        }
    }

    impl Load for Doc {
        async fn load(_: &impl ConnectionTrait, id: i32) -> Result<Option<Doc>, AppError> {
            Ok(Some(Doc {
                id,
                archived: false,
            }))
        }
    }
}
