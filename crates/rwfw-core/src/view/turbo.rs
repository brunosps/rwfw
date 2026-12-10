//! Turbo Stream fragment builder (Hotwire). A `TurboStream` serializes to a
//! `<turbo-stream>` element and sets the `text/vnd.turbo-stream.html` content
//! type, for use in form responses and SSE/real-time broadcasts.

use axum::response::{Html, IntoResponse, Response};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurboAction {
    Append,
    Prepend,
    Replace,
    Update,
    Remove,
    Before,
    After,
}

impl TurboAction {
    pub fn as_str(self) -> &'static str {
        match self {
            TurboAction::Append => "append",
            TurboAction::Prepend => "prepend",
            TurboAction::Replace => "replace",
            TurboAction::Update => "update",
            TurboAction::Remove => "remove",
            TurboAction::Before => "before",
            TurboAction::After => "after",
        }
    }
}

pub const TURBO_STREAM_CONTENT_TYPE: &str = "text/vnd.turbo-stream.html; charset=utf-8";

#[derive(Clone, Debug)]
pub struct TurboStream {
    action: TurboAction,
    target: String,
    html: String,
    method: Option<String>,
}

impl TurboStream {
    pub fn new(action: TurboAction, target: impl Into<String>, html: impl Into<String>) -> Self {
        Self {
            action,
            target: target.into(),
            html: html.into(),
            method: None,
        }
    }

    pub fn method(mut self, method: impl Into<String>) -> Self {
        self.method = Some(method.into());
        self
    }

    /// The `<turbo-stream>` element. The target and the method are escaped; the HTML goes in
    /// as it is.
    pub fn render(&self) -> String {
        let target = escape_attr(&self.target);
        if self.action == TurboAction::Remove {
            format!(r#"<turbo-stream action="remove" target="{target}"></turbo-stream>"#)
        } else {
            let method = self
                .method
                .as_deref()
                .map(|method| format!(r#" method="{}""#, escape_attr(method)))
                .unwrap_or_default();
            format!(
                r#"<turbo-stream action="{}" target="{target}"{method}><template>{}</template></turbo-stream>"#,
                self.action.as_str(),
                self.html
            )
        }
    }
}

/// `<turbo-stream action="refresh">`: Turbo reloads the page, by morph when the page asks for it
/// (`<meta name="turbo-refresh-method" content="morph">`). What an SSE stream sends on a gap of
/// the bus or on a reconnection (`docs/BUS.md`).
pub fn refresh() -> String {
    r#"<turbo-stream action="refresh"></turbo-stream>"#.to_string()
}

/// A value for an attribute between double quotes.
fn escape_attr(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            c => escaped.push(c),
        }
    }
    escaped
}

impl IntoResponse for TurboStream {
    fn into_response(self) -> Response {
        let mut response = Html(self.render()).into_response();
        response.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            TURBO_STREAM_CONTENT_TYPE.parse().unwrap(),
        );
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_append_stream() {
        let stream = TurboStream::new(TurboAction::Append, "posts", "<li>x</li>");
        assert_eq!(
            stream.render(),
            r#"<turbo-stream action="append" target="posts"><template><li>x</li></template></turbo-stream>"#
        );
    }

    #[test]
    fn renders_remove_without_template() {
        let stream = TurboStream::new(TurboAction::Remove, "post_1", "");
        assert_eq!(
            stream.render(),
            r#"<turbo-stream action="remove" target="post_1"></turbo-stream>"#
        );
    }

    #[test]
    fn the_attributes_are_escaped() {
        let stream =
            TurboStream::new(TurboAction::Update, r#"a"><script>"#, "<b>ok</b>").method("m'&");
        assert_eq!(
            stream.render(),
            r#"<turbo-stream action="update" target="a&quot;&gt;&lt;script&gt;" method="m&#39;&amp;"><template><b>ok</b></template></turbo-stream>"#
        );
        let remove = TurboStream::new(TurboAction::Remove, "x\"y", "");
        assert_eq!(
            remove.render(),
            r#"<turbo-stream action="remove" target="x&quot;y"></turbo-stream>"#
        );
    }

    #[test]
    fn refresh_is_a_bare_stream() {
        assert_eq!(
            refresh(),
            r#"<turbo-stream action="refresh"></turbo-stream>"#
        );
    }

    #[test]
    fn renders_replace_with_morph_method() {
        let stream =
            TurboStream::new(TurboAction::Replace, "counter", "<div></div>").method("morph");
        assert_eq!(
            stream.render(),
            r#"<turbo-stream action="replace" target="counter" method="morph"><template><div></div></template></turbo-stream>"#
        );
    }
}
