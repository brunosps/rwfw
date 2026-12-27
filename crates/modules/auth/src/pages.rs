//! What the pages of mod-auth's links share (R22a): the headers of a page with a token in its
//! URL, the page of a link that does not work, and the JSON the same routes answer.

use axum::extract::{FromRequestParts, Request};
use axum::http::header::{CACHE_CONTROL, REFERRER_POLICY};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::AppState;
use rwfw_core::auth::{HalfSession, Owes};
use rwfw_core::client_ip::ClientIp;
use rwfw_core::error::AppError;
use rwfw_core::i18n;
use rwfw_core::view::{RedirectExt, View};
use serde_json::json;
use std::collections::HashMap;

use crate::limits::SignIn;

/// Where a person goes once they are in, without a `return_to`.
pub const HOME: &str = "/home";

/// The layer of a page with a token in its URL, and of its JSON: `Referrer-Policy: no-referrer`
/// (the token does not leave in a `Referer`), `Cache-Control: no-store` and no Turbo snapshot
/// (`view::Sensitive`).
pub async fn token_page(mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(rwfw_core::view::Sensitive);
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

/// The request's path, under the app (the module's router sees it without `/auth`), and
/// whether it wants JSON back (`rwfw_core::view::wants_json`).
pub struct Asked {
    pub path: String,
    pub json: bool,
}

impl<S: Send + Sync> FromRequestParts<S> for Asked {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let path = parts
            .extensions
            .get::<axum::extract::OriginalUri>()
            .map(|uri| uri.0.path().to_string())
            .unwrap_or_else(|| parts.uri.path().to_string());
        let json = rwfw_core::view::wants_json(&path, &parts.headers);
        Ok(Asked { path, json })
    }
}

/// JSON with a status.
pub fn json(status: StatusCode, value: serde_json::Value) -> Response {
    (status, axum::Json(value)).into_response()
}

/// `{"error": code, "code": code}` with a status.
pub fn error(status: StatusCode, code: &str) -> Response {
    json(status, json!({ "error": code, "code": code }))
}

/// Where a link that does not work sends to ask for another.
#[derive(Debug, Clone, Copy)]
pub enum Again {
    /// "Forgot your password?", when it is on.
    Reset,
    /// "Send me a link" of the confirmation.
    Confirmation,
    /// "Send me a link to sign in", when it is on.
    Login,
    /// Nothing to ask for: the change or the undo of an email.
    Nothing,
}

/// "This link is invalid or has expired. If you just used it, sign in.": a 404, the page or
/// `{"error": "invalid_token", "code": "invalid_token", "hint": "sign_in_if_used"}`.
pub fn invalid_link(state: &AppState, v: View, json: bool, again: Again) -> Response {
    if json {
        return self::json(
            StatusCode::NOT_FOUND,
            json!({
                "error": "invalid_token",
                "code": "invalid_token",
                "hint": "sign_in_if_used",
            }),
        );
    }
    let config = crate::config::AuthConfig::from_state(state);
    let again = match again {
        Again::Reset if config.password_reset => "reset",
        Again::Confirmation if config.confirmation_on() => "confirmation",
        Again::Login if config.login_link => "login",
        _ => "",
    };
    let page = v.render("auth/link_invalid", json!({ "again": again }));
    (StatusCode::NOT_FOUND, page).into_response()
}

/// A page with a status other than 200.
pub fn page(status: StatusCode, v: View, name: &str, context: serde_json::Value) -> Response {
    (status, v.render(name, context)).into_response()
}

/// Who is signed in, a pending user included (`SignedIn` of the core), and the session's token:
/// `None` when nobody is.
pub struct Session(pub Option<(rwfw_core::auth::CurrentUser, Option<String>)>);

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let user = parts
            .extensions
            .get::<rwfw_core::auth::CurrentUser>()
            .cloned()
            .or_else(|| {
                parts
                    .extensions
                    .get::<rwfw_core::auth::PendingUser>()
                    .map(|pending| pending.0.clone())
            });
        let token = rwfw_core::auth::extract_session_token(&parts.headers);
        Ok(Session(user.map(|user| (user, token))))
    }
}

impl Session {
    pub fn user(&self) -> Option<&rwfw_core::auth::CurrentUser> {
        self.0.as_ref().map(|(user, _)| user)
    }

    pub fn token(&self) -> Option<&str> {
        self.0.as_ref().and_then(|(_, token)| token.as_deref())
    }
}

/// [`Session`] on the pages that confirm an email: in `optional`, whoever has to set a second factor up
/// confirms the email first, and is signed in there.
pub(crate) struct Confirming(pub Session);

impl<S: Send + Sync> FromRequestParts<S> for Confirming {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Session(session) = Session::from_request_parts(parts, state).await?;
        let half = parts.extensions.get::<HalfSession>();
        Ok(Confirming(Session(session.or_else(|| {
            let half = half.filter(|half| half.owes == Owes::Setup)?;
            let token = rwfw_core::auth::extract_session_token(&parts.headers);
            Some((half.user.clone(), token))
        }))))
    }
}

/// Who sets a second factor up, or confirms: the person signed in, the one who still has to set one
/// up included, and the session's token. Who owes the code goes to its page first.
pub(crate) struct Person {
    pub user: rwfw_core::auth::CurrentUser,
    pub token: String,
}

impl<S: Send + Sync> FromRequestParts<S> for Person {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Ok(Asked { path, json }) = Asked::from_request_parts(parts, state).await;
        let half = parts.extensions.get::<HalfSession>();
        let user = match (parts.extensions.get::<rwfw_core::auth::CurrentUser>(), half) {
            (Some(user), _) => user.clone(),
            (None, Some(half)) if half.owes == Owes::Setup => half.user.clone(),
            (None, Some(half)) if json => {
                return Err(error(StatusCode::FORBIDDEN, half.owes.code()));
            }
            (None, Some(half)) => return Err(Redirect::to(half.owes.path()).into_response()),
            (None, None) => {
                return Err(
                    match parts.extensions.get::<rwfw_core::auth::PendingUser>() {
                        Some(pending) => pending.refusal(&path, &parts.headers, json),
                        None => sign_in_first(json),
                    },
                );
            }
        };
        match rwfw_core::auth::extract_session_token(&parts.headers) {
            Some(token) => Ok(Person { user, token }),
            None => Err(sign_in_first(json)),
        }
    }
}

/// Nobody is signed in where a session is needed: the login page, or a 401 in JSON.
pub fn sign_in_first(json: bool) -> Response {
    if json {
        return error(StatusCode::UNAUTHORIZED, "unauthenticated");
    }
    axum::response::Redirect::to(&rwfw_macros::route!("/auth/login")).into_response()
}

fn wrong_password(json: bool) -> AppError {
    let errors = HashMap::from([(
        "password".to_string(),
        vec![i18n::key!("auth.errors.invalid_password").to_string()],
    )]);
    if json {
        AppError::Unauthorized("invalid_password".into())
    } else {
        AppError::Validation(errors)
    }
}

/// Check `password` against `hash` on a link's page, counted in the sign-in limits of `email`: a
/// wrong one keeps its slots and leaves the token alive.
pub(crate) async fn check_password(
    state: &AppState,
    ip: &ClientIp,
    email: &str,
    password: Option<&str>,
    hash: &str,
    json: bool,
) -> Result<Result<(), Response>, AppError> {
    let attempt = match SignIn::for_account(state, ip, email).await {
        Ok(attempt) => attempt,
        Err(refused) => return Ok(Err(refused)),
    };
    let password = password.unwrap_or_default();
    match rwfw_core::auth::verify_password_async(password, hash).await {
        Ok(true) => {
            attempt.succeeded().await;
            Ok(Ok(()))
        }
        Ok(false) => Err(wrong_password(json)),
        Err(error) => {
            attempt.undo().await;
            Err(error)
        }
    }
}

/// "Send me a new link", by a guest: count it by the grant, mail the link to the grant's email, and
/// answer `back` with one text, also when nothing went because enough links live. JSON: 202.
pub(crate) async fn guest_link_sent(
    state: &AppState,
    grant: &rwfw_core::authz::Grant,
    json: bool,
    locale: &rwfw_core::i18n::Locale,
    back: axum::response::Redirect,
) -> Result<Response, AppError> {
    use crate::limits::{self, Attempts};
    for name in [limits::GUEST_HOUR, limits::GUEST_DAY] {
        if let Err(limited) = state.limits.rate(name).hit(&grant.id.to_string()).await {
            return Ok(limits::refused(state, limited, Attempts::Link));
        }
    }
    crate::guests::again(state, grant.id).await?;
    if json {
        return Ok(self::json(
            StatusCode::ACCEPTED,
            json!({ "status": "accepted" }),
        ));
    }
    let email = crate::accounts::masked(&grant.email);
    let text = locale.t_with(
        i18n::key!("auth.flash.guest_link_sent"),
        &[("email", &email)],
    );
    Ok(back.with_success(text))
}

/// The page that shows the recovery codes, once: it is the answer to the form, and no address has
/// it.
pub(crate) fn recovery_codes(
    v: View,
    json: bool,
    codes: &[crate::second_factor::recovery::RecoveryCode],
    return_to: Option<&str>,
) -> Response {
    let codes: Vec<String> = codes.iter().map(|code| code.reveal()).collect();
    if json {
        return self::json(StatusCode::OK, json!({ "recovery_codes": codes }));
    }
    let context = json!({ "codes": codes, "return_to": return_to.unwrap_or(HOME) });
    v.render("auth/second_factor/codes", context)
}

/// The session cookie of a session just made, on `response`.
pub fn signed_in(state: &AppState, mut response: Response, token: &str) -> Response {
    let ttl = crate::config::AuthConfig::from_state(state).session_ttl;
    rwfw_core::auth::append_set_cookie(
        &mut response,
        rwfw_core::auth::session_cookie(token, ttl, !state.config.is_development()),
    );
    response
}
