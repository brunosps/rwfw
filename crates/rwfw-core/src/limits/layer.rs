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
use std::sync::Arc;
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
    /// The signed-in user's id; an anonymous request counts by its address.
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
    let ip = extensions
        .get::<ClientIp>()
        .cloned()
        .unwrap_or_else(ClientIp::unknown);
    let _ = rate.hit_ip(&ip).await?;
    Ok(())
}

/// The limit the deprecated `security.rate_limit` declares.
pub(crate) const LEGACY_AUTH: &str = "rwfw.security.auth";

/// Declare [`LEGACY_AUTH`]: `max_requests` per `window_secs`, a burst of as many (0 counts as 1,
/// with a warning), and the deprecation warning.
pub(crate) fn declare_legacy(limits: &mut super::Limits, config: &crate::config::RateLimitConfig) {
    tracing::warn!(
        "security.rate_limit is deprecated and goes away in 0.1.0-alpha.23: mod-auth now limits \
         sign-in by itself (auth.login.*); for other routes, declare a limit (rwfw docs limits)"
    );
    let at_least_one = |value: u64, field: &str| {
        if value == 0 {
            tracing::warn!("security.rate_limit.{field} is 0, which counts as 1");
        }
        value.max(1)
    };
    let max = at_least_one(u64::from(config.max_requests), "max_requests");
    let window = at_least_one(config.window_secs, "window_secs");
    let module = std::mem::replace(&mut limits.module, "rwfw".to_string());
    limits.rate(
        LEGACY_AUTH,
        u32::try_from(max).unwrap_or(u32::MAX),
        std::time::Duration::from_secs(window),
    );
    limits.module = module;
}

/// The layer of the deprecated `security.rate_limit`: every request under `/auth/`, by the
/// client's address, in [`LEGACY_AUTH`], with the 429 in JSON and `Retry-After`.
pub(crate) async fn legacy_auth(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if !request.uri().path().starts_with("/auth/") {
        return next.run(request).await;
    }
    match count(request.extensions(), LEGACY_AUTH, By::Ip).await {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}
