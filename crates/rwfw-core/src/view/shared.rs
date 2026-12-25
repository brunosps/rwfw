//! Shared props: the values every template gets without the handler passing them
//! (`auth`, `flash`, `errors`, `old`, `csrf_token`, `modules`, `app_title`, `app_url`,
//! `is_development`).
//!
//! [`shared_props_middleware`] builds them once per request and stores them as the
//! [`SharedProps`] request extension; the [`View`](crate::view::View) extractor merges
//! them under the handler's props. An app middleware that runs inside this one can add
//! keys by editing the extension (the Coffrebox i18n module injects the locale this way).

use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::error::ValidationFailed;
use crate::flash::{self, Carried, FLASH_COOKIE, PendingFlash};
use axum::body::{Body, Bytes, HttpBody as _};
use axum::extract::{OriginalUri, Request, State};
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, Serialize)]
pub struct SharedData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthData>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flash: Option<FlashData>,
    pub errors: HashMap<String, String>,
    pub csrf_token: String,
    pub modules: Vec<ModuleNavData>,
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthData {
    pub user: SharedAuthUser,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SharedAuthUser {
    pub id: uuid::Uuid,
    pub name: String,
    pub email: String,
    /// The email is confirmed. A pending user of `auth.email_confirmation: required` is here
    /// with `false`, so a layout can offer the logout.
    pub email_verified: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct FlashData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModuleNavData {
    pub name: String,
    pub nav_items: Vec<crate::module::NavItem>,
}

/// Request extension holding the shared props as a JSON object.
///
/// Formerly `rwfw_core::inertia::shared::InertiaSharedProps` (renamed in 0.1.0-alpha.8).
#[derive(Clone, Debug)]
pub struct SharedProps(pub serde_json::Value);

/// Loads the current user and what the previous request left for this page (flash, `errors`,
/// `old`; see [`crate::flash`]), and stores the result as the [`SharedProps`] extension. Static
/// asset paths, `/__rwfw/*` and `/health` skip it.
///
/// On the way out it stores what the response leaves for the next page: the flash of
/// [`RedirectExt`](crate::view::RedirectExt), and for a form posted from a page, the errors of
/// an `AppError::Validation` with the submitted fields. That answer becomes a `303` back to the
/// form's page.
///
/// Formerly `rwfw_core::inertia::shared::inertia_shared_middleware`.
pub async fn shared_props_middleware(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();
    if path.starts_with("/assets/")
        || path.starts_with("/vendor/")
        || path.starts_with("/__rwfw/")
        || path == "/health"
    {
        return next.run(request).await;
    }

    let current_user = if let Some(token) = crate::auth::extract_session_token(request.headers()) {
        match crate::auth::find_current_user(&state.db, &token).await {
            Ok(user) => user,
            Err(error) => {
                tracing::warn!(error = %error, "Failed to load current user for shared props");
                None
            }
        }
    } else {
        None
    };

    // The mode, for `Verified`, which does not see the state. In `required`, a user without a
    // confirmed email is a `PendingUser`: everything that reads `CurrentUser` sees nobody.
    let mode = state.email_confirmation();
    request.extensions_mut().insert(mode);
    if let Some(user) = &current_user {
        match crate::auth::admit_in(user.clone(), mode) {
            Ok(user) => {
                request.extensions_mut().insert(user);
            }
            Err(pending) => {
                request.extensions_mut().insert(pending);
            }
        }
    }

    // A prefetch, or live validation, reads nothing, and live validation also leaves nothing for
    // the next page: its answer is for the form's script (`crate::precognition`). The refresh of
    // a live page never takes the row of the cookie either, since it may be the answer to a form
    // sent from another tab; with the key of the render it shows again what that page showed
    // (R37). Any other page reads the row nobody showed yet, and marks it only once its response
    // is a 2xx, so a redirect on the way (a login guard) does not use it up.
    let precognitive = crate::precognition::is_precognitive(request.headers());
    let quiet = flash::is_prefetch(request.headers()) || precognitive;
    let session = flash::session_of(request.headers());
    let mut reading = Reading::None;
    if !quiet && flash::is_stream_refresh(request.headers()) {
        if let Some(key) = flash::refresh_key(request.headers()) {
            match flash::read_shown(&state.db, &key, &session).await {
                Ok(Some(carried)) => reading = Reading::Shown { key, carried },
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(error = %error, "Failed to read the flash a page showed");
                }
            }
        }
    } else if !quiet
        && let Some(token) = cookie_value(request.headers(), FLASH_COOKIE).filter(|t| !t.is_empty())
    {
        reading = match flash::read_fresh(&state.db, token).await {
            Ok(Some(fresh)) => Reading::Fresh {
                id: fresh.id,
                key: flash::new_key(),
                carried: fresh.carried,
            },
            Ok(None) => Reading::Spent,
            Err(error) => {
                // An older schema without the `shown_*` columns: the read of before.
                tracing::warn!(
                    error = %error,
                    "Failed to read the flash left by the previous request; taking it instead. \
                     Run the app's `migrate` if the rwfw_flash table lacks the shown_* columns"
                );
                match flash::take(&state.db, token).await {
                    Ok(carried) => Reading::Taken(carried.unwrap_or_default()),
                    Err(error) => {
                        tracing::warn!(error = %error, "Failed to read the flash left by the previous request");
                        Reading::Spent
                    }
                }
            }
        };
    }
    let (carried, flash_key) = match &reading {
        Reading::Fresh { key, carried, .. } | Reading::Shown { key, carried } => {
            (carried.clone(), Some(key.clone()))
        }
        Reading::Taken(carried) => (carried.clone(), None),
        Reading::Spent | Reading::None => (Carried::default(), None),
    };

    let form = Submission::of(&request).filter(|_| !precognitive);
    if form.is_some() {
        request = keep_form_body(request).await;
    }
    let body = request.extensions().get::<FormBody>().cloned();
    // A multipart form's text fields come from `storage::Form`, which reads the body.
    let multipart = form
        .as_ref()
        .filter(|_| {
            flash::content_type(request.headers()).is_some_and(|mime| mime == "multipart/form-data")
        })
        .map(|_| {
            let fields = crate::storage::form::FormFields::default();
            request.extensions_mut().insert(fields.clone());
            fields
        });

    let csrf_token = request
        .extensions()
        .get::<crate::csrf::CsrfToken>()
        .map(|token| token.0.clone())
        .unwrap_or_default();
    let shared = build_shared_props(&state, current_user, carried, flash_key, csrf_token);
    // What the error page reads (`auth`): kept apart from the request's, which an app middleware
    // inside this one may edit and which the response never sees.
    let for_error = shared.clone();
    request.extensions_mut().insert(SharedProps(shared));

    // Read before the request goes: an `AppError::Unauthenticated` answers JSON, and a browser
    // gets what `#[input]` gives it instead.
    let wants_json = flash::wants_json(&path, request.headers());
    let request_headers = request.headers().clone();
    let asked_page = asked_page(&request);
    let mut response = next.run(request).await;
    if precognitive {
        return response;
    }
    if let Some(required) = response
        .extensions()
        .get::<crate::auth::SignInRequired>()
        .copied()
        && !wants_json
    {
        return match asked_page {
            _ if required.pending => crate::auth::pending_refusal(&path, &request_headers, false),
            Some(page) => crate::auth::login_redirect_to(&page),
            None => {
                crate::auth::login_redirect(&request_headers, state.config.app_url().as_deref())
            }
        };
    }

    let leave = match (&form, response.extensions().get::<ValidationFailed>()) {
        (Some(form), Some(failed)) => {
            Some(form.back(&state, failed, body.as_ref(), multipart.as_ref()))
        }
        _ => None,
    };
    let (leave, back) = match leave {
        Some((carried, back)) => (Some(carried), Some(back)),
        None => (
            response
                .extensions()
                .get::<PendingFlash>()
                .map(|pending| Carried {
                    flash: Some(pending.0.clone()),
                    ..Carried::default()
                }),
            None,
        ),
    };

    let mut new_token = None;
    if let Some(carried) = leave {
        match flash::store(&state.db, &carried).await {
            Ok(token) => {
                new_token = Some(token);
                if let Some(back) = back {
                    response = Redirect::to(&back).into_response();
                }
            }
            Err(error) => tracing::error!(
                error = %error,
                "Failed to store the flash for the next page; run the app's `migrate` if the \
                 rwfw_flash table is missing"
            ),
        }
    }

    // The row this page read is bound to its render once the page was served; a redirect or an
    // error leaves it, and its cookie, for the page that follows.
    let served = response.status().is_success();
    let cookie = match (new_token, &reading) {
        (Some(token), _) => Some(flash::cookie(&token, !state.config.is_development())),
        (None, Reading::Fresh { id, key, .. }) => {
            if served {
                if let Err(error) = flash::mark_shown(&state.db, id, key, &session).await {
                    tracing::warn!(error = %error, "Failed to mark the flash as shown");
                }
                Some(flash::expired_cookie())
            } else {
                None
            }
        }
        (None, Reading::Spent | Reading::Taken(_)) => Some(flash::expired_cookie()),
        (None, Reading::Shown { .. } | Reading::None) => None,
    };
    if let Some(cookie) = cookie
        && let Ok(value) = cookie.parse()
    {
        response.headers_mut().append(SET_COOKIE, value);
    }
    if response.status().as_u16() >= 400 {
        response.extensions_mut().insert(ErrorShared(for_error));
    }
    response
}

/// Response extension on an error answer (status 400 and up): a clone of the shared props, for the
/// error page to show `auth`. A request the layer skips, or one that failed before it, has none.
#[derive(Clone, Debug)]
pub(crate) struct ErrorShared(pub serde_json::Value);

/// What the request read from `rwfw_flash` before the handler.
enum Reading {
    /// Nothing was read: no cookie, a prefetch, live validation, or a refresh without a key.
    None,
    /// The cookie's row nobody showed yet, with the key this render gives its `<rwfw-stream>`.
    Fresh {
        id: String,
        key: String,
        carried: Carried,
    },
    /// The cookie names no row to show: it is gone, shown, or past its time.
    Spent,
    /// The row of the cookie, already deleted: the schema has no `shown_*` columns yet.
    Taken(Carried),
    /// A refresh: the row its page showed, found by the page's key.
    Shown { key: String, carried: Carried },
}

/// A form posted from a page, seen before the handler runs.
struct Submission {
    headers: HeaderMap,
}

/// The body of a form-encoded submission, kept for `old` and `_back`.
#[derive(Clone)]
struct FormBody(Bytes);

impl Submission {
    fn of(request: &Request) -> Option<Self> {
        flash::is_html_form(request.method(), request.uri().path(), request.headers()).then(|| {
            Self {
                headers: request.headers().clone(),
            }
        })
    }

    /// What goes to the next page, and where the form goes back to. The fields are the
    /// form-encoded body's, or those a `storage::Form` read of a multipart one.
    fn back(
        &self,
        state: &AppState,
        failed: &ValidationFailed,
        body: Option<&FormBody>,
        multipart: Option<&crate::storage::form::FormFields>,
    ) -> (Carried, String) {
        let pairs: Vec<(String, String)> = match (body, multipart) {
            (Some(body), _) => serde_urlencoded::from_bytes(&body.0).unwrap_or_default(),
            (None, Some(fields)) => fields.0.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            (None, None) => Vec::new(),
        };
        let (old, dropped) = flash::old_input(&pairs, &state.config.secret_fields());
        if !dropped.is_empty() {
            tracing::warn!(
                fields = ?dropped,
                limit = flash::OLD_INPUT_LIMIT,
                "Form values too long to give back to the page"
            );
        }
        let back = flash::back_url(&self.headers, &pairs, state.config.app_url().as_deref());
        (
            Carried {
                flash: None,
                errors: failed.0.clone(),
                old,
            },
            back,
        )
    }
}

/// Read a form-encoded body up to the CSRF limit and put the same bytes back for the handler.
/// A body of unknown size (no `Content-Length`), or past the limit, is left alone and gives no
/// `old`.
async fn keep_form_body(request: Request) -> Request {
    let urlencoded = flash::content_type(request.headers())
        .is_some_and(|mime| mime == "application/x-www-form-urlencoded");
    let size = request.body().size_hint().upper();
    if !urlencoded || !size.is_some_and(|size| size <= crate::csrf::FORM_FIELD_LIMIT as u64) {
        return request;
    }
    let (mut parts, body) = request.into_parts();
    match axum::body::to_bytes(body, crate::csrf::FORM_FIELD_LIMIT).await {
        Ok(bytes) => {
            parts.extensions.insert(FormBody(bytes.clone()));
            Request::from_parts(parts, Body::from(bytes))
        }
        Err(_) => Request::from_parts(parts, Body::empty()),
    }
}

/// Where the login comes back to for a page asked for by its address (a link in an email): itself.
/// `None` for a form and a frame, which come back to the page they are on.
pub(crate) fn asked_page(request: &Request) -> Option<String> {
    if request.method() != Method::GET || request.headers().contains_key(super::TURBO_FRAME) {
        return None;
    }
    let uri = match request.extensions().get::<OriginalUri>() {
        Some(original) => &original.0,
        None => request.uri(),
    };
    uri.path_and_query()
        .and_then(|page| flash::local_path(page.as_str()))
}

fn build_shared_props(
    state: &AppState,
    current_user: Option<CurrentUser>,
    carried: Carried,
    flash_key: Option<String>,
    csrf_token: String,
) -> serde_json::Value {
    let auth = current_user.map(|user| AuthData {
        user: SharedAuthUser {
            id: user.id,
            name: user.name,
            email: user.email,
            email_verified: user.email_verified,
        },
        roles: user.roles,
        permissions: user.permissions,
    });

    serde_json::json!({
        "auth": auth,
        "flash": carried.flash,
        "errors": crate::validation::first_messages(carried.errors),
        "old": carried.old,
        "csrf_token": csrf_token,
        "rwfw_flash_key": flash_key,
        "modules": state.modules_nav(),
        "app_title": state.config.app_title(),
        "app_url": state.config.app_url(),
        "is_development": state.config.is_development(),
    })
}

fn cookie_value<'a>(headers: &'a axum::http::HeaderMap, name: &str) -> Option<&'a str> {
    let cookie_header = headers.get(COOKIE)?.to_str().ok()?;
    cookie_header.split(';').find_map(|cookie| {
        let (key, value) = cookie.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}
