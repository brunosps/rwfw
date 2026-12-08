//! Redirects that carry a one-shot flash message.
//!
//! The message goes into the `rwfw_flash` table and reaches the next page as the `flash` shared
//! prop (see [`crate::flash`] and [`crate::view::shared`]).

use axum::response::{IntoResponse, Redirect, Response};

use super::shared::FlashData;
use crate::flash::PendingFlash;

/// Adds a flash message to an axum [`Redirect`].
///
/// ```
/// use axum::response::Redirect;
/// use rwfw_core::view::RedirectExt;
///
/// let response = Redirect::to("/auth/login").with_error("Unknown SSO provider");
/// assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
/// ```
///
/// Replaces the `Inertia::redirect_with_*` helpers, removed in 0.1.0-alpha.9.
pub trait RedirectExt: Sized {
    /// Redirect with any combination of `success` / `error` / `info` messages.
    fn with_flash(self, flash: FlashData) -> Response;

    /// Redirect with a `flash.success` message.
    fn with_success(self, message: impl Into<String>) -> Response {
        self.with_flash(FlashData {
            success: Some(message.into()),
            ..Default::default()
        })
    }

    /// Redirect with a `flash.error` message.
    fn with_error(self, message: impl Into<String>) -> Response {
        self.with_flash(FlashData {
            error: Some(message.into()),
            ..Default::default()
        })
    }

    /// Redirect with a `flash.info` message.
    fn with_info(self, message: impl Into<String>) -> Response {
        self.with_flash(FlashData {
            info: Some(message.into()),
            ..Default::default()
        })
    }
}

impl RedirectExt for Redirect {
    /// The shared-props layer stores the message on the way out and sets the cookie.
    fn with_flash(self, flash: FlashData) -> Response {
        let mut response = self.into_response();
        response.extensions_mut().insert(PendingFlash(flash));
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::http::header::LOCATION;

    fn flash_of(response: &Response) -> FlashData {
        response
            .extensions()
            .get::<PendingFlash>()
            .expect("pending flash")
            .0
            .clone()
    }

    #[test]
    fn with_error_redirects_and_leaves_the_flash_for_the_next_page() {
        let response = Redirect::to("/auth/login").with_error("Unknown SSO provider");
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[LOCATION], "/auth/login");
        let flash = flash_of(&response);
        assert_eq!(flash.error.as_deref(), Some("Unknown SSO provider"));
        assert!(flash.success.is_none() && flash.info.is_none());
    }

    #[test]
    fn with_success_and_with_info_fill_their_own_slot() {
        let success = flash_of(&Redirect::to("/").with_success("Saved"));
        assert_eq!(success.success.as_deref(), Some("Saved"));
        assert!(success.error.is_none());

        let info = flash_of(&Redirect::to("/").with_info("Heads up"));
        assert_eq!(info.info.as_deref(), Some("Heads up"));
        assert!(info.success.is_none());
    }

    #[test]
    fn with_flash_keeps_every_message() {
        let flash = flash_of(&Redirect::to("/").with_flash(FlashData {
            success: Some("a".into()),
            error: Some("b".into()),
            info: Some("c".into()),
        }));
        assert_eq!(
            (flash.success, flash.error, flash.info),
            (Some("a".into()), Some("b".into()), Some("c".into()))
        );
    }
}
