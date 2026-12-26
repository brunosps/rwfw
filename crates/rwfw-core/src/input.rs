//! The runtime of `#[input]` (`rwfw_macros::input`): a form or JSON body that reaches the handler
//! only when the request may send it and it is valid.
//!
//! ```ignore
//! use rwfw_macros::input;
//!
//! #[input(authorize = can("blog.posts.create"))]
//! #[derive(Debug, serde::Deserialize, Validate)]
//! pub struct CreatePostInput {
//!     #[validate(length(min = 1, max = 200, message = "Title is required"))]
//!     pub title: String,
//! }
//!
//! async fn post(user: CurrentUser, input: CreatePostInput) -> Result<Response, AppError> { .. }
//! ```
//!
//! The extractor works in this order:
//!
//! 1. **Authorize**, before reading the body ([`Input::authorize`]). Nobody signed in: a page
//!    goes to `/auth/login?return_to=<the form's page>`, an API gets 401. Signed in without
//!    permission: 403.
//! 2. **Read** the body by its `Content-Type`: a form (a repeated field fills a `Vec`) or JSON;
//!    anything else is 415. A value that does not fit its field is an error of that field.
//! 3. **Validate** with [`Validate`].
//! 4. **Check** with [`Input::check`], the rule of `#[input(check = ...)]` that may ask the
//!    database. Its errors join those of the validation, after them.
//!
//! A failure in 3 or 4 is [`AppError::Validation`]: a form posted from a page goes back to it
//! with `errors` and `old` (see [`crate::flash`]), an API gets 422.
//!
//! A request with `Precognition: true` (live validation, see [`crate::precognition`]) goes the
//! same way and gets the answer instead of reaching the handler: `204` when the fields of
//! `Precognition-Validate-Only` are valid, `422` with their errors otherwise.

use std::collections::HashMap;
use std::future::Future;

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;
use validator::Validate;

use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::error::{AppError, ValidationFailed};
use crate::precognition::Precognitive;

/// What `#[input]` implements: the authorization rule of the struct. The rest (reading and
/// validating) comes from [`extract`].
pub trait Input: DeserializeOwned + Validate + Send + Sized {
    /// Whether this request may send the input. `Ok(false)` answers like a missing login when
    /// nobody is signed in, and 403 otherwise.
    fn authorize(auth: &mut Authorize<'_>) -> impl Future<Output = Result<bool, AppError>> + Send;

    /// The rules the validation cannot see, such as a value already in the database: the
    /// `check = ...` of `#[input]`. It runs after [`Validate`], whenever the body was read, so the
    /// values may be invalid. `Err(AppError::Validation(..))` gives errors of fields; another
    /// error answers as usual.
    fn check(&self, auth: &mut Authorize<'_>) -> impl Future<Output = Result<(), AppError>> + Send {
        let _ = auth;
        std::future::ready(Ok(()))
    }
}

/// What an authorization rule sees: the signed-in user, the app, and the route's parameters.
/// The body is not read yet.
pub struct Authorize<'a> {
    parts: &'a mut Parts,
    state: &'a AppState,
}

impl<'a> Authorize<'a> {
    pub fn new(parts: &'a mut Parts, state: &'a AppState) -> Self {
        Self { parts, state }
    }

    /// The signed-in user, if any.
    pub fn user(&self) -> Option<&CurrentUser> {
        self.parts.extensions.get::<CurrentUser>()
    }

    /// Whether the signed-in user has `permission` (an admin has every one).
    pub fn can(&self, permission: &str) -> bool {
        self.user().is_some_and(|user| user.can(permission))
    }

    pub fn state(&self) -> &AppState {
        self.state
    }

    /// The checks of the request by resource ([`Authz`](crate::authz::Authz)), as the user
    /// signed in now: `auth.authz().require(&db, &project, ProjectAction::Manage).await?`. They
    /// share the request's cache, and mark the request for `verify_authorized`. The tenant is the
    /// scope's once something asked for it (`auth.db()`): ask for the database first.
    pub fn authz(&mut self) -> crate::authz::Authz {
        crate::authz::Authz::of_parts(self.parts, self.state)
    }

    /// What the guest of the request may open, the last link opened first: empty without one, and
    /// on a route without `.guests()` ([`Guests`](crate::authz::Guests)). A scope resolver of the
    /// app reads it to find the tenant before it reads a row, and lets the guest in with
    /// [`Scope::guest_only`](crate::scope::Scope::guest_only).
    pub fn grants(&self) -> &[crate::authz::Grant] {
        self.guest()
            .map(|guest| guest.grants.as_slice())
            .unwrap_or_default()
    }

    /// The API token of the request, on a route with `.tokens()`
    /// ([`Tokens`](crate::api_tokens::Tokens)).
    pub fn token(&self) -> Option<crate::api_tokens::ApiToken> {
        crate::api_tokens::ApiToken::of(self.parts, self.state)
    }

    pub(crate) fn token_access(&self) -> Option<&std::sync::Arc<crate::api_tokens::TokenAccess>> {
        self.parts.extensions.get()
    }

    pub(crate) fn guest(&self) -> Option<&std::sync::Arc<crate::authz::guests::GuestAccess>> {
        self.parts.extensions.get()
    }

    /// Tell `verify_authorized` that this request was authorized: what `anyone`, `can("x")` and
    /// `can_on` do. A rule of the app's own that decides without `auth.authz()` calls it too. A
    /// guest still needs the check of a resource.
    pub fn mark_authorized(&self) {
        if let Some(marker) = self.parts.extensions.get::<crate::authz::Marker>() {
            marker.mark();
        }
    }

    /// The route's parameter `name` as the text the request carries, `None` when the route has
    /// none by that name.
    pub(crate) async fn route_param(&mut self, name: &str) -> Option<String> {
        let params = axum::extract::RawPathParams::from_request_parts(self.parts, self.state)
            .await
            .ok()?;
        params
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_string())
    }

    /// The route's parameters, as `Path<T>` reads them: `let id: i32 = auth.path().await?`.
    pub async fn path<T>(&mut self) -> Result<T, AppError>
    where
        T: DeserializeOwned + Send,
    {
        Path::<T>::from_request_parts(self.parts, self.state)
            .await
            .map(|Path(value)| value)
            .map_err(|rejection| AppError::BadRequest(rejection.body_text()))
    }

    /// The request without its body: headers, URI, extensions.
    pub fn parts(&self) -> &Parts {
        self.parts
    }

    pub(crate) fn parts_mut(&mut self) -> &mut Parts {
        self.parts
    }

    /// A header's value, when it is there and is text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
    }

    /// The request's [`ScopedDb`](crate::scope::ScopedDb), in its transaction with its scope: a
    /// rule sees the tenant's rows as the handler will. Not inside a scope resolver, which the
    /// scope depends on.
    pub async fn db(&mut self) -> Result<crate::scope::ScopedDb, AppError> {
        crate::scope::scoped_db(self.parts, self.state).await
    }

    /// Whether the answer shows the errors of `field`. False only in live validation, for a
    /// field the user did not touch: a [`Input::check`] that costs can skip it.
    pub fn validates(&self, field: &str) -> bool {
        if !crate::precognition::is_precognitive(&self.parts.headers) {
            return true;
        }
        match crate::precognition::validate_only(&self.parts.headers) {
            None => true,
            Some(only) => only
                .iter()
                .any(|name| crate::precognition::covers(name, field)),
        }
    }
}

/// The rules `#[input(authorize = ...)]` names. A path to an
/// `async fn(&mut Authorize<'_>) -> Result<bool, AppError>` works the same way.
///
/// `anyone`, `can("x")` and `can_on` mark the request as authorized for `verify_authorized`;
/// `authenticated` does not, since being signed in is not a check of a resource.
pub mod rules {
    use super::{AppError, Authorize};
    use crate::authz::Load;
    use std::future::{Future, ready};
    use std::str::FromStr;

    /// Anyone, signed in or not.
    pub fn anyone(auth: &mut Authorize<'_>) -> impl Future<Output = Result<bool, AppError>> + Send {
        auth.mark_authorized();
        ready(Ok(true))
    }

    /// Anyone signed in.
    pub fn authenticated(
        auth: &mut Authorize<'_>,
    ) -> impl Future<Output = Result<bool, AppError>> + Send {
        ready(Ok(auth.user().is_some()))
    }

    /// A signed-in user with `permission`.
    pub fn can(
        auth: &mut Authorize<'_>,
        permission: &'static str,
    ) -> impl Future<Output = Result<bool, AppError>> + Send {
        auth.mark_authorized();
        ready(Ok(auth.can(permission)))
    }

    /// A signed-in user with a role on the resource that allows `action`, or a guest whose grant
    /// does: the route's parameter `param` is the resource's `Id`, and the check is `require_id`,
    /// with the `refine` (`#[input(authorize = can_on(Action::X, Type, "param"))]`).
    ///
    /// - A `param` the route does not have, or that does not convert to the `Id`: 404.
    /// - An API token's role, or its type, does not free `action`: `insufficient_scope`, a 403.
    /// - Nobody, or a pending user: `Ok(false)`, which is the login or a 401.
    /// - Whoever may not even `VIEW` it: `Err(NotFound)`, as for a row that does not exist.
    /// - Whoever sees it and may not `action`: `Ok(false)`, a 403.
    /// - A `refine` that cuts: its [`Denied`](crate::authz::Denied), as it is.
    pub async fn can_on<P>(
        auth: &mut Authorize<'_>,
        action: P::Action,
        param: &'static str,
    ) -> Result<bool, AppError>
    where
        P: Load,
        P::Id: FromStr,
    {
        auth.mark_authorized();
        if auth.user().is_none() && auth.guest().is_none() && auth.token_access().is_none() {
            return Ok(false);
        }
        let id = auth
            .route_param(param)
            .await
            .and_then(|raw| raw.parse::<P::Id>().ok())
            .ok_or_else(|| AppError::NotFound("Not found".into()))?;
        let db = auth.db().await?;
        match auth.authz().require_id::<P>(&db, id, action).await {
            Ok(()) => Ok(true),
            Err(AppError::Forbidden(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// Authorize, read, validate and check `T` from the request. `#[input]` calls this from the
/// `FromRequest` it writes for the struct.
pub async fn extract<T: Input>(request: Request, state: &AppState) -> Result<T, Response> {
    let (mut parts, body) = request.into_parts();
    let precognitive = crate::precognition::is_precognitive(&parts.headers);
    let answer = |response: Response| {
        if precognitive {
            crate::precognition::answer(response)
        } else {
            response
        }
    };

    let allowed = T::authorize(&mut Authorize::new(&mut parts, state)).await;
    match allowed {
        Ok(true) => {}
        Ok(false) => return Err(answer(denied(&parts, state, precognitive))),
        Err(error) => return Err(answer(error.into_response())),
    }

    // The precognition layer keeps the body of a precognitive request; without the layer (a
    // router of its own) the body is still in the request.
    let (content_type, bytes) = match parts.extensions.remove::<Precognitive>() {
        Some(kept) => (kept.content_type, kept.body),
        None => (
            crate::flash::content_type(&parts.headers),
            Bytes::from_request(Request::from_parts(parts.clone(), body), state)
                .await
                .map_err(|rejection| {
                    // A body over the limit is the framework's 413, which the error pages
                    // render; any other failure to read it keeps axum's answer.
                    answer(if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                        AppError::PayloadTooLarge("Payload too large".into()).into_response()
                    } else {
                        rejection.into_response()
                    })
                })?,
        ),
    };
    let only = precognitive
        .then(|| crate::precognition::validate_only(&parts.headers))
        .flatten();
    let input: T = match read(content_type.as_deref(), &bytes) {
        Ok(input) => input,
        Err(response) => {
            let errors = response
                .extensions()
                .get::<ValidationFailed>()
                .map(|failed| failed.0.clone());
            // serde stops at the first value that does not fit: its error goes back even for
            // a field outside `Precognition-Validate-Only`, since the others went unchecked.
            return Err(match errors {
                Some(errors) if precognitive => crate::precognition::failed(errors),
                _ => answer(response),
            });
        }
    };

    // The body may have taken as long as its sender wanted: an API token revoked meanwhile stops
    // here. On Postgres the commit asks once more; on SQLite nothing rolls back.
    if let Some(token) = Authorize::new(&mut parts, state).token_access().cloned()
        && !parts.method.is_safe()
        && let Err(error) = token.still(state, &state.db, false).await
    {
        return Err(answer(error.into_response()));
    }

    let mut errors = match input.validate() {
        Ok(()) => HashMap::new(),
        Err(failed) => match crate::validation::into_app_error(failed) {
            AppError::Validation(errors) => errors,
            other => return Err(answer(other.into_response())),
        },
    };
    match input.check(&mut Authorize::new(&mut parts, state)).await {
        Ok(()) => {}
        Err(AppError::Validation(more)) => {
            for (field, messages) in more {
                errors.entry(field).or_default().extend(messages);
            }
        }
        Err(error) => return Err(answer(error.into_response())),
    }

    // The whole map, the errors of `check` included, before it goes to either answer.
    crate::i18n::translate_errors(&mut errors);
    if precognitive {
        return Err(verdict(errors, only.as_deref()));
    }
    if !errors.is_empty() {
        return Err(AppError::Validation(errors).into_response());
    }
    Ok(input)
}

/// The answer to a precognitive request: the errors of the requested fields, or `204`.
fn verdict(errors: HashMap<String, Vec<String>>, only: Option<&[String]>) -> Response {
    let errors = crate::precognition::keep(errors, only);
    if errors.is_empty() {
        crate::precognition::success()
    } else {
        crate::precognition::failed(errors)
    }
}

/// Nobody signed in: the login page (coming back to the form's page) or 401. Signed in, a guest or
/// an API token: 403.
/// Signed in without the confirmed email `required` asks for: the confirmation's page, or a 403
/// `email_not_confirmed`. Live validation always gets the JSON.
fn denied(parts: &Parts, state: &AppState, precognitive: bool) -> Response {
    let guest = parts
        .extensions
        .get::<std::sync::Arc<crate::authz::guests::GuestAccess>>();
    if parts
        .extensions
        .get::<std::sync::Arc<crate::api_tokens::TokenAccess>>()
        .is_some()
    {
        return crate::api_tokens::answers::insufficient_scope().into_response();
    }
    if parts.extensions.get::<CurrentUser>().is_some() || guest.is_some() {
        return AppError::Forbidden("Forbidden".into()).into_response();
    }
    if parts.extensions.get::<crate::auth::PendingUser>().is_some() {
        return crate::auth::pending_refusal(parts.uri.path(), &parts.headers, precognitive);
    }
    if precognitive || crate::flash::wants_json(parts.uri.path(), &parts.headers) {
        return AppError::Unauthorized("Unauthenticated".into()).into_response();
    }
    crate::auth::login_redirect(&parts.headers, state.config.app_url().as_deref())
}

fn read<T: DeserializeOwned>(content_type: Option<&str>, bytes: &[u8]) -> Result<T, Response> {
    match content_type {
        Some("application/x-www-form-urlencoded") => {
            from_form(bytes).map_err(IntoResponse::into_response)
        }
        Some(mime) if mime == "application/json" || mime.ends_with("+json") => {
            let mut json = serde_json::Deserializer::from_slice(bytes);
            serde_path_to_error::deserialize(&mut json).map_err(|error| {
                let path = error.path().to_string();
                let inner = error.into_inner();
                if inner.is_syntax() || inner.is_eof() {
                    AppError::BadRequest(format!("Malformed JSON body: {inner}")).into_response()
                } else {
                    field_error(path, inner.to_string()).into_response()
                }
            })
        }
        _ => {
            let response = (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                axum::Json(serde_json::json!({
                    "error": "Expected a form or JSON body",
                    "code": "unsupported_media_type",
                })),
            )
                .into_response();
            Err(crate::error::ErrorInfo::framework(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
            )
            .mark(response))
        }
    }
}

/// A form-encoded body read into `T`, repeated names into a `Vec`, as `#[input]` reads it; also
/// `storage::FormData::parse`.
pub(crate) fn from_form<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, AppError> {
    let form = serde_html_form::Deserializer::new(form_urlencoded::parse(bytes));
    serde_path_to_error::deserialize(form).map_err(|error| {
        let path = error.path().to_string();
        field_error(path, error.into_inner().to_string())
    })
}

/// A body that does not fit the struct: an error of the field when one can be named, else 400.
fn field_error(path: String, message: String) -> AppError {
    let named = (path != ".").then_some(path);
    let missing = message
        .strip_prefix("missing field `")
        .and_then(|rest| rest.split_once('`'))
        .map(|(field, _)| field.to_string());
    let locale = crate::i18n::current();
    let (field, text) = match (missing, named) {
        (Some(missing), parent) => {
            let field = match parent {
                Some(parent) => format!("{parent}.{missing}"),
                None => missing.clone(),
            };
            let text = match &locale {
                Some(locale) => {
                    let label = crate::i18n::label(locale, &[&field, &missing]);
                    locale.t_with(
                        crate::i18n::key!("rwfw.validation.missing_field"),
                        &[("field", &label)],
                    )
                }
                None => format!("The {missing} field is required."),
            };
            (field, text)
        }
        (None, Some(field)) => {
            let text = match &locale {
                Some(locale) => {
                    let label = crate::i18n::label(locale, &[&field]);
                    locale.t_with(
                        crate::i18n::key!("rwfw.validation.invalid_value"),
                        &[("field", &label)],
                    )
                }
                None => format!("Invalid value for {field}"),
            };
            (field, text)
        }
        (None, None) => return AppError::BadRequest(message),
    };
    AppError::Validation(HashMap::from([(field, vec![text])]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    struct Post {
        #[allow(dead_code)]
        title: String,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        views: Option<i32>,
        #[serde(default)]
        #[allow(dead_code)]
        author: Option<Author>,
    }

    #[derive(Debug, Deserialize)]
    struct Author {
        #[allow(dead_code)]
        name: String,
    }

    const FORM: Option<&str> = Some("application/x-www-form-urlencoded");
    const JSON: Option<&str> = Some("application/json");

    fn errors_of(response: Response) -> (StatusCode, HashMap<String, Vec<String>>) {
        let errors = response
            .extensions()
            .get::<ValidationFailed>()
            .map(|failed| failed.0.clone())
            .unwrap_or_default();
        (response.status(), errors)
    }

    #[test]
    fn a_form_fills_a_vec_from_a_repeated_field_and_json_works_too() {
        let post: Post = read(FORM, b"title=Hi&tags=a&tags=b").unwrap();
        assert_eq!(post.tags, vec!["a", "b"]);
        let post: Post = read(JSON, br#"{"title":"Hi","views":3}"#).unwrap();
        assert_eq!(post.views, Some(3));
        let post: Post = read(Some("application/vnd.api+json"), br#"{"title":"Hi"}"#).unwrap();
        assert!(post.tags.is_empty());
    }

    #[test]
    fn a_value_that_does_not_fit_is_an_error_of_its_field() {
        let (status, errors) = errors_of(read::<Post>(FORM, b"title=Hi&views=many").unwrap_err());
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(errors["views"], vec!["Invalid value for views"]);

        let (_, errors) = errors_of(read::<Post>(FORM, b"views=1").unwrap_err());
        assert_eq!(errors["title"], vec!["The title field is required."]);

        let (_, errors) =
            errors_of(read::<Post>(JSON, br#"{"title":"Hi","views":"x"}"#).unwrap_err());
        assert_eq!(errors["views"], vec!["Invalid value for views"]);

        let (_, errors) =
            errors_of(read::<Post>(JSON, br#"{"title":"Hi","author":{}}"#).unwrap_err());
        assert_eq!(errors["author.name"], vec!["The name field is required."]);
    }

    #[test]
    fn a_broken_body_or_another_type_is_not_a_field_error() {
        let response = read::<Post>(JSON, b"{").unwrap_err();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(response.extensions().get::<ValidationFailed>().is_none());
        let response = read::<Post>(JSON, b"1").unwrap_err();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = read::<Post>(Some("text/plain"), b"title=Hi").unwrap_err();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let response = read::<Post>(None, b"title=Hi").unwrap_err();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
}
