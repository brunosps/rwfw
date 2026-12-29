//! The bell: the channel of each user's notifications, the id of its frame, and the four routes
//! of `/__rwfw/notifications/`. The routes find the user as `/__rwfw/stream` does (the session's
//! cookie, the registry's cache, `admit`), skip the shared props and the flash, keep CSRF, and
//! answer `Cache-Control: private, no-store`: the URL is the same for every user.

use axum::extract::{Path, State};
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Extension, Form};
use serde::Deserialize;
use uuid::Uuid;

use super::{Feed, Mark, StoredNotification};
use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::csrf::CsrfToken;
use crate::error::AppError;
use crate::i18n::Locale;
use crate::streams::Listen;

const TARGET: &str = "rwfw::notifications";
/// The template of the frame: the app's `rwfw/notifications/bell.html.j2` replaces it.
const TEMPLATE: &str = "rwfw/notifications/bell";
/// The start of every bell's frame id.
const FRAME_PREFIX: &str = "rwfw-bell-";

/// The rule of [`BELL_CHANNEL`]: the admitted user of the session is the one of the channel.
pub(crate) async fn owner(listen: Listen) -> Result<bool, AppError> {
    let Some(user) = listen.user() else {
        return Ok(false);
    };
    let id: Uuid = listen.param("user")?;
    Ok(user.id == id)
}

/// The id of `user`'s bell: `rwfw-bell-` and the tag the stream's token carries, which does not
/// show the id. Another user in the same browser has another id, and Turbo drops the permanent
/// frame of the one before.
pub(crate) fn frame_id(key: &[u8; 32], user: Uuid) -> String {
    format!(
        "{FRAME_PREFIX}{}",
        crate::streams::token::user_tag(key, Some(user))
    )
}

/// The routes, which every app gets: without a notification in the bell they answer empty.
pub(crate) fn routes() -> axum::Router<AppState> {
    use crate::routes::declare;
    use axum::routing::{get, post};
    axum::Router::new()
        .route(declare("/__rwfw/notifications/bell"), get(bell))
        .route(declare("/__rwfw/notifications/seen"), post(seen))
        .route(declare("/__rwfw/notifications/read"), post(read_all))
        .route(declare("/__rwfw/notifications/{id}/read"), post(read_one))
}

/// The admitted user of the request's session, read again: it is a request, and nothing says when
/// a command blocks the account.
async fn session_user(state: &AppState, headers: &HeaderMap) -> Option<CurrentUser> {
    let session = crate::auth::extract_session_token(headers)
        .map(|token| crate::auth::session_token_hash(&token));
    match crate::streams::machine::session_user(state, session.as_deref(), false).await {
        Ok(user) => crate::streams::machine::admitted(state, user).1,
        Err(error) => {
            tracing::warn!(
                target: TARGET,
                error = %format!("{error:#}"),
                "the bell could not load its session's user"
            );
            None
        }
    }
}

/// `private, no-store`, on every answer.
fn private(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

/// The frame Turbo asked for, when it is a bell's.
fn asked_frame(headers: &HeaderMap) -> Option<String> {
    headers
        .get("turbo-frame")
        .and_then(|value| value.to_str().ok())
        .filter(|frame| {
            frame.starts_with(FRAME_PREFIX)
                && frame.len() <= 64
                && frame
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .map(str::to_string)
}

/// An empty frame, 200: no session, a pending user, the tables missing. A redirect would show
/// as "Content missing" in the frame.
fn empty(headers: &HeaderMap) -> Response {
    let frame = asked_frame(headers).unwrap_or_else(|| "rwfw-bell".to_string());
    private(Html(format!("<turbo-frame id=\"{frame}\"></turbo-frame>")).into_response())
}

/// The badge's text: the count, and "99+" from 100.
fn badge(unseen: u32) -> String {
    if unseen >= 100 {
        "99+".to_string()
    } else {
        unseen.to_string()
    }
}

fn item(notification: &StoredNotification, zone: Option<&jiff::tz::TimeZone>) -> serde_json::Value {
    serde_json::json!({
        "id": notification.id.to_string(),
        "notification": notification.notification,
        "title": notification.title,
        "body": notification.body,
        "url": notification.url,
        "data": notification.data,
        "tenant": notification.tenant,
        "created_at": notification.created_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "when": crate::schedule::when::wall_clock(notification.created_at, zone),
        "read": notification.read,
        "seen": notification.seen,
        "read_url": format!("/__rwfw/notifications/{}/read", notification.id),
    })
}

/// `GET /__rwfw/notifications/bell`: the frame, with the badge, the newest
/// `notifications.bell_items` and "mark all as read".
async fn bell(
    State(state): State<AppState>,
    headers: HeaderMap,
    csrf: Option<Extension<CsrfToken>>,
    locale: Locale,
    extensions: Extensions,
) -> Response {
    let notify = &state.notify;
    if !notify.has_database() {
        return empty(&headers);
    }
    let (Some(user), Some(key)) = (session_user(&state, &headers).await, state.streams.key())
    else {
        return empty(&headers);
    };
    let frame = frame_id(key, user.id);
    let feed = Feed::first(notify.config().bell_items);
    let read = async {
        let page = notify.list(&state.db, user.id, feed).await?;
        let unseen = notify.unseen(&state.db, user.id).await?;
        Ok::<_, super::NotifyError>((page, unseen))
    };
    let (page, unseen) = match read.await {
        Ok(read) => read,
        Err(error) => {
            if super::database::tables_exist(&state.db).await {
                tracing::warn!(target: TARGET, error = %error, "the bell could not read its rows");
            } else {
                tracing::debug!(
                    target: TARGET,
                    "the bell has no table: run the app's migrate command"
                );
            }
            return empty(&headers);
        }
    };
    let upto = page.items.first().map(|newest| newest.mark().to_string());
    let items: Vec<serde_json::Value> = page
        .items
        .iter()
        .map(|row| item(row, notify.inner.zone.as_ref()))
        .collect();
    let ctx = minijinja::context! {
        frame => frame,
        unseen => unseen,
        badge => badge(unseen),
        items => items,
        upto => upto,
        more => page.next.is_some(),
        csrf => csrf.map(|Extension(token)| token.0),
        seen_url => "/__rwfw/notifications/seen",
        read_all_url => "/__rwfw/notifications/read",
    };
    // The shared props skip this route, so `for_user` is asked here.
    let speaks = crate::i18n::refine(
        &state,
        &user,
        &headers,
        locale,
        crate::i18n::chosen(&extensions),
    )
    .await;
    match speaks.sync_scope(|| state.view.render_to_string(TEMPLATE, ctx)) {
        Ok(html) => {
            let mut response = Html(html).into_response();
            // Before the first phase, which keeps a `Content-Language` that is there.
            crate::i18n::finish(&mut response, &speaks);
            private(response)
        }
        Err(error) => {
            tracing::error!(
                target: TARGET,
                template = TEMPLATE,
                error = %crate::view::describe_error(&error, false),
                "the bell's template failed"
            );
            private(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

/// The form of `seen` and of "mark all as read": the mark of the newest row the frame showed.
#[derive(Deserialize)]
struct Upto {
    #[serde(default)]
    upto: Option<String>,
}

impl Upto {
    /// The mark; an empty field is up to the newest row.
    fn mark(&self) -> Result<Option<Mark>, Response> {
        match self
            .upto
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            None => Ok(None),
            Some(text) => text
                .parse()
                .map(Some)
                .map_err(|_| private((StatusCode::BAD_REQUEST, "bad upto").into_response())),
        }
    }
}

fn failed(error: super::NotifyError) -> Response {
    tracing::error!(target: TARGET, error = %error, "a route of the bell failed");
    private(StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `POST /__rwfw/notifications/seen`: the bell was opened, up to `upto`. 204.
async fn seen(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<Upto>,
) -> Response {
    let Some(user) = session_user(&state, &headers).await else {
        return empty(&headers);
    };
    let upto = match form.mark() {
        Ok(upto) => upto,
        Err(response) => return response,
    };
    match state.notify.mark_seen(&state.db, user.id, upto).await {
        Ok(()) => private(StatusCode::NO_CONTENT.into_response()),
        Err(error) => failed(error),
    }
}

/// `POST /__rwfw/notifications/read`: "mark all as read", up to `upto`; 303 to the frame, which
/// the form loads in place.
async fn read_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<Upto>,
) -> Response {
    let Some(user) = session_user(&state, &headers).await else {
        return empty(&headers);
    };
    let upto = match form.mark() {
        Ok(upto) => upto,
        Err(response) => return response,
    };
    match state.notify.mark_all_read(&state.db, user.id, upto).await {
        Ok(()) => private(Redirect::to("/__rwfw/notifications/bell").into_response()),
        Err(error) => failed(error),
    }
}

/// `POST /__rwfw/notifications/{id}/read`: open a row. 303 to its `url`, checked again, or
/// without one back where the click came from; 404 for a row of someone else. A form, not a
/// link: Turbo prefetches a link on hover, and a GET would read it without a click.
async fn read_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(user) = session_user(&state, &headers).await else {
        return empty(&headers);
    };
    let Ok(id) = id.parse::<Uuid>() else {
        return private(StatusCode::NOT_FOUND.into_response());
    };
    match state.notify.mark_read(&state.db, user.id, id).await {
        Ok(Some(read)) => {
            let to = read.url.unwrap_or_else(|| {
                crate::flash::back_url(&headers, &[], state.config.app_url().as_deref())
            });
            private(Redirect::to(&to).into_response())
        }
        Ok(None) => private(StatusCode::NOT_FOUND.into_response()),
        Err(error) => failed(error),
    }
}
