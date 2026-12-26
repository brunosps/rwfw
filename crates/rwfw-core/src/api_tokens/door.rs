//! The door of the API tokens, and the layer of the marked routes.
//!
//! The door is the outermost layer of the app's own host. A `Bearer` with the form of the app's
//! tokens loses its `Cookie` and its `Authorization` there: nothing inside finds a session, a guest
//! or a second identity in the request, and no layer of the app prints the value.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::extract::{MatchedPath, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};

use super::live::{self, Stop};
use super::store::Key;
use super::token::{TokenAccess, refused};
use super::{CALLS, answers, secret, store};
use crate::app::AppState;
use crate::authz::{Logged, VerifyMode, broken, forgot, route_of};
use crate::error::AppError;

/// The request came with a `Bearer`, ours or not: the door writes it for
/// [`wants_json`](crate::flash::wants_json), so a program never gets a page. It decides nothing else.
pub(crate) const BEARER_MARK: &str = "x-rwfw-bearer";

/// The request came with a value of the form of the app's tokens, which nobody checked yet.
#[derive(Clone, Debug)]
pub(crate) struct Presented {
    hash: String,
    /// A marked route took it.
    taken: Arc<AtomicBool>,
}

/// What the layer of the marked routes finds in a request: the app, or a host of
/// `RwfwApp::host`, which has no door.
#[derive(Clone)]
pub(crate) enum TokenDoor {
    App(Box<AppState>),
    OtherHost,
}

/// The value of a `Bearer`.
fn bearer(value: &HeaderValue) -> Option<&str> {
    let (scheme, value) = value.to_str().ok()?.trim().split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| value.trim())
}

/// Around the whole app, in an app with `api_tokens.enabled`. What the app adds with
/// `App::map_router` and the error pages are inside it.
pub(crate) async fn door(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let headers = request.headers_mut();
    headers.remove(BEARER_MARK);
    if headers.get_all(AUTHORIZATION).iter().count() > 1 {
        return AppError::BadRequest("more than one Authorization".into()).into_response();
    }
    let Some(value) = headers.get(AUTHORIZATION).and_then(bearer) else {
        return next.run(request).await;
    };
    let ours = secret::is_form(state.api_tokens.config.prefix(), value).then(|| Presented {
        hash: crate::auth::token_hash(value),
        taken: Arc::default(),
    });
    headers.insert(BEARER_MARK, HeaderValue::from_static("1"));
    let is_ours = ours.is_some();
    if let Some(presented) = ours {
        headers.remove(COOKIE);
        headers.remove(AUTHORIZATION);
        request.extensions_mut().insert(presented);
    }

    let mut response = next.run(request).await;
    if is_ours {
        response.headers_mut().remove(SET_COOKIE);
    }
    answers::challenged(response, is_ours)
}

fn sends_to_login(response: &Response) -> bool {
    response
        .extensions()
        .get::<crate::auth::LoginRedirect>()
        .is_some()
}

/// Whether the request came with one of the app's tokens: no cookie counts in it, so there is
/// nothing for the CSRF check to protect.
pub(crate) fn has_token(extensions: &axum::http::Extensions) -> bool {
    extensions.get::<Presented>().is_some()
}

/// Inside the app's layers, where the route is known: gives the marked routes the app, answers a
/// 401 to a program that a page would send to the login, and says once for each route that a token
/// came to one without `.tokens()`.
pub(crate) async fn inside(
    State((state, logged)): State<(AppState, Arc<Logged>)>,
    mut request: Request,
    next: Next,
) -> Response {
    let presented = request.extensions().get::<Presented>().cloned();
    let matched = request.extensions().get::<MatchedPath>().cloned();
    let program = came_with_bearer(request.headers());
    request
        .extensions_mut()
        .insert(TokenDoor::App(Box::new(state)));
    let mut response = next.run(request).await;
    if program && sends_to_login(&response) {
        response = AppError::Unauthenticated { pending: false }.into_response();
    }
    if let (Some(presented), Some(route)) = (presented, matched)
        && !presented.taken.load(Ordering::Relaxed)
        && logged.first(route.as_str())
    {
        tracing::warn!(
            target: "rwfw::api_tokens",
            route = route.as_str(),
            "an API token came to a route without `.tokens()`, where it is nobody: mark the group \
             of the route, or send the token elsewhere"
        );
    }
    response
}

/// `.tokens()` on a group of routes: an API token counts on the routes added before it, in an app
/// with `api_tokens.enabled`.
///
/// ```ignore
/// Router::new()
///     .route("/api/projects/{id}/versions", get(list).post(publish))
///     .tokens()
/// ```
///
/// - Whoever is signed in enters as before, with the cookie and the CSRF check.
/// - Every answer to a token must have checked a resource (`find`, `require`, `can`, `filter`,
///   `can_many`, `#[input(authorize = can_on(..))]`), or said why not
///   ([`ApiToken::skip`](super::ApiToken::skip)): one that did neither becomes a 500, in production
///   too. A [`Kind`](super::Kind), whose rules are the app's, has no such alarm.
/// - The answers to a token go out with `Cache-Control: private, no-store`.
/// - It adds up with [`.guests()`](crate::authz::Guests::guests), in any order.
pub trait Tokens {
    fn tokens(self) -> Self;
}

impl Tokens for Router<AppState> {
    fn tokens(self) -> Self {
        self.layer(from_fn_with_state(
            Arc::new(Logged::default()),
            tokens_middleware,
        ))
    }
}

async fn tokens_middleware(
    State(logged): State<Arc<Logged>>,
    mut request: Request,
    next: Next,
) -> Response {
    let state = match request.extensions().get::<TokenDoor>() {
        Some(TokenDoor::App(state)) => state.clone(),
        Some(TokenDoor::OtherHost) => {
            tracing::error!(
                target: "rwfw::api_tokens",
                "`.tokens()` in a router of RwfwApp::host, where API tokens have no door: serve \
                 these routes on the app's own host"
            );
            return broken(
                VerifyMode::default(),
                "`.tokens()` is not for a router of RwfwApp::host",
            );
        }
        // `api_tokens` is off, or a router outside `RwfwApp`: a token is nobody.
        None => return next.run(request).await,
    };
    let Some(presented) = request.extensions().get::<Presented>().cloned() else {
        return next.run(request).await;
    };
    if presented.taken.swap(true, Ordering::Relaxed) {
        // A group inside a group.
        return next.run(request).await;
    }

    let access = match enter(&state, &presented.hash).await {
        Ok(access) => Arc::new(access),
        Err(response) => return private(*response),
    };
    let mode = request
        .extensions()
        .get::<VerifyMode>()
        .copied()
        .unwrap_or_default();
    let method = request.method().clone();
    let route = route_of(&request);
    request.extensions_mut().insert(access.clone());

    let mut response = next.run(request).await;

    if asks_for_a_person(&response) {
        response = answers::insufficient_scope().into_response();
    } else if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        // It would outlive the token.
        tracing::error!(
            target: "rwfw::api_tokens",
            route = %route,
            "the route opened a WebSocket for an API token, which nothing would close once the \
             token is revoked: leave it out of `.tokens()`"
        );
        response = broken(
            mode,
            &format!("{route} opened a WebSocket for an API token"),
        );
    } else if !access.checked.load(Ordering::Relaxed)
        && state
            .authz
            .types
            .contains_key(access.key.target.kind.as_str())
        && forgot(&method, &route, &response)
    {
        if !mode.test && logged.first(&route) {
            tracing::error!(
                target: "rwfw::authz",
                route = %route,
                "the route answered an API token without checking a resource (.tokens()), so the \
                 answer became a 500: check with `authz.find`, `authz.require`, `authz.filter` or \
                 `#[input(authorize = can_on(..))]`, or say why it needs none with \
                 `token.skip(\"reason\")`"
            );
        }
        response = broken(
            mode,
            &format!("{route} answered an API token without checking a resource (.tokens())"),
        );
    }
    private(response)
}

/// The token of `hash`, live, or the answer to it. In this order: find it, count the call (also of
/// a token that stopped, so a forgotten program does not call without end), and only then ask
/// whether the owner still has the role. The value of before a rotation, once its hours are over,
/// counts apart: whoever still has it must not take the calls of the new one.
async fn enter(state: &AppState, hash: &str) -> Result<TokenAccess, Box<Response>> {
    let failed = |error: AppError| Box::new(error.into_response());
    let no = |stop: Stop, id| {
        refused(stop, id);
        Box::new(answers::unauthorized())
    };
    let found = store::find(&state.db, hash)
        .await
        .map_err(|error| failed(error.into()))?
        .ok_or_else(|| no(Stop::Unknown, None))?;
    let id = Some(found.key.id);
    if state.api_tokens.config.per_token > 0 {
        state
            .limits
            .rate(CALLS)
            .hit(&match found.value_lives {
                true => found.key.id.to_string(),
                false => format!("{}:old", found.key.id),
            })
            .await
            .map_err(|limited| failed(limited.into()))?;
    }
    if let Some(stop) = found.stop(state) {
        return Err(no(stop, id));
    }
    let Key {
        target,
        role,
        owner,
        ..
    } = &found.key;
    if let Some(owner) = *owner
        && !live::owner_holds(state, &state.db, target, role, owner)
            .await
            .map_err(failed)?
    {
        return Err(no(Stop::Role, id));
    }
    if let Err(error) = store::touch(&state.db, &found.key).await {
        tracing::warn!(target: "rwfw::api_tokens", %error, "the last use of a token was not written");
    }
    Ok(TokenAccess::new(found.key, hash.to_string()))
}

/// The handler wants a person signed in: with a live token that is a 403, not a 401, which would
/// say the token is wrong.
fn asks_for_a_person(response: &Response) -> bool {
    sends_to_login(response)
        || response
            .extensions()
            .get::<crate::auth::SignInRequired>()
            .is_some()
}

fn private(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

/// Whether the door saw a `Bearer` in the request.
pub(crate) fn came_with_bearer(headers: &HeaderMap) -> bool {
    headers.contains_key(BEARER_MARK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bearer_is_read_in_any_case() {
        let read = |text: &'static str| bearer(&HeaderValue::from_static(text)).map(str::to_string);
        assert_eq!(read("Bearer abc").as_deref(), Some("abc"));
        assert_eq!(read("bearer  abc ").as_deref(), Some("abc"));
        assert_eq!(read("Basic abc"), None);
        assert_eq!(read("Bearer"), None);
    }
}
