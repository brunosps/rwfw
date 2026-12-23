//! `/__rwfw/mail`: each Mailable of the app, rendered from its `preview()` without sending
//! (`docs/specs/r22-email.md`, section 12). Only in the declared development (and under the
//! test harness, which no network reaches) and to a client on the loopback; 404 anywhere else.

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use serde::Deserialize;

use super::job::{MailableRegistration, registered};
use super::render;
use crate::app::AppState;
use crate::client_ip::{ClientIp, Source};
use crate::csrf::CsrfToken;

/// The routes of the page, in the framework's routes.
pub(crate) fn routes() -> Router<AppState> {
    use crate::routes::declare;
    Router::new()
        .route(declare("/__rwfw/mail"), get(index))
        .route(declare("/__rwfw/mail/{name}"), get(show))
        .route(declare("/__rwfw/mail/{name}/html"), get(html))
        .route(declare("/__rwfw/mail/{name}/send"), post(send))
}

/// The declared development (or the test harness), and a client on the loopback that no
/// unresolved proxy stands for.
fn allowed(state: &AppState, client: &ClientIp, headers: &HeaderMap) -> bool {
    let open = state.config.is_development_declared() || state.config.is_test_harness();
    if !open || state.mail.inner.is_none() {
        return false;
    }
    let forwarded = headers.contains_key("forwarded") || headers.contains_key("x-forwarded-for");
    client.addr().to_canonical().is_loopback()
        && match client.source() {
            // A proxy on this machine that sent the header without being trusted.
            Source::Socket => !forwarded,
            // The trusted proxies resolved the client to the loopback.
            Source::Forwarded => true,
            // The loopback is a trusted proxy by default: a browser on this machine sends no
            // header and reads as a proxy without one.
            Source::Unknown => {
                !forwarded && client.unknown == Some(crate::client_ip::Unknown::ProxyWithoutHeader)
            }
        }
}

fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

fn find(state: &AppState, name: &str) -> Option<&'static MailableRegistration> {
    registered(&state.config)
        .into_iter()
        .find(|registration| registration.name == name)
}

#[derive(Deserialize)]
struct Options {
    locale: Option<String>,
    sent: Option<String>,
}

fn page(state: &AppState, context: minijinja::Value) -> Response {
    match state.view.render_to_string("rwfw/dev/mail", context) {
        Ok(body) => Html(body).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the page rwfw/dev/mail did not render: {error:#}"),
        )
            .into_response(),
    }
}

/// The languages of a mail: the `<base>.<locale>.html.j2` and `.txt.j2` the templates have.
fn locales(state: &AppState, base: &str) -> Vec<String> {
    let prefix = format!("{base}.");
    let mut found: Vec<String> = state
        .view
        .template_names()
        .iter()
        .filter_map(|name| name.strip_prefix(&prefix))
        .filter_map(|rest| {
            rest.strip_suffix(".html.j2")
                .or_else(|| rest.strip_suffix(".txt.j2"))
        })
        // `receipt.subject.txt.j2` is the subject's template, not a locale.
        .filter(|locale| !locale.is_empty() && !locale.contains('.') && *locale != "subject")
        .map(str::to_string)
        .collect();
    found.sort();
    found.dedup();
    found
}

async fn index(State(state): State<AppState>, client: ClientIp, headers: HeaderMap) -> Response {
    if !allowed(&state, &client, &headers) {
        return not_found();
    }
    let mails: Vec<minijinja::Value> = registered(&state.config)
        .into_iter()
        .map(|registration| {
            let options = (registration.options)();
            let templates = render::templates(&state.view, options.template, None);
            minijinja::context! {
                name => registration.name,
                type_name => registration.qualified(),
                html => templates.html,
                text => templates.text,
                locales => locales(&state, options.template),
                sensitive => options.sensitive,
            }
        })
        .collect();
    page(&state, minijinja::context! { mode => "index", mails })
}

async fn show(
    State(state): State<AppState>,
    client: ClientIp,
    headers: HeaderMap,
    csrf: Option<axum::Extension<CsrfToken>>,
    Path(name): Path<String>,
    Query(query): Query<Options>,
) -> Response {
    if !allowed(&state, &client, &headers) {
        return not_found();
    }
    let Some(registration) = find(&state, &name) else {
        return not_found();
    };
    let options = (registration.options)();
    let locale = query.locale.as_deref().and_then(render::locale_tag);
    let rendered = (registration.preview)(state.clone(), locale.clone()).await;
    let sendable = state.mail.inner.as_ref().is_some_and(|mail| {
        mail.config
            .send_by
            .first()
            .and_then(|first| mail.config.transports.get(first))
            .is_some_and(|transport| !transport.delivers())
    });
    // A tag of `locale_tag` is letters, digits and `-`: it goes in the URL as it is.
    let html_url = match &locale {
        Some(locale) => format!("/__rwfw/mail/{}/html?locale={locale}", registration.name),
        None => format!("/__rwfw/mail/{}/html", registration.name),
    };
    let mut context = minijinja::context! {
        mode => "show",
        name => registration.name,
        type_name => registration.qualified(),
        locale => locale,
        locales => locales(&state, options.template),
        html_url => html_url,
        sendable => sendable,
        csrf => csrf.map(|axum::Extension(token)| token.0),
        sent => query.sent,
    };
    context = match rendered {
        Ok(message) => {
            let headers: Vec<(String, String)> = message.rendered.headers.clone();
            minijinja::context! {
                subject => message.rendered.subject.clone(),
                headers => headers,
                text => message.rendered.text.clone(),
                has_html => message.rendered.html.is_some(),
                size => message.raw().len(),
                recipients => message.recipients().to_vec(),
                ..context
            }
        }
        Err(error) => minijinja::context! { error => format!("{error:#}"), ..context },
    };
    page(&state, context)
}

async fn html(
    State(state): State<AppState>,
    client: ClientIp,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(query): Query<Options>,
) -> Response {
    if !allowed(&state, &client, &headers) {
        return not_found();
    }
    let Some(registration) = find(&state, &name) else {
        return not_found();
    };
    let locale = query.locale.as_deref().and_then(render::locale_tag);
    let body = match (registration.preview)(state.clone(), locale).await {
        Ok(message) => message.rendered.html.clone().unwrap_or_default(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    let mut response = Html(body).into_response();
    // The mail's HTML runs no script and reaches nothing but its images, even opened by itself.
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src http: https: data:",
        ),
    );
    response
}

async fn send(
    State(state): State<AppState>,
    client: ClientIp,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if !allowed(&state, &client, &headers) {
        return not_found();
    }
    let Some(registration) = find(&state, &name) else {
        return not_found();
    };
    match (registration.send_preview)(state.clone()).await {
        Ok(id) => {
            Redirect::to(&format!("/__rwfw/mail/{}?sent={id}", registration.name)).into_response()
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the preview of mail `{name}` was not queued: {error}"),
        )
            .into_response(),
    }
}
