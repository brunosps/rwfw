//! `limits::layer`: a rate limit on a whole route, for `route_layer`.
//!
//! ```ignore
//! use rwfw_core::limits::{self, By};
//!
//! Router::new()
//!     .route("/api/search", get(search))
//!     .route_layer(limits::layer("api.search.ip", By::Ip))
//! ```
//!
//! It counts every request that reaches the route but the live validation
//! (`precognition::is_precognitive`), and answers the 429 before the handler. It reads the
//! [`Limiter`] from the request's extensions, which `build_app` puts there, so it works in a
//! module's `route_layer` too.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::http::Request;
use axum::response::{IntoResponse, Response};
use tower::{Layer, Service};

use super::Limiter;
use crate::client_ip::ClientIp;
use crate::error::AppError;

/// What a [`layer`] counts by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// The client's address ([`super::Rate::hit_ip`]).
    Ip,
    /// The signed-in user's id, or the API token's; an anonymous request counts by its address.
    /// The layer goes before `.tokens()` in the chain, which only then has read the token.
    User,
}

/// A rate limit on every request of a route. `name` is a declared rate limit.
pub fn layer(name: &str, by: By) -> LimitLayer {
    LimitLayer {
        name: Arc::from(name),
        by,
    }
}

#[derive(Debug, Clone)]
pub struct LimitLayer {
    name: Arc<str>,
    by: By,
}

impl<S> Layer<S> for LimitLayer {
    type Service = LimitService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        LimitService {
            inner,
            name: self.name.clone(),
            by: self.by,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LimitService<S> {
    inner: S,
    name: Arc<str>,
    by: By,
}

impl<S> Service<Request<Body>> for LimitService<S>
where
    S: Service<Request<Body>, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        // The clone that was polled ready serves this request.
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let name = self.name.clone();
        let by = self.by;
        Box::pin(async move {
            if crate::precognition::is_precognitive(request.headers()) {
                return inner.call(request).await;
            }
            match count(request.extensions(), &name, by).await {
                Ok(()) => inner.call(request).await,
                Err(error) => Ok(error.into_response()),
            }
        })
    }
}

/// The limits already warned of, once each.
static OUTSIDE: LazyLock<crate::authz::Logged> = LazyLock::new(Default::default);

async fn count(extensions: &axum::http::Extensions, name: &str, by: By) -> Result<(), AppError> {
    let limiter = extensions.get::<Limiter>().ok_or_else(|| {
        AppError::Internal(anyhow::anyhow!(
            "limits::layer(\"{name}\") needs the router RwfwApp builds: the request has no \
             Limiter"
        ))
    })?;
    let rate = limiter.try_rate(name).ok_or_else(|| {
        AppError::Internal(anyhow::anyhow!(
            "rate limit `{name}` is not declared: declare it in a module's `limits` or in \
             `RwfwApp::limits`"
        ))
    })?;
    if by == By::User
        && let Some(user) = extensions.get::<crate::auth::CurrentUser>()
    {
        let _ = rate.hit(&user.id.to_string()).await?;
        return Ok(());
    }
    if by == By::User
        && let Some(token) = extensions.get::<Arc<crate::api_tokens::TokenAccess>>()
    {
        let _ = rate.hit(&format!("token:{}", token.key.id)).await?;
        return Ok(());
    }
    if by == By::User && crate::api_tokens::door::has_token(extensions) && OUTSIDE.first(name) {
        tracing::warn!(
            target: "rwfw::limits",
            limit = name,
            "By::User counted an API token by its address: put limits::layer before `.tokens()` in \
             the chain, or the route has no `.tokens()`"
        );
    }
    let ip = extensions
        .get::<ClientIp>()
        .cloned()
        .unwrap_or_else(ClientIp::unknown);
    let _ = rate.hit_ip(&ip).await?;
    Ok(())
}
