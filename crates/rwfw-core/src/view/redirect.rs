//! Redirects that carry a one-shot flash message.
//!
//! The flash travels in the `rwfw_flash` cookie and is exposed to the next page as
//! the `flash` shared prop (see [`crate::view::shared`]).

use axum::http::header::SET_COOKIE;
use axum::response::{IntoResponse, Redirect, Response};

use super::shared::{FlashData, flash_cookie};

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
/// Replaces the `Inertia::redirect_with_*` helpers (removed in 0.1.0-alpha.9).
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
    fn with_flash(self, flash: FlashData) -> Response {
        let mut response = self.into_response();
        if let Some(cookie) = flash_cookie(&flash) {
            if let Ok(value) = cookie.parse() {
                response.headers_mut().append(SET_COOKIE, value);
            }
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::shared::{FLASH_COOKIE, flash_from_cookie};
    use axum::http::StatusCode;
    use axum::http::header::LOCATION;

    fn flash_of(response: &Response) -> FlashData {
        let cookie = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|value| value.starts_with(&format!("{FLASH_COOKIE}=")))
            .expect("flash cookie");
        let value = cookie
            .trim_start_matches(&format!("{FLASH_COOKIE}="))
            .split(';')
            .next()
            .unwrap();
        flash_from_cookie(value).expect("decodable flash")
    }

    #[test]
    fn with_error_redirects_and_sets_the_flash_cookie() {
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
