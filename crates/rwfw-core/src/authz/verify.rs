//! `verify_authorized`: a route that answered without checking.
//!
//! **Stage 0 of R33:** the signatures. Stage B writes the layer: it puts the marker in the
//! request's extensions, and after the handler a response without a check, without `Refused`
//! and below 400 is a 500 in the test harness and an `error!` elsewhere (or a 500 with
//! `authz.verify: enforce`).

use axum::Router;

use crate::app::AppState;

/// Request extension the layer of `verify_authorized` puts: every check of the request's
/// [`Authz`](super::Authz) sets it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Marker(pub(crate) std::sync::Arc<std::sync::atomic::AtomicBool>);

/// Response extension of an answer that refused (an `AppError` 4xx, the login redirect, the
/// pending user's refusal): not a route that forgot to check.
#[derive(Clone, Copy, Debug)]
pub struct Refused;

/// `.verify_authorized()` on a group of routes: it covers the routes added before it.
pub trait VerifyAuthorized {
    fn verify_authorized(self) -> Self;
}

impl VerifyAuthorized for Router<AppState> {
    fn verify_authorized(self) -> Self {
        todo!("R33 stage B")
    }
}
