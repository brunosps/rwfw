//! The response to a test request, with its asserts. Each assert takes and returns the
//! response, to chain, and a failure names the line of the test.

use std::collections::HashMap;
use std::future::Future;
use std::panic::Location;

use axum::body::Bytes;
use axum::http::header::{CONTENT_TYPE, LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, Method, StatusCode};
use scraper::{ElementRef, Html, Selector};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::TestApp;
use super::request::HOST_NAME;
use crate::flash::{Carried, FLASH_COOKIE};

/// How much of the body a failure message shows.
const BODY_EXCERPT: usize = 2_000;

/// The response to a [`TestRequest`](super::TestRequest), read whole.
pub struct TestResponse {
    app: TestApp,
    method: Method,
    path: String,
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    /// What the response left for the next page (flash, `errors`, `old`), read without
    /// taking it.
    carried: Option<Carried>,
    /// What the request asked of the database: `None` for what is not traced (a static file).
    measured: Option<crate::trace::Measured>,
}

impl std::fmt::Debug for TestResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

impl TestResponse {
    pub(crate) async fn new(
        app: TestApp,
        method: Method,
        path: String,
        status: StatusCode,
        headers: HeaderMap,
        body: Bytes,
        measured: Option<crate::trace::Measured>,
    ) -> Self {
        let token = headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .filter_map(|cookie| cookie.split(';').next()?.split_once('='))
            .find(|(name, value)| name.trim() == FLASH_COOKIE && !value.trim().is_empty())
            .map(|(_, value)| value.trim().to_string());
        let carried = match token {
            Some(token) => app
                .clock()
                .scope(crate::flash::peek(app.db(), &token))
                .await
                .unwrap_or_else(|error| {
                    panic!("{method} {path}: reading the flash row it left: {error:#}")
                }),
            None => None,
        };
        Self {
            app,
            method,
            path,
            status,
            headers,
            body,
            carried,
            measured,
        }
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// A header as text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    pub fn bytes(&self) -> &Bytes {
        &self.body
    }

    /// The body as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body as JSON.
    #[track_caller]
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "{}: the body is not the JSON expected: {error}\n{}",
                Location::caller(),
                self.describe()
            )
        })
    }

    /// The body as a JSON value.
    #[track_caller]
    pub fn json_value(&self) -> Value {
        self.json()
    }

    /// What the response left for the next page: flash, `errors` and `old`.
    pub fn carried(&self) -> Option<&Carried> {
        self.carried.as_ref()
    }

    // --- status -------------------------------------------------------------------------

    #[track_caller]
    pub fn assert_status(self, expected: u16) -> Self {
        if self.status.as_u16() != expected {
            self.fail(format!("expected status {expected}"));
        }
        self
    }

    #[track_caller]
    pub fn assert_ok(self) -> Self {
        self.assert_status(200)
    }

    #[track_caller]
    pub fn assert_no_content(self) -> Self {
        self.assert_status(204)
    }

    #[track_caller]
    pub fn assert_forbidden(self) -> Self {
        self.assert_status(403)
    }

    #[track_caller]
    pub fn assert_not_found(self) -> Self {
        self.assert_status(404)
    }

    #[track_caller]
    pub fn assert_unprocessable(self) -> Self {
        self.assert_status(422)
    }

    // --- redirect -----------------------------------------------------------------------

    /// A redirect (3xx) to `path`. The `Location` may be the path or the full URL on the test
    /// host.
    #[track_caller]
    pub fn assert_redirect(self, path: &str) -> Self {
        if !self.status.is_redirection() {
            self.fail(format!("expected a redirect to {path}"));
        }
        match self.location_path() {
            Some(location) if location == path => {}
            _ => self.fail(format!("expected a redirect to {path}")),
        }
        self
    }

    /// GET the `Location` of this redirect, with the jar.
    #[track_caller]
    pub fn follow(self) -> impl Future<Output = TestResponse> {
        let caller = Location::caller();
        async move {
            if !self.status.is_redirection() {
                self.fail_at(caller, "follow: not a redirect".into());
            }
            let Some(path) = self.location_path() else {
                self.fail_at(
                    caller,
                    "follow: the Location is not on the test host".into(),
                );
            };
            self.app.get(&path).await
        }
    }

    /// The `Location` as a path, when it is on the test host.
    fn location_path(&self) -> Option<String> {
        path_on_test_host(self.header(LOCATION.as_str())?)
    }

    // --- the database ------------------------------------------------------------------

    /// How many statements the request sent to the database, the framework's own included (the
    /// session, the permissions, the tenant). `BEGIN` and `COMMIT` are not among them, nor what a
    /// task the app spawned ran, nor what a body sent after the answer began (`docs/TRACING.md`).
    #[track_caller]
    pub fn queries(&self) -> u32 {
        self.record().total().0
    }

    /// The request sent at most `max` statements to the database. The failure lists them.
    ///
    /// ```ignore
    /// app.get("/orders").await.assert_ok().assert_queries_at_most(6);
    /// ```
    #[track_caller]
    pub fn assert_queries_at_most(self, max: u32) -> Self {
        let count = self.queries();
        assert!(
            count <= max,
            "{} {}: {count} queries, more than {max}:\n{}",
            self.method,
            self.path,
            self.statements()
        );
        self
    }

    /// No statement ran 5 times or more in the request, whatever its values: what a query inside
    /// a loop over a list does.
    #[track_caller]
    pub fn assert_no_repeated_queries(self) -> Self {
        let most = self
            .record()
            .groups()
            .first()
            .map_or(0, |group| group.count);
        assert!(
            most < crate::trace::REPEATED,
            "{} {}: the same statement ran {most} times; one query with a join or an IN (..) does \
             it once:\n{}",
            self.method,
            self.path,
            self.statements()
        );
        self
    }

    #[track_caller]
    fn record(&self) -> &crate::trace::Record {
        match &self.measured {
            Some(crate::trace::Measured(record)) => record,
            None => panic!(
                "{} {}: the static files, /health and the live reload are not measured",
                self.method, self.path
            ),
        }
    }

    /// The statements of the request, the most run first, one to a line.
    fn statements(&self) -> String {
        self.record()
            .groups()
            .iter()
            .map(|group| {
                format!(
                    "  {:>4}x {:>8.1} ms  {}",
                    group.count,
                    group.elapsed.as_secs_f64() * 1000.0,
                    crate::trace::one_line(&group.sql)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    // --- body ---------------------------------------------------------------------------

    #[track_caller]
    pub fn assert_header(self, name: &str, expected: &str) -> Self {
        if self.header(name) != Some(expected) {
            self.fail(format!("expected the header {name}: {expected}"));
        }
        self
    }

    /// The raw body has `needle`.
    #[track_caller]
    pub fn assert_see(self, needle: &str) -> Self {
        if !self.text().contains(needle) {
            self.fail(format!("expected the body to have {needle:?}"));
        }
        self
    }

    /// The raw body does not have `needle`.
    #[track_caller]
    pub fn assert_dont_see(self, needle: &str) -> Self {
        if self.text().contains(needle) {
            self.fail(format!("expected the body not to have {needle:?}"));
        }
        self
    }

    /// The text of the page has `needle`: no tags, entities decoded, whitespace collapsed.
    #[track_caller]
    pub fn assert_see_text(self, needle: &str) -> Self {
        if !self.page_text().contains(&collapse(needle)) {
            self.fail(format!("expected the text of the page to have {needle:?}"));
        }
        self
    }

    /// The text of the page does not have `needle`.
    #[track_caller]
    pub fn assert_dont_see_text(self, needle: &str) -> Self {
        if self.page_text().contains(&collapse(needle)) {
            self.fail(format!(
                "expected the text of the page not to have {needle:?}"
            ));
        }
        self
    }

    /// The raw body has every needle, in this order.
    #[track_caller]
    pub fn assert_see_in_order(self, needles: &[&str]) -> Self {
        let text = self.text();
        let mut from = 0;
        for needle in needles {
            match text[from..].find(needle) {
                Some(at) => from += at + needle.len(),
                None => self.fail(format!(
                    "expected {needles:?} in this order; {needle:?} is missing after the ones \
                     before it"
                )),
            }
        }
        self
    }

    fn page_text(&self) -> String {
        let document = Html::parse_document(&self.text());
        collapse(&visible_text(document.root_element()))
    }

    // --- CSS selectors ------------------------------------------------------------------

    /// The elements `css` selects, in document order.
    #[track_caller]
    pub fn select(&self, css: &str) -> Vec<Node> {
        let selector = parse_selector(css);
        let document = Html::parse_document(&self.text());
        document.select(&selector).map(Node::from_element).collect()
    }

    /// At least one element matches `css`.
    #[track_caller]
    pub fn assert_select(self, css: &str) -> Self {
        if self.select(css).is_empty() {
            self.fail(format!("expected an element matching {css:?}; found none"));
        }
        self
    }

    /// No element matches `css`.
    #[track_caller]
    pub fn assert_dont_select(self, css: &str) -> Self {
        let found = self.select(css).len();
        if found > 0 {
            self.fail(format!(
                "expected no element matching {css:?}; found {found}"
            ));
        }
        self
    }

    /// Exactly `expected` elements match `css`.
    #[track_caller]
    pub fn assert_select_count(self, css: &str, expected: usize) -> Self {
        let found = self.select(css).len();
        if found != expected {
            self.fail(format!(
                "expected {expected} element(s) matching {css:?}; found {found}"
            ));
        }
        self
    }

    /// An element matching `css` has `needle` in its text.
    #[track_caller]
    pub fn assert_select_text(self, css: &str, needle: &str) -> Self {
        let nodes = self.select(css);
        let needle_text = collapse(needle);
        if !nodes.iter().any(|node| node.text().contains(&needle_text)) {
            let texts: Vec<String> = nodes.iter().map(|node| node.text().to_string()).collect();
            self.fail(format!(
                "expected an element matching {css:?} with the text {needle:?}; found {} \
                 element(s) with {texts:?}",
                nodes.len()
            ));
        }
        self
    }

    // --- turbo-stream -------------------------------------------------------------------

    /// A turbo-stream response with `<turbo-stream action="…" target="…">`.
    #[track_caller]
    pub fn assert_turbo_stream(self, action: &str, target: &str) -> Self {
        self.turbo_stream(action, target);
        self
    }

    /// The `<template>` of the stream `action` on `target`, to look inside with
    /// [`Node::select`].
    #[track_caller]
    pub fn turbo_stream(&self, action: &str, target: &str) -> Node {
        let content_type = self.header(CONTENT_TYPE.as_str()).unwrap_or_default();
        if !content_type.starts_with("text/vnd.turbo-stream.html") {
            self.fail(format!(
                "expected a turbo-stream response (text/vnd.turbo-stream.html), got {content_type:?}"
            ));
        }
        let css = format!(
            "turbo-stream[action=\"{}\"][target=\"{}\"]",
            css_string(action),
            css_string(target)
        );
        let Some(stream) = self.select(&css).into_iter().next() else {
            let found: Vec<String> = self
                .select("turbo-stream")
                .iter()
                .map(|node| {
                    format!(
                        "{} {}",
                        node.attr("action").unwrap_or("?"),
                        node.attr("target").unwrap_or("?")
                    )
                })
                .collect();
            self.fail(format!(
                "expected <turbo-stream action={action:?} target={target:?}>; found {found:?}"
            ));
        };
        stream
            .select("template")
            .into_iter()
            .next()
            .unwrap_or(stream)
    }

    // --- blocks (R24) -------------------------------------------------------------------

    /// The HTML of the block `name` in the answer to a [`TestRequest::blocks`] request: what the
    /// `<template data-rwfw-block="name">` holds. Panics when the answer is the whole page (no
    /// `X-Rwfw-Block` header) or does not have that block.
    ///
    /// [`TestRequest::blocks`]: super::request::TestRequest::blocks
    #[track_caller]
    pub fn block(&self, name: &str) -> String {
        let Some(names) = self.header("x-rwfw-block") else {
            self.fail(format!(
                "expected the block {name:?}, but the answer is the whole page (no X-Rwfw-Block header)"
            ));
        };
        let body = self.text();
        let open = format!("<template data-rwfw-block=\"{name}\">");
        let Some(start) = body.find(&open).map(|at| at + open.len()) else {
            self.fail(format!(
                "expected the block {name:?}; the answer has the blocks {names:?}"
            ));
        };
        // A block can hold a `<template>`: the segment ends where the next block starts, and its
        // block ends at the last `</template>` before that.
        let segment = &body[start..];
        let segment = segment
            .find("<template data-rwfw-block=")
            .map_or(segment, |next| &segment[..next]);
        let Some(end) = segment.rfind("</template>") else {
            self.fail(format!("the block {name:?} is not closed by a </template>"));
        };
        segment[..end].to_string()
    }

    /// The answer is the whole page: no `X-Rwfw-Block` header and no `<template
    /// data-rwfw-block` in the body.
    #[track_caller]
    pub fn assert_full_page(&self) -> &Self {
        if let Some(names) = self.header("x-rwfw-block") {
            self.fail(format!(
                "expected the whole page, got the blocks {names:?} (X-Rwfw-Block)"
            ));
        }
        if self.text().contains("<template data-rwfw-block") {
            self.fail(
                "expected the whole page, but the body has a <template data-rwfw-block>"
                    .to_string(),
            );
        }
        self
    }

    // --- errors and flash (R12) ---------------------------------------------------------

    /// The form failed on `fields` (and maybe others): in the `errors` a redirect back left,
    /// or in the `errors` of a 422 JSON.
    #[track_caller]
    pub fn assert_errors(self, fields: &[&str]) -> Self {
        let errors = self.errors();
        let missing: Vec<&str> = fields
            .iter()
            .copied()
            .filter(|field| !errors.contains_key(*field))
            .collect();
        if !missing.is_empty() {
            self.fail(format!(
                "expected errors on {missing:?}; the errors are {errors:?}"
            ));
        }
        self
    }

    /// The form had no error.
    #[track_caller]
    pub fn assert_no_errors(self) -> Self {
        let errors = self.errors();
        if !errors.is_empty() {
            self.fail(format!("expected no errors; got {errors:?}"));
        }
        self
    }

    /// The response left the flash `kind` (`success`, `error` or `info`) with `message`.
    #[track_caller]
    pub fn assert_flash(self, kind: &str, message: &str) -> Self {
        let flash = self
            .carried
            .as_ref()
            .and_then(|carried| carried.flash.as_ref());
        let found = flash.and_then(|flash| match kind {
            "success" => flash.success.as_deref(),
            "error" => flash.error.as_deref(),
            "info" => flash.info.as_deref(),
            other => self.fail(format!(
                "assert_flash: the kind is success, error or info, not {other:?}"
            )),
        });
        if found != Some(message) {
            self.fail(format!(
                "expected the flash {kind}: {message:?}; the response left {flash:?}"
            ));
        }
        self
    }

    fn errors(&self) -> HashMap<String, Vec<String>> {
        if let Some(carried) = &self.carried {
            return carried.errors.clone();
        }
        let is_json = self
            .header(CONTENT_TYPE.as_str())
            .is_some_and(|value| value.starts_with("application/json"));
        if is_json
            && let Ok(body) = serde_json::from_slice::<Value>(&self.body)
            && let Some(errors) = body.get("errors")
        {
            return serde_json::from_value(errors.clone()).unwrap_or_default();
        }
        HashMap::new()
    }

    // --- JSON ---------------------------------------------------------------------------

    /// The value at a JSON pointer (`/errors/title/0`) equals `expected`.
    #[track_caller]
    pub fn assert_json(self, pointer: &str, expected: impl serde::Serialize) -> Self {
        let expected = serde_json::to_value(expected).expect("the expected value is JSON");
        let body: Value = serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| self.fail(format!("the body is not JSON: {error}")));
        match body.pointer(pointer) {
            Some(found) if *found == expected => {}
            found => self.fail(format!(
                "expected {expected} at {pointer}; found {}",
                found.map_or("nothing".to_string(), Value::to_string)
            )),
        }
        self
    }

    // --- failure ------------------------------------------------------------------------

    #[track_caller]
    fn fail(&self, message: String) -> ! {
        self.fail_at(Location::caller(), message)
    }

    fn fail_at(&self, caller: &Location<'_>, message: String) -> ! {
        panic!("{caller}: {message}\n{}", self.describe())
    }

    /// Status, `Location`, `Content-Type` and the start of the body.
    fn describe(&self) -> String {
        let mut text = format!("{} {} -> {}", self.method, self.path, self.status);
        for name in [LOCATION, CONTENT_TYPE] {
            if let Some(value) = self.header(name.as_str()) {
                text.push_str(&format!("\n{name}: {value}"));
            }
        }
        let body = self.text();
        if !body.is_empty() {
            let excerpt: String = body.chars().take(BODY_EXCERPT).collect();
            text.push_str("\n\n");
            text.push_str(&excerpt);
            if excerpt.len() < body.len() {
                text.push_str("\n…");
            }
        }
        text
    }
}

/// An element a selector found, detached from the page.
#[derive(Debug, Clone)]
pub struct Node {
    name: String,
    html: String,
    inner_html: String,
    text: String,
    attrs: Vec<(String, String)>,
}

impl Node {
    fn from_element(element: ElementRef<'_>) -> Self {
        Self {
            name: element.value().name().to_string(),
            html: element.html(),
            inner_html: element.inner_html(),
            text: collapse(&visible_text(element)),
            attrs: element
                .value()
                .attrs()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        }
    }

    /// The tag name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The element with its tags.
    pub fn html(&self) -> &str {
        &self.html
    }

    /// What is inside the element.
    pub fn inner_html(&self) -> &str {
        &self.inner_html
    }

    /// The text, entities decoded and whitespace collapsed; no `<script>` or `<style>`.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(attr, _)| attr == name)
            .map(|(_, value)| value.as_str())
    }

    /// The elements `css` selects inside this one.
    #[track_caller]
    pub fn select(&self, css: &str) -> Vec<Node> {
        let selector = parse_selector(css);
        let fragment = Html::parse_fragment(&self.inner_html);
        fragment.select(&selector).map(Node::from_element).collect()
    }
}

#[track_caller]
fn parse_selector(css: &str) -> Selector {
    Selector::parse(css).unwrap_or_else(|error| panic!("bad CSS selector {css:?}: {error}"))
}

/// The text under `element`, without `<script>` and `<style>`.
fn visible_text(element: ElementRef<'_>) -> String {
    let mut text = String::new();
    for node in element.descendants() {
        let Some(piece) = node.value().as_text() else {
            continue;
        };
        let hidden = node.ancestors().any(|ancestor| {
            ancestor
                .value()
                .as_element()
                .is_some_and(|element| matches!(element.name(), "script" | "style"))
        });
        if !hidden {
            text.push_str(piece);
            text.push(' ');
        }
    }
    text
}

/// Runs of whitespace as one space, trimmed.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A value for a quoted CSS attribute selector.
fn css_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// `location` as a path, when it names the test host: a path, or an `http(s)://` URL on
/// that host without a port.
fn path_on_test_host(location: &str) -> Option<String> {
    if location.starts_with('/') && !location.starts_with("//") {
        return Some(location.to_string());
    }
    for scheme in ["http://", "https://"] {
        let Some(rest) = location
            .strip_prefix(scheme)
            .and_then(|rest| rest.strip_prefix(HOST_NAME))
        else {
            continue;
        };
        return match rest.chars().next() {
            None => Some("/".into()),
            Some('/') => Some(rest.into()),
            Some('?') => Some(format!("/{rest}")),
            Some(_) => None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_is_a_path_or_a_url_on_the_test_host() {
        let path = |location: &str| path_on_test_host(location);
        assert_eq!(path("/posts?page=2").as_deref(), Some("/posts?page=2"));
        assert_eq!(path("http://localhost/posts").as_deref(), Some("/posts"));
        assert_eq!(path("https://localhost").as_deref(), Some("/"));
        assert_eq!(path("http://localhost?a=1").as_deref(), Some("/?a=1"));
        assert_eq!(path("//evil.test/posts"), None);
        assert_eq!(path("http://localhost.evil.test/posts"), None);
        assert_eq!(path("http://localhost:3000/posts"), None);
        assert_eq!(path("https://example.com/posts"), None);
    }

    #[test]
    fn visible_text_skips_scripts_and_collapses() {
        let document = Html::parse_document(
            "<html><head><style>p{}</style><script>var a = 1;</script></head>\
             <body><h1>Hello &amp;   welcome</h1>\n<p>to <b>rwfw</b></p></body></html>",
        );
        assert_eq!(
            collapse(&visible_text(document.root_element())),
            "Hello & welcome to rwfw"
        );
    }

    #[test]
    fn nodes_select_inside_themselves() {
        let document = Html::parse_document(
            "<turbo-stream action=\"append\" target=\"posts\"><template>\
             <li id=\"post-1\">First</li></template></turbo-stream>",
        );
        let selector = Selector::parse("turbo-stream[action=\"append\"] template").unwrap();
        let template = Node::from_element(document.select(&selector).next().unwrap());
        let items = template.select("li#post-1");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text(), "First");
        assert_eq!(items[0].attr("id"), Some("post-1"));
    }

    #[test]
    fn css_strings_escape_quotes() {
        assert_eq!(css_string(r#"a"b\c"#), r#"a\"b\\c"#);
    }
}
