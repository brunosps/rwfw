//! `/auth/guest/{token}`: the page of a guest's link (R34). The GET shows what it opens and spends
//! nothing: a mail client's link reader opens it too. The POST spends it and opens the access in the
//! browser that sent it, which goes to the page of the invite.
//!
//! - A browser that has the access goes straight to that page, and spends nothing.
//! - A link used or late, while the grant lives, offers a new one to the email of the grant, masked:
//!   the mail may have been forwarded. A grant that ended answers as a link that never was.
//! - With another account signed in the page shows both, and the person picks: go on as a guest with
//!   the account still in, or sign it out.
//! - A browser open for another email changes to this one, and the page says so.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::authz::Grant;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use serde_json::json;

use crate::accounts;
use crate::config::GuestsOn;
use crate::forms::GuestOpenInput;
use crate::guests::{self, Access};
use crate::limits::GuestOpened;
use crate::links::plain;
use crate::pages::{self, Asked, Session};

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
        .post(post)
        .layer(axum::middleware::from_fn(pages::token_page))
}

/// A link that opens nothing: never made, or of a grant that ended.
fn invalid(v: View, json: bool) -> Response {
    if json {
        return pages::error(StatusCode::NOT_FOUND, "invalid_token");
    }
    pages::page(
        StatusCode::NOT_FOUND,
        v,
        "auth/guest_open",
        json!({ "shown": "invalid" }),
    )
}

/// The link was used or is late, and its grant lives: 410, with the way to a new link.
fn used(v: View, asked: &Asked, grant: &Grant) -> Response {
    let email = accounts::masked(&grant.email);
    if asked.json {
        return pages::json(
            StatusCode::GONE,
            json!({ "error": "link_used", "code": "link_used", "email": email }),
        );
    }
    pages::page(
        StatusCode::GONE,
        v,
        "auth/guest_open",
        json!({
            "shown": "used",
            "action": asked.path,
            "email": email,
            "title": plain(&grant.title),
        }),
    )
}

/// The access is open: the page of the invite.
fn opened(json: bool, to: &str) -> Response {
    if json {
        return pages::json(StatusCode::OK, json!({ "status": "open", "opens": to }));
    }
    Redirect::to(to).into_response()
}

async fn get(
    _on: GuestsOn,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    session: Session,
    asked: Asked,
    v: View,
) -> Result<Response, AppError> {
    let Some(link) = guests::of_token(&state, &raw).await? else {
        return Ok(invalid(v, asked.json));
    };
    let grant = &link.grant;
    let other = session.user().filter(|user| !guests::is_for(grant, user));
    let browser = guests::of_browser(&state, &headers).await?;
    let is_open = browser.live.iter().any(|open| open.id == grant.id);
    if is_open && other.is_none() {
        return Ok(opened(asked.json, &grant.opens));
    }
    if !is_open && !link.live {
        return Ok(used(v, &asked, grant));
    }
    let title = plain(&grant.title);
    if asked.json {
        return Ok(pages::json(
            StatusCode::OK,
            json!({
                "email": grant.email,
                "title": title,
                "signed_in_as": other.map(|user| &user.email),
                "expires_at": link.expires_at,
            }),
        ));
    }
    let another_guest = browser
        .live
        .iter()
        .chain(&browser.expired)
        .find(|open| open.email_key() != grant.email_key());
    Ok(v.render(
        "auth/guest_open",
        json!({
            "shown": "open",
            "action": asked.path,
            "email": grant.email,
            "title": title,
            "signed_in_as": other.map(|user| &user.email),
            "open_for": another_guest.map(|open| &open.email),
        }),
    ))
}

/// POST: count, spend the link and open the access; with `sign_out=1`, the account of this browser
/// signs out in the same transaction. A browser that has the access keeps it, and spends nothing.
#[allow(clippy::too_many_arguments)]
async fn post(
    _on: GuestsOn,
    _counted: GuestOpened,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    session: Session,
    asked: Asked,
    v: View,
    input: GuestOpenInput,
) -> Result<Response, AppError> {
    let leaving = input.sign_out.as_deref() == Some("1");
    let sign_out = session.token().filter(|_| leaving);
    let Some(link) = guests::of_token(&state, &raw).await? else {
        return Ok(invalid(v, asked.json));
    };
    let browser = guests::of_browser(&state, &headers).await?;
    let mut response = if browser.live.iter().any(|open| open.id == link.grant.id) {
        if let Some(session) = sign_out {
            guests::end_session(&state, &state.db, session).await?;
        }
        opened(asked.json, &link.grant.opens)
    } else {
        match guests::open(&state, &headers, &raw, sign_out).await? {
            Access::Nothing => return Ok(invalid(v, asked.json)),
            Access::Used(grant) => return Ok(used(v, &asked, &grant)),
            Access::Open { cookie, to } => {
                let mut response = opened(asked.json, &to);
                rwfw_core::auth::append_set_cookie(&mut response, cookie);
                response
            }
        }
    };
    if sign_out.is_some() {
        rwfw_core::auth::append_set_cookie(
            &mut response,
            rwfw_core::auth::expired_session_cookie(),
        );
    }
    Ok(response)
}
