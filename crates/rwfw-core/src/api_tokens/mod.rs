//! API tokens (R35): a program calls the app with `Authorization: Bearer cs_..`, on the routes
//! marked with [`.tokens()`](Tokens::tokens).
//!
//! - A token has one resource and one role on it. A **personal** one belongs to an account and
//!   stops once the account loses that role; one **of the resource** belongs to nobody, and keeps
//!   who made it.
//! - It is never a [`CurrentUser`](crate::auth::CurrentUser): it takes no role from whoever made
//!   it, passes no check of a permission, and administers nothing.
//! - It does what its role allows **and** the type frees, action by action
//!   ([`Policy::token_passes`](crate::authz::Policy::token_passes)), which is nothing by default.
//! - Its value shows once. The database keeps the SHA-256 and the start a page shows.
//! - A request that writes reads its token again right before the commit: one revoked while the
//!   request ran writes nothing.
//!
//! The guide is `docs/API_TOKENS.md`.

pub(crate) mod admin;
pub(crate) mod answers;
pub(crate) mod boot;
mod config;
pub(crate) mod door;
mod error;
mod info;
mod issue;
mod keys;
mod kind;
mod live;
mod review;
mod secret;
pub(crate) mod store;
mod token;

pub use config::ApiTokensConfig;
pub use door::Tokens;
pub use error::TokenError;
pub use info::{Person, StopReason, TokenInfo, TokenState};
pub use keys::{
    Created, Keys, KindKeys, Mine, NewToken, Rotate, forget, mine, of_person, of_resource,
    revoke_for,
};
pub use kind::{Kind, OwnerCheck, OwnerRule, Target};
pub use review::{ApiTokensNeedReview, TokenToReview, notify_review};
pub use secret::Secret;
pub use token::{ApiToken, TokenActor, TokenCall};

pub(crate) use boot::ApiTokens;
pub(crate) use token::TokenAccess;

/// The rate limit of a token's calls: `api_tokens.per_token` a minute.
pub(crate) const CALLS: &str = "rwfw.api_tokens.calls";
/// The rate limit of what a person creates and rotates, in an hour.
pub(crate) const ISSUED: &str = "rwfw.api_tokens.issued";
/// How many tokens a person creates or rotates in an hour.
pub(crate) const ISSUED_PER_HOUR: u32 = 20;
/// How many live personal tokens one account has on one resource.
pub(crate) const MAX_PERSONAL: u64 = 20;
/// How many live tokens one resource has, the personal ones included.
pub(crate) const MAX_ON_RESOURCE: u64 = 50;
/// The most a rotated value outlives its rotation.
pub(crate) const MAX_OVERLAP_HOURS: u32 = 24;
