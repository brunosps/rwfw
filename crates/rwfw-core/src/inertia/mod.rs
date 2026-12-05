//! Compatibility shim for the old `inertia` names. **Removed in 0.1.0-alpha.9.**
//!
//! The React/Inertia render path left RWFW when the frontend moved to Hotwire +
//! MiniJinja; only the shared props and the flash redirects survived, under the
//! wrong name. They now live in [`crate::view::shared`] and
//! [`crate::view::RedirectExt`]. See `UPGRADING.md` (0.1.0-alpha.7 → 0.1.0-alpha.8).
//!
//! The re-exports below are the *same* types as the new ones, so a request
//! extension inserted under one name is found under the other. Rust does not warn
//! on deprecated re-exports, so only the [`Inertia`] struct emits a warning.

pub mod extractor;

/// Old path of [`crate::view::shared`].
pub mod shared {
    pub use crate::view::shared::{
        AuthData, FlashData, ModuleNavData, SharedAuthUser, SharedData,
        SharedProps as InertiaSharedProps, shared_props_middleware as inertia_shared_middleware,
    };
}

pub use crate::view::shared::SharedData;
#[allow(deprecated)]
pub use extractor::Inertia;
