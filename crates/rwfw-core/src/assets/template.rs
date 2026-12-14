//! `asset()` in templates.

use std::sync::Arc;

use minijinja::value::Value;
use minijinja::{AutoEscape, Error, ErrorKind, State};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use super::AssetStore;

/// What stays as written in a path segment: letters, digits and `-._~`.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn error(path: &str, problem: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorKind::InvalidOperation,
        format!("asset(\"{path}\"): {problem}"),
    )
}

/// What is wrong with how `path` is written, if anything. The path is the file's path under
/// `web/assets`, as in `app.css` or `brand/logo.svg`.
pub(super) fn path_problem(path: &str) -> Option<&'static str> {
    if path.is_empty() {
        Some("the path is empty; write the file's path under web/assets, as in \"app.css\"")
    } else if path.starts_with('/') {
        Some("write the path under web/assets, without the leading /")
    } else if path.contains('\\') {
        Some("separate folders with /")
    } else if path.contains(['?', '#']) {
        Some("write only the file's path; asset() adds the version")
    } else if path.contains(char::is_control) {
        Some("the path has a control character")
    } else if path
        .split('/')
        .any(|segment| matches!(segment, "" | "." | ".."))
    {
        Some("the path has an empty, . or .. segment")
    } else {
        None
    }
}

/// The URL path of the file at `path` under `web/assets`, each segment percent-encoded.
fn url_path(path: &str) -> String {
    let mut url = String::from("/assets");
    for segment in path.split('/') {
        url.push('/');
        url.extend(utf8_percent_encode(segment, SEGMENT));
    }
    url
}

/// `asset('app.css')`: `/assets/app.css?v=<version>`, the URL that serves the file with an
/// immutable cache.
///
/// - The version is the one `/assets/app.css` serves now: the disk overlay, the app web root or
///   the embed, in that order.
/// - A path written wrong, or one no layer has, is an error.
/// - Without a store (a renderer made outside `RwfwApp`), the URL has no version.
/// - In an HTML template the URL comes out marked safe: the percent-encoded path has nothing to
///   escape in an attribute.
pub(crate) fn asset_function(
    store: Option<Arc<AssetStore>>,
) -> impl Fn(&State, String) -> Result<Value, Error> + Send + Sync + 'static {
    move |state: &State, path: String| {
        if let Some(problem) = path_problem(&path) {
            return Err(error(&path, problem));
        }
        let mut url = url_path(&path);
        if let Some(store) = &store {
            let version = store
                .version(&path)
                .ok_or_else(|| error(&path, super::check::missing(store, &path)))?;
            url.push_str("?v=");
            url.push_str(&version);
        }
        if let Some(base) = crate::view::absolute::mail_base(state) {
            url = format!("{base}{url}");
        }
        Ok(if matches!(state.auto_escape(), AutoEscape::Html) {
            Value::from_safe_string(url)
        } else {
            Value::from(url)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{temp_web, write};
    use super::*;
    use minijinja::{Environment, context};

    fn env(store: Option<AssetStore>) -> Environment<'static> {
        let mut env = Environment::new();
        env.add_function("asset", asset_function(store.map(Arc::new)));
        env
    }

    fn render(env: &Environment<'static>, source: &str) -> Result<String, Error> {
        env.render_named_str("page.html.j2", source, context! {})
    }

    #[test]
    fn it_puts_the_version_in_the_url() {
        let web = temp_web();
        write(&web, "assets/app.css", "abc");
        let env = env(Some(AssetStore::new(None, Some(web), None)));
        assert_eq!(
            render(&env, "<link href=\"{{ asset('app.css') }}\">").unwrap(),
            "<link href=\"/assets/app.css?v=ba7816bf8f01cfea\">"
        );
    }

    #[test]
    fn folders_keep_their_slash_and_odd_characters_are_encoded() {
        let web = temp_web();
        write(&web, "assets/brand/my logo&co\".svg", "abc");
        let env = env(Some(AssetStore::new(None, Some(web), None)));
        assert_eq!(
            render(&env, "{{ asset('brand/my logo&co\".svg') }}").unwrap(),
            "/assets/brand/my%20logo%26co%22.svg?v=ba7816bf8f01cfea"
        );
    }

    #[test]
    fn a_missing_file_is_an_error_with_a_suggestion() {
        let web = temp_web();
        write(&web, "assets/app.css", "abc");
        let env = env(Some(AssetStore::new(None, Some(web), None)));
        let error = render(&env, "{{ asset('app.cs') }}").unwrap_err();
        assert!(
            error.to_string().contains(
                "asset(\"app.cs\"): no such file under web/assets; did you mean \"app.css\"?"
            ),
            "{error}"
        );
    }

    #[test]
    fn a_path_written_wrong_is_an_error() {
        let env = env(None);
        for (path, problem) in [
            ("/app.css", "without the leading /"),
            ("../secret", "the path has an empty, . or .. segment"),
            ("a//b.css", "the path has an empty, . or .. segment"),
            ("app.css?v=1", "asset() adds the version"),
            ("", "the path is empty"),
            ("a\\b.css", "separate folders with /"),
        ] {
            let error = render(&env, &format!("{{{{ asset({path:?}) }}}}")).unwrap_err();
            assert!(error.to_string().contains(problem), "{path}: {error}");
        }
    }

    #[test]
    fn without_a_store_the_url_has_no_version() {
        let env = env(None);
        assert_eq!(
            render(&env, "{{ asset('app.css') }}").unwrap(),
            "/assets/app.css"
        );
    }

    #[test]
    fn outside_html_it_is_a_plain_string() {
        let env = env(None);
        assert_eq!(
            env.render_named_str("x.txt", "{{ asset('a b.css') }}", context! {})
                .unwrap(),
            "/assets/a%20b.css"
        );
    }
}
