//! Absolute URLs: `absolute_url(path)`, and `route()` and `asset()` in a mail, where a relative
//! link does not work. A mail's render puts its base in the hidden variable `__rwfw_base_url`.

use std::sync::{Arc, RwLock};

use minijinja::{Error, ErrorKind, State, Value};

/// The hidden variable with the base of a mail's URLs.
pub(crate) const BASE_URL: &str = "__rwfw_base_url";

/// `url` as a base: `http://` or `https://`, a host, an optional path, no query and nothing that
/// breaks an attribute, without the trailing slash.
pub(crate) fn base(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split('/').next().unwrap_or_default();
    let clean = url.len() <= 2048
        && !host.is_empty()
        && !url.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '"' | '\'' | '<' | '>' | '\\' | '`' | '&' | '?' | '#')
        });
    clean.then(|| url.to_string())
}

/// The base a mail's render set, if it is one.
pub(crate) fn mail_base(state: &State) -> Option<String> {
    let value = state.lookup(BASE_URL)?;
    base(value.as_str()?)
}

/// `path` under `base`: a path with or without its `/`; a full URL stays as it is.
pub(crate) fn join(base: &str, path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        path.to_string()
    } else if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

/// `absolute_url('/orders/1')`: the base of the mail, or the app's `app.url` in a page.
pub(crate) fn absolute_url_function(
    app_url: Arc<RwLock<Option<String>>>,
) -> impl Fn(&State, String) -> Result<Value, Error> + Send + Sync + 'static {
    move |state: &State, path: String| {
        let base = mail_base(state).or_else(|| {
            app_url
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref()
                .and_then(base)
        });
        let Some(base) = base else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "absolute_url() needs the app's URL: set app.url",
            ));
        };
        Ok(Value::from(join(&base, path.trim())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_is_an_http_url_without_the_trailing_slash() {
        assert_eq!(
            base("https://app.example.com/").as_deref(),
            Some("https://app.example.com")
        );
        assert_eq!(
            base(" http://localhost:3000 ").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            base("https://a.example.com/x/").as_deref(),
            Some("https://a.example.com/x")
        );
        assert_eq!(base("javascript:alert(1)"), None);
        assert_eq!(base("https://"), None);
        assert_eq!(base("https://a.example.com/\"onload"), None);
    }

    #[test]
    fn joins_a_path() {
        assert_eq!(
            join("https://a.example.com", "/orders/1"),
            "https://a.example.com/orders/1"
        );
        assert_eq!(
            join("https://a.example.com", "orders"),
            "https://a.example.com/orders"
        );
        assert_eq!(
            join("https://a.example.com", "https://b.example.com/x"),
            "https://b.example.com/x"
        );
    }
}
