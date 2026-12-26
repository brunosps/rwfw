//! What a program gets when its token does not serve. The 401 is one, whatever the reason: only
//! the log and the app's page say it.

use axum::http::header::WWW_AUTHENTICATE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::error::AppError;
use crate::i18n::key;

fn text(key: &'static str, plain: &'static str) -> String {
    match crate::i18n::current() {
        Some(locale) => locale.t(key),
        None => plain.to_string(),
    }
}

/// The error of a token that does not serve: a 401 `invalid_token`.
pub(crate) fn invalid() -> AppError {
    AppError::public(StatusCode::UNAUTHORIZED, "invalid_token").message(text(
        key!("rwfw.api_tokens.unauthorized"),
        "The API token is missing, is not valid or has ended.",
    ))
}

/// [`invalid`] as an answer.
pub(crate) fn unauthorized() -> Response {
    challenged(invalid().into_response(), true)
}

/// The 401 of whoever sent no token where one is needed: the challenge names no error, since there
/// was no token to be wrong. It is not `Unauthenticated`, which sends a browser to the login.
pub(crate) fn missing() -> Response {
    challenged(invalid().into_response(), false)
}

/// The 403 of what the token's role, or its type, does not free.
pub(crate) fn insufficient_scope() -> AppError {
    AppError::public(StatusCode::FORBIDDEN, "insufficient_scope").message(text(
        key!("rwfw.api_tokens.insufficient_scope"),
        "The API token may not do this.",
    ))
}

/// A 401 with the `WWW-Authenticate` a client of HTTP expects.
pub(crate) fn challenged(mut response: Response, wrong: bool) -> Response {
    if response.status() == StatusCode::UNAUTHORIZED
        && !response.headers().contains_key(WWW_AUTHENTICATE)
    {
        response.headers_mut().insert(
            WWW_AUTHENTICATE,
            HeaderValue::from_static(if wrong {
                "Bearer error=\"invalid_token\""
            } else {
                "Bearer"
            }),
        );
    }
    response
}
