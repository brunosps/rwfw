//! The extractor of [`Authz`]: who asks and the tenant of the request, from what the layers
//! before it left in the request.

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use super::check::{Authz, Cache};
use super::verify::Marker;
use super::Principal;
use crate::app::AppState;
use crate::auth::{CurrentUser, PendingUser};
use crate::error::AppError;

/// The cache of the request, in its extensions: every `Authz` of the request shares it.
#[derive(Clone)]
struct RequestCache(Arc<Cache>);

impl FromRequestParts<AppState> for Authz {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        // A pending user is nobody for a check, and is remembered for the answer.
        let (principal, pending) = match parts.extensions.get::<CurrentUser>() {
            Some(user) => (Principal::user(user), false),
            None => (
                Principal::Anonymous,
                parts.extensions.get::<PendingUser>().is_some(),
            ),
        };
        let scope = crate::scope::resolve(parts, state).await?;
        let cache = match parts.extensions.get::<RequestCache>() {
            Some(RequestCache(cache)) => cache.clone(),
            None => {
                let cache = Arc::new(Cache::default());
                parts.extensions.insert(RequestCache(cache.clone()));
                cache
            }
        };
        Ok(Authz {
            principal,
            tenant: scope.tenant_id().map(str::to_string),
            state: state.clone(),
            cache: Some(cache),
            marker: parts
                .extensions
                .get::<Marker>()
                .map(|marker| marker.0.clone()),
            pending,
            reads: Arc::default(),
        })
    }
}
