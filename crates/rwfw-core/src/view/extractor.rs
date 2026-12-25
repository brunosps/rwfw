use axum::extract::{FromRequestParts, OriginalUri};
use axum::http::header::{ACCEPT, VARY};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use serde_json::{Map, Value};
use std::convert::Infallible;

use super::navigation::Sensitive;
use super::renderer::{BlockAnswer, ViewRenderer};
use super::shared::SharedProps;
use crate::app::AppState;
use crate::assets::importmap::RequestImportMap;

/// Header Turbo sends with every request made by a `<turbo-frame>`, carrying
/// the frame's id.
pub const TURBO_FRAME: HeaderName = HeaderName::from_static("turbo-frame");

/// The header of a live page's refresh (`stream.js`): its GET of the page.
pub const RWFW_REFRESH: HeaderName = HeaderName::from_static("x-rwfw-refresh");

/// The blocks a live page's refresh asks for, and the header of an answer made of them.
pub const RWFW_BLOCK: HeaderName = HeaderName::from_static("x-rwfw-block");

/// The most blocks one refresh asks for.
const MAX_BLOCKS: usize = 8;

/// The blocks of an `X-Rwfw-Block` header: block names, each once, up to [`MAX_BLOCKS`].
/// Anything else is ignored, and the answer is the whole page.
fn asked_blocks(headers: &HeaderMap) -> Option<Vec<String>> {
    let value = headers.get(RWFW_BLOCK)?.to_str().ok()?;
    let mut blocks: Vec<String> = Vec::new();
    for name in value.split_ascii_whitespace() {
        if !super::renderer::is_block_name(name) {
            return None;
        }
        if !blocks.iter().any(|known| known == name) {
            blocks.push(name.to_string());
        }
    }
    (!blocks.is_empty() && blocks.len() <= MAX_BLOCKS).then_some(blocks)
}

/// Axum extractor for rendering server-side HTML views.
///
/// Renders MiniJinja templates to HTML. Shared props
/// (`auth`/`flash`/`errors`/`csrf_token`/`modules`) are injected automatically
/// from the [`SharedProps`] request extension.
///
/// A request from a Turbo Frame (header `Turbo-Frame: results`) gets only the
/// template's `results` block when that block holds `<turbo-frame
/// id="results">` and appears in the page as rendered; otherwise the full page.
/// [`View::fragment`] picks a block explicitly.
///
/// On a route behind the [`sensitive`](super::sensitive) middleware the
/// template also gets `sensitive: true`, whatever the handler passes.
#[derive(Clone)]
pub struct View {
    renderer: ViewRenderer,
    shared: Value,
    reactive_secret_key: Option<Vec<u8>>,
    fragment: Option<String>,
    turbo_frame: Option<String>,
    /// The blocks a live page's refresh asks for (`X-Rwfw-Block`).
    blocks: Option<Vec<String>>,
    /// A live page's refresh: the answer is never stored by a cache.
    refresh: bool,
    sensitive: bool,
    /// Whether a failed render shows the error on the page: only in development. Elsewhere the
    /// page is a plain 500 and the detail stays in the log.
    show_errors: bool,
    /// The request's import map, so the page and the response's CSP use the same one.
    import_map: Option<RequestImportMap>,
    /// When the request arrived and whose session it is, for `channel()`: `None` outside a
    /// request.
    /// When the request arrived, the session's user (pending or not) and the admitted one.
    stream_page: Option<(u64, Option<uuid::Uuid>, Option<uuid::Uuid>)>,
    pub url: String,
    pub is_turbo_stream: bool,
    pub headers: HeaderMap,
}

impl View {
    /// Render `template` (e.g. `"blog/index"`) with `props` merged over shared
    /// props, returning a `200 OK` HTML response.
    pub fn render(&self, template: &str, props: Value) -> Response {
        self.render_status(StatusCode::OK, template, props)
    }

    /// Render with an explicit status (e.g. `422` to re-render a form with errors).
    ///
    /// Every response carries `Vary: Turbo-Frame, X-Rwfw-Block`, because the same URL answers
    /// a frame request and a live page's refresh with fragments and a normal request with the
    /// page.
    pub fn render_status(&self, status: StatusCode, template: &str, props: Value) -> Response {
        let (ctx, page) = self.context(props);
        let blocks = self.blocks.as_ref().filter(|_| {
            status == StatusCode::OK && self.fragment.is_none() && self.turbo_frame.is_none()
        });
        let rendered = self.with_import_map(|| match (&self.fragment, &self.turbo_frame, blocks) {
            (Some(block), _, _) => self
                .renderer
                .render_block(template, block, ctx)
                .map(Answer::Html),
            (None, Some(frame), _) => self
                .renderer
                .render_for_frame(template, frame, ctx)
                .map(Answer::Html),
            (None, None, Some(blocks)) => self
                .renderer
                .render_for_blocks(template, blocks, ctx)
                .map(Answer::Blocks),
            (None, None, None) => self
                .renderer
                .render_to_string(template, ctx)
                .map(Answer::Html),
        });
        let mut response = match rendered {
            Ok(Answer::Html(html) | Answer::Blocks(BlockAnswer::Page(html))) => {
                (status, Html(html)).into_response()
            }
            Ok(Answer::Blocks(BlockAnswer::Blocks(blocks))) => blocks_response(status, &blocks),
            Err(error) => {
                tracing::error!(
                    template = %template,
                    block = self.fragment.as_deref(),
                    error = %describe_error(&error, false),
                    "view render failed"
                );
                let page = if self.show_errors {
                    format!(
                        "<h1>Template error</h1><pre>{}</pre>",
                        escape_html(&describe_error(&error, true))
                    )
                } else {
                    "<h1>Internal server error</h1>".to_string()
                };
                (StatusCode::INTERNAL_SERVER_ERROR, Html(page)).into_response()
            }
        };
        response
            .headers_mut()
            .append(VARY, HeaderValue::from_static("Turbo-Frame"));
        response
            .headers_mut()
            .append(VARY, HeaderValue::from_static("X-Rwfw-Block"));
        // A refresh's answer, a page or its blocks, is the tab's alone: a CDN that ignores
        // `Vary` must not keep it in place of the page.
        if self.refresh || self.blocks.is_some() {
            response.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
        }
        // A page with a channel's token holds the session's tag and the request's instant: a
        // shared cache would hand both to the next visitor.
        if signed_a_channel(&page)
            && !response
                .headers()
                .contains_key(axum::http::header::CACHE_CONTROL)
        {
            response.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                HeaderValue::from_static("private"),
            );
        }
        response
    }

    /// The template's context: the props over the shared props, and the hidden variable
    /// `channel()` reads.
    fn context(&self, props: Value) -> (minijinja::Value, Option<minijinja::Value>) {
        let ctx = minijinja::Value::from_serialize(self.merge(props));
        match self.stream_page {
            Some((t, user, admitted)) => {
                let page = minijinja::Value::from_object(
                    crate::streams::template::PageStream::new(t, user, admitted),
                );
                let ctx = minijinja::context! {
                    __rwfw_stream => page.clone(),
                    ..ctx
                };
                (ctx, Some(page))
            }
            None => (ctx, None),
        }
    }

    /// Render a template fragment (no surrounding layout) to a raw HTML string,
    /// e.g. for Turbo Stream payloads. With [`View::fragment`], only that block.
    pub fn render_fragment(&self, template: &str, props: Value) -> String {
        let (ctx, _page) = self.context(props);
        let rendered = self.with_import_map(|| match &self.fragment {
            Some(block) => self.renderer.render_block(template, block, ctx),
            None => self.renderer.render_to_string(template, ctx),
        });
        rendered.unwrap_or_else(|error| {
            tracing::error!(
                template = %template,
                block = self.fragment.as_deref(),
                error = %describe_error(&error, false),
                "view fragment render failed"
            );
            String::new()
        })
    }

    /// A copy of this view that renders only `block` of the template, as the
    /// block appears in the full page:
    ///
    /// ```ignore
    /// v.fragment("results").render("blog/posts/index", props)
    /// ```
    ///
    /// The whole page is rendered first, so `props` must be the page's data. A
    /// block that is not part of the rendered page (inside a false `if` or a
    /// `for` loop) is a template error. Takes precedence over the automatic
    /// Turbo Frame response.
    pub fn fragment(&self, block: &str) -> View {
        View {
            fragment: Some(block.to_string()),
            ..self.clone()
        }
    }

    /// The `Turbo-Frame` request header: the id of the frame that made the
    /// request, if any.
    pub fn turbo_frame(&self) -> Option<&str> {
        self.turbo_frame.as_deref()
    }

    /// Render a stateless reactive component and return its signed root HTML.
    ///
    /// Handlers pass the returned string into a normal page render and mark it
    /// safe in MiniJinja:
    ///
    /// ```ignore
    /// v.render("page", context! { counter => v.reactive(&Counter { count: 0 }) })
    /// ```
    ///
    /// The component template can use `{{ on("increment") }}` to emit the
    /// phase-1 trigger attributes.
    pub fn reactive<C>(&self, component: &C) -> String
    where
        C: crate::reactive::ReactiveComponent,
    {
        let Some(key) = self.reactive_secret_key.as_deref() else {
            tracing::error!("reactive component rendered without a reactive secret key");
            return String::new();
        };
        crate::reactive::render_component(component, &self.renderer, key).unwrap_or_else(|error| {
            tracing::error!(error = %error, "reactive component render failed");
            String::new()
        })
    }

    /// Render with the request's import map as the one `importmap()` writes.
    fn with_import_map<R>(&self, render: impl FnOnce() -> R) -> R {
        match &self.import_map {
            Some(map) => map.during(render),
            None => render(),
        }
    }

    fn merge(&self, props: Value) -> Value {
        let mut merged = match (&self.shared, props) {
            (Value::Object(shared), Value::Object(page)) => {
                let mut merged = shared.clone();
                for (key, value) in page {
                    merged.insert(key, value);
                }
                Value::Object(merged)
            }
            (_, page) => page,
        };
        if let Value::Object(map) = &mut merged {
            if self.sensitive {
                map.insert("sensitive".to_string(), Value::Bool(true));
            }
            // A frame's own answer must not point the frame at itself: Turbo refuses a
            // matching `<turbo-frame>` whose `src` is the URL it came from, and empties
            // the frame. `<x-poll>` and `<x-lazy>` leave `src` out when this is their id.
            if let Some(frame) = &self.turbo_frame {
                map.insert("turbo_frame".to_string(), Value::String(frame.clone()));
            }
        }
        merged
    }
}

/// What a render gives: HTML, or a refresh's blocks.
enum Answer {
    Html(String),
    Blocks(BlockAnswer),
}

/// A refresh's blocks: each in a `<template data-rwfw-block>`, with the header `X-Rwfw-Block`
/// naming them, which tells `stream.js` the answer is not the page.
fn blocks_response(status: StatusCode, blocks: &[(String, String)]) -> Response {
    let mut body = String::new();
    for (name, html) in blocks {
        body.push_str("<template data-rwfw-block=\"");
        body.push_str(name);
        body.push_str("\">");
        body.push_str(html);
        body.push_str("</template>\n");
    }
    let names: Vec<&str> = blocks.iter().map(|(name, _)| name.as_str()).collect();
    let mut response = (status, Html(body)).into_response();
    if let Ok(value) = HeaderValue::from_str(&names.join(" ")) {
        response.headers_mut().insert(RWFW_BLOCK, value);
    }
    response
}

/// Whether the render signed a channel.
fn signed_a_channel(page: &Option<minijinja::Value>) -> bool {
    page.as_ref()
        .and_then(|page| page.downcast_object_ref::<crate::streams::template::PageStream>())
        .is_some_and(crate::streams::template::PageStream::used)
}

/// The error followed by each cause under it. An error inside a component or another
/// `include` reaches the page as "could not render include", with the reason (an
/// undefined filter, a `duration_ms` with no unit) only in its source chain, which
/// MiniJinja's own display leaves out. `verbose` adds each error's template excerpt.
pub(crate) fn describe_error(error: &minijinja::Error, verbose: bool) -> String {
    let mut out = if verbose {
        format!("{error:#}")
    } else {
        error.to_string()
    };
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        out.push_str("\ncaused by: ");
        match cause.downcast_ref::<minijinja::Error>() {
            Some(cause) if verbose => out.push_str(&format!("{cause:#}")),
            _ => out.push_str(&cause.to_string()),
        }
        source = cause.source();
    }
    out
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl FromRequestParts<AppState> for View {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let shared = parts
            .extensions
            .get::<SharedProps>()
            .map(|props| props.0.clone())
            .unwrap_or_else(|| Value::Object(Map::new()));

        crate::i18n::warn_if_prop_differs(&parts.extensions);

        let url = parts
            .extensions
            .get::<OriginalUri>()
            .map(|uri| uri.0.to_string())
            .unwrap_or_else(|| parts.uri.to_string());

        let is_turbo_stream = parts
            .headers
            .get(ACCEPT)
            .and_then(|value| value.to_str().ok())
            .map(|accept| accept.contains("text/vnd.turbo-stream.html"))
            .unwrap_or(false);

        let blocks = asked_blocks(&parts.headers);
        let refresh = parts.headers.contains_key(RWFW_REFRESH);
        let turbo_frame = parts
            .headers
            .get(TURBO_FRAME)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|frame| !frame.is_empty())
            .map(str::to_string);

        // The session's user, pending or not, from the extensions shared props put: never the
        // `auth.user` of the props, which a pending user also fills. One left out of a guest's
        // request is still the session's, which the live page is opened with.
        let admitted = parts
            .extensions
            .get::<crate::auth::CurrentUser>()
            .map(|user| user.id);
        let user = admitted.or_else(|| {
            parts
                .extensions
                .get::<crate::auth::PendingUser>()
                .map(|pending| pending.0.id)
                .or_else(|| {
                    let left_out = parts.extensions.get::<crate::authz::guests::GuestOnly>();
                    left_out.map(|account| account.0)
                })
        });
        let arrived = parts
            .extensions
            .get::<crate::streams::Arrival>()
            .map_or_else(crate::streams::now_ms, |arrival| arrival.0);

        Ok(View {
            renderer: state.view.clone(),
            shared,
            reactive_secret_key: state.reactive_secret_key.clone(),
            fragment: None,
            turbo_frame,
            blocks,
            refresh,
            sensitive: parts.extensions.get::<Sensitive>().is_some(),
            show_errors: state.config.is_development(),
            import_map: parts.extensions.get::<RequestImportMap>().cloned(),
            stream_page: Some((arrived, user, admitted)),
            url,
            is_turbo_stream,
            headers: parts.headers.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::TemplateRoot;
    use axum::http::header::CONTENT_TYPE;

    fn view(turbo_frame: Option<&str>) -> View {
        // A folder per call: tests run in parallel, and one rewriting a template while
        // another reads it gives the reader half a file.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rwfw_view_extractor_{}_{}_{}",
            std::process::id(),
            turbo_frame.unwrap_or("none"),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("page.html.j2"),
            r#"<html><body><h1>{{ title }}</h1>{% block results %}<turbo-frame id="results">{{ csrf_token }}</turbo-frame>{% endblock %}{% block note %}<p>note</p>{% endblock %}{% if false %}{% block hidden %}<p>hidden</p>{% endblock %}{% endif %}</body></html>"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("live.html.j2"),
            r#"<html><body><h1>{{ title }}</h1>{% block items %}<div id="items">I</div>{% endblock %}{% block tally %}<div id="tally">T</div>{% endblock %}{% block note %}<p>note</p>{% endblock %}</body></html>"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("flag.html.j2"),
            "{% if sensitive %}sensitive{% else %}normal{% endif %}",
        )
        .unwrap();
        std::fs::write(
            dir.join("outer.html.j2"),
            r#"<p>{% include "inner.html.j2" %}</p>"#,
        )
        .unwrap();
        std::fs::write(dir.join("inner.html.j2"), r#"{{ "10" | duration_ms }}"#).unwrap();
        std::fs::write(
            dir.join("frame_name.html.j2"),
            "{{ turbo_frame if turbo_frame is defined else 'none' }}",
        )
        .unwrap();
        View {
            renderer: ViewRenderer::new(vec![TemplateRoot::app(&dir)]),
            shared: serde_json::json!({ "csrf_token": "tok" }),
            reactive_secret_key: None,
            fragment: None,
            turbo_frame: turbo_frame.map(str::to_string),
            blocks: None,
            refresh: false,
            sensitive: false,
            show_errors: true,
            import_map: None,
            stream_page: None,
            url: "/page".to_string(),
            is_turbo_stream: false,
            headers: HeaderMap::new(),
        }
    }

    async fn body(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    fn props() -> Value {
        serde_json::json!({ "title": "Posts" })
    }

    #[tokio::test]
    async fn plain_request_gets_the_page_with_vary() {
        let response = view(None).render("page", props());
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[VARY], "Turbo-Frame");
        assert!(
            response.headers()[CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        let html = body(response).await;
        assert!(html.starts_with("<html>") && html.contains("<h1>Posts</h1>"));
    }

    #[tokio::test]
    async fn frame_request_gets_the_block_and_keeps_the_status() {
        let response =
            view(Some("results")).render_status(StatusCode::UNPROCESSABLE_ENTITY, "page", props());
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(response.headers()[VARY], "Turbo-Frame");
        assert_eq!(
            body(response).await,
            r#"<turbo-frame id="results">tok</turbo-frame>"#
        );
    }

    #[tokio::test]
    async fn explicit_fragment_wins_over_the_frame_header() {
        let v = view(Some("results"));
        assert_eq!(v.turbo_frame(), Some("results"));
        let response = v.fragment("note").render("page", props());
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[VARY], "Turbo-Frame");
        assert_eq!(body(response).await, "<p>note</p>");
        assert_eq!(
            v.fragment("note").render_fragment("page", props()),
            "<p>note</p>"
        );
        assert_eq!(view(None).turbo_frame(), None);
    }

    #[tokio::test]
    async fn a_sensitive_request_tells_the_template_whatever_the_handler_passes() {
        let normal = view(None);
        let sensitive = View {
            sensitive: true,
            ..view(None)
        };
        let render = |v: &View, props: Value| v.render_fragment("flag", props);
        assert_eq!(render(&normal, props()), "normal");
        assert_eq!(render(&sensitive, props()), "sensitive");
        assert_eq!(
            render(&sensitive, serde_json::json!({ "sensitive": false })),
            "sensitive"
        );
        assert_eq!(body(sensitive.render("flag", props())).await, "sensitive");
    }

    #[tokio::test]
    async fn explicit_fragment_outside_the_page_is_a_template_error() {
        let v = view(None);
        let response = v.fragment("hidden").render("page", props());
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.headers()[VARY], "Turbo-Frame");
        let html = body(response).await;
        assert!(html.contains("not part of the rendered page"), "{html}");
        assert!(!html.contains("<p>hidden</p>"));
        assert_eq!(v.fragment("hidden").render_fragment("page", props()), "");
        assert_eq!(v.fragment("missing").render_fragment("page", props()), "");
    }

    #[tokio::test]
    async fn outside_development_a_failed_render_is_a_plain_500() {
        let v = View {
            show_errors: false,
            ..view(None)
        };
        let response = v.render("outer", props());
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let html = body(response).await;
        assert!(html.contains("Internal server error"), "{html}");
        assert!(!html.contains("is not a duration"), "{html}");
        assert!(!html.contains("outer"), "{html}");
        let html = body(v.fragment("hidden").render("page", props())).await;
        assert!(!html.contains("not part of the rendered page"), "{html}");
    }

    #[tokio::test]
    async fn an_error_inside_an_include_shows_its_reason() {
        let v = view(None);
        let response = v.render("outer", props());
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let html = body(response).await;
        assert!(html.contains("could not render include"), "{html}");
        assert!(html.contains("caused by: "), "{html}");
        assert!(html.contains("is not a duration"), "{html}");
        assert_eq!(v.render_fragment("outer", props()), "");
    }

    #[tokio::test]
    async fn the_template_sees_the_frame_that_asked() {
        assert_eq!(view(None).render_fragment("frame_name", props()), "none");
        assert_eq!(
            view(Some("results")).render_fragment("frame_name", props()),
            "results"
        );
    }
    fn headers_of(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            RWFW_BLOCK,
            HeaderValue::from_bytes(value.as_bytes()).unwrap(),
        );
        headers
    }

    fn asked(value: &str) -> Option<Vec<String>> {
        asked_blocks(&headers_of(value))
    }

    #[test]
    fn asked_blocks_are_valid_block_names_without_repeats() {
        let names = |list: &[&str]| Some(list.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(asked("items"), names(&["items"]));
        assert_eq!(asked("items tally"), names(&["items", "tally"]));
        assert_eq!(asked("  _a1   B2 "), names(&["_a1", "B2"]));
        // A name asked twice is asked once, in the order it first came.
        assert_eq!(asked("items tally items"), names(&["items", "tally"]));
        // Any bad name drops the whole header.
        assert_eq!(asked("items 1bad"), None);
        assert_eq!(asked("items a-b"), None);
        assert_eq!(asked("items a.b"), None);
        assert_eq!(asked("items \u{e9}"), None);
        // At most 8, once the repeats are gone.
        assert_eq!(asked("a b c d e f g h").map(|n| n.len()), Some(8));
        assert_eq!(asked("a b c d e f g h i"), None);
        assert_eq!(asked("a b c d e f g h h h").map(|n| n.len()), Some(8));
        // Empty, blank, or no header.
        assert_eq!(asked(""), None);
        assert_eq!(asked("   "), None);
        assert_eq!(asked_blocks(&HeaderMap::new()), None);
        // A value that is not text.
        let mut headers = HeaderMap::new();
        headers.insert(RWFW_BLOCK, HeaderValue::from_bytes(b"items\xff").unwrap());
        assert_eq!(asked_blocks(&headers), None);
    }

    fn asking(names: &[&str]) -> View {
        View {
            blocks: Some(names.iter().map(|n| n.to_string()).collect()),
            refresh: true,
            ..view(None)
        }
    }

    fn vary(response: &Response) -> Vec<String> {
        response
            .headers()
            .get_all(VARY)
            .iter()
            .map(|value| value.to_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn a_refresh_for_blocks_gets_each_in_a_template() {
        let response = asking(&["items", "tally"]).render("live", props());
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[RWFW_BLOCK], "items tally");
        assert_eq!(
            body(response).await,
            "<template data-rwfw-block=\"items\"><div id=\"items\">I</div></template>\n\
             <template data-rwfw-block=\"tally\"><div id=\"tally\">T</div></template>\n"
        );
    }

    #[tokio::test]
    async fn a_block_that_does_not_qualify_answers_the_page_without_the_header() {
        // `note` is not an element with its id.
        let response = asking(&["items", "note"]).render("live", props());
        assert_eq!(response.headers().get(RWFW_BLOCK), None);
        let html = body(response).await;
        assert!(
            html.starts_with("<html>") && html.contains("<h1>Posts</h1>"),
            "{html}"
        );
        assert!(!html.contains("data-rwfw-block"), "{html}");
    }

    #[tokio::test]
    async fn blocks_answer_only_a_200() {
        let response =
            asking(&["items"]).render_status(StatusCode::UNPROCESSABLE_ENTITY, "live", props());
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(response.headers().get(RWFW_BLOCK), None);
        let html = body(response).await;
        assert!(
            html.starts_with("<html>") && html.contains("<h1>Posts</h1>"),
            "{html}"
        );
        assert!(!html.contains("data-rwfw-block"), "{html}");
    }

    #[tokio::test]
    async fn an_explicit_fragment_ignores_the_blocks() {
        let v = asking(&["items"]);
        let response = v.fragment("note").render("live", props());
        assert_eq!(response.headers().get(RWFW_BLOCK), None);
        assert_eq!(body(response).await, "<p>note</p>");
    }

    #[tokio::test]
    async fn a_turbo_frame_goes_before_the_blocks() {
        let v = View {
            blocks: Some(vec!["items".to_string()]),
            refresh: true,
            ..view(Some("results"))
        };
        let response = v.render("page", props());
        assert_eq!(response.headers().get(RWFW_BLOCK), None);
        assert_eq!(
            body(response).await,
            r#"<turbo-frame id="results">tok</turbo-frame>"#
        );
    }

    #[tokio::test]
    async fn every_answer_varies_on_the_frame_and_the_blocks() {
        let both = vec!["Turbo-Frame".to_string(), "X-Rwfw-Block".to_string()];
        assert_eq!(vary(&view(None).render("page", props())), both);
        assert_eq!(vary(&asking(&["items"]).render("live", props())), both);
        assert_eq!(vary(&asking(&["note"]).render("live", props())), both);
        assert_eq!(vary(&view(Some("results")).render("page", props())), both);
        let failed = view(None).render("missing", props());
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(vary(&failed), both);
    }

    #[tokio::test]
    async fn a_refresh_is_never_stored_by_a_cache() {
        let cache = |response: &Response| {
            response
                .headers()
                .get(axum::http::header::CACHE_CONTROL)
                .map(|value| value.to_str().unwrap().to_string())
        };
        let private = Some("private, no-store".to_string());
        // A refresh with no blocks: the page.
        let refresh = View {
            refresh: true,
            ..view(None)
        };
        assert_eq!(cache(&refresh.render("page", props())), private);
        // A refresh for blocks, whether they come or the page does.
        assert_eq!(cache(&asking(&["items"]).render("live", props())), private);
        assert_eq!(cache(&asking(&["note"]).render("live", props())), private);
        // The header of the blocks alone is enough.
        let alone = View {
            blocks: Some(vec!["items".to_string()]),
            ..view(None)
        };
        assert_eq!(cache(&alone.render("live", props())), private);
        // Neither: as it was.
        assert_eq!(cache(&view(None).render("page", props())), None);
        assert_eq!(cache(&view(Some("results")).render("page", props())), None);
    }
}
