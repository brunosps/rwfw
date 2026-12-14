//! `route()` in templates.

use std::collections::BTreeMap;
use std::sync::Arc;

use minijinja::value::{Kwargs, Value, ValueKind};
use minijinja::{AutoEscape, Error, ErrorKind, State};

use super::{Pattern, RouteTable};

fn error(pattern: &str, problem: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorKind::InvalidOperation,
        format!("route(\"{pattern}\"): {problem}"),
    )
}

/// The text of a scalar value; `None` for a list, a map or anything else that has no place in a
/// URL.
fn scalar(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::String | ValueKind::Number | ValueKind::Bool => Some(
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string),
        ),
        _ => None,
    }
}

/// `route('/blog/posts/{id}', id=post.id)`: the URL of a route in the table.
///
/// - The keyword named after a parameter fills it; the other keywords become the query string,
///   sorted by name. In the query, an undefined or `none` value is left out.
/// - A parameter that is missing, undefined, `none` or empty is an error, and so is a path the
///   table does not have. Without a table (a renderer made outside `RwfwApp`), the path is only
///   parsed.
/// - In an HTML template the URL comes out marked safe, with `&` written `&amp;`: every other
///   character it can hold is already safe in an attribute.
pub(crate) fn route_function(
    table: Option<Arc<RouteTable>>,
) -> impl Fn(&State, String, Kwargs) -> Result<Value, Error> + Send + Sync + 'static {
    move |state: &State, pattern: String, kwargs: Kwargs| {
        let parsed;
        let route: &Pattern = match &table {
            Some(table) => table
                .get(&pattern)
                .ok_or_else(|| error(&pattern, super::no_such_route(table, &pattern)))?,
            None => {
                parsed = Pattern::parse(&pattern).map_err(|problem| error(&pattern, problem))?;
                &parsed
            }
        };

        let mut params: BTreeMap<&str, String> = BTreeMap::new();
        for name in route.params() {
            if !kwargs.has(name) {
                return Err(error(&pattern, format_args!("missing parameter `{name}`")));
            }
            let value: Value = kwargs.peek(name)?;
            let text = if value.is_undefined() {
                return Err(error(&pattern, format_args!("`{name}` is undefined")));
            } else if value.is_none() {
                return Err(error(&pattern, format_args!("`{name}` is none")));
            } else {
                scalar(&value).ok_or_else(|| {
                    error(
                        &pattern,
                        format_args!("`{name}` must be a string or a number"),
                    )
                })?
            };
            if text.is_empty() {
                return Err(error(&pattern, format_args!("`{name}` is empty")));
            }
            params.insert(name, text);
        }

        let mut query = Vec::new();
        for name in kwargs.args() {
            if params.contains_key(name) {
                continue;
            }
            let value: Value = kwargs.peek(name)?;
            if value.is_undefined() || value.is_none() {
                continue;
            }
            let text = scalar(&value).ok_or_else(|| {
                error(
                    &pattern,
                    format_args!("`{name}` must be a string or a number"),
                )
            })?;
            query.push((name.to_string(), text));
        }

        let mut url = route.url(&params, query);
        if let Some(base) = crate::view::absolute::mail_base(state) {
            url = format!("{base}{url}");
        }
        Ok(if matches!(state.auto_escape(), AutoEscape::Html) {
            Value::from_safe_string(url.replace('&', "&amp;"))
        } else {
            Value::from(url)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use minijinja::{Environment, context};

    fn env(table: Option<RouteTable>) -> Environment<'static> {
        let mut env = Environment::new();
        env.set_undefined_behavior(minijinja::UndefinedBehavior::Chainable);
        env.add_function("route", route_function(table.map(Arc::new)));
        env
    }

    fn table() -> RouteTable {
        let mut table = RouteTable::new();
        for pattern in [
            "/blog/posts",
            "/blog/posts/{id}",
            "/auth/login",
            "/assets/{*path}",
        ] {
            table.insert(pattern).unwrap();
        }
        table
    }

    fn render(
        env: &Environment<'static>,
        name: &str,
        source: &str,
        ctx: Value,
    ) -> Result<String, Error> {
        env.render_named_str(name, source, ctx)
    }

    #[test]
    fn an_html_template_gets_a_clean_href() {
        let env = env(Some(table()));
        let html = render(
            &env,
            "page.html.j2",
            "<a href=\"{{ route('/blog/posts/{id}', id=post.id) }}\">\
             <a href=\"{{ route('/auth/login', return_to=back, b='x y') }}\">",
            context! { post => context! { id => 42 }, back => "/blog/posts?page=2&q=x" },
        )
        .unwrap();
        assert_eq!(
            html,
            "<a href=\"/blog/posts/42\">\
             <a href=\"/auth/login?b=x+y&amp;return_to=%2Fblog%2Fposts%3Fpage%3D2%26q%3Dx\">"
        );
    }

    #[test]
    fn a_text_template_gets_the_plain_url() {
        let env = env(Some(table()));
        let text = render(
            &env,
            "mail.txt",
            "{{ route('/auth/login', a=1, b=2) }} {{ route('/assets/{*path}', path='css/app.css') }}",
            context! {},
        )
        .unwrap();
        assert_eq!(text, "/auth/login?a=1&b=2 /assets/css/app.css");
    }

    #[test]
    fn an_absent_query_value_is_left_out() {
        let env = env(Some(table()));
        let html = render(
            &env,
            "page.html.j2",
            "{{ route('/auth/login', return_to=return_to) }}|{{ route('/auth/login', return_to=none) }}",
            context! {},
        )
        .unwrap();
        assert_eq!(html, "/auth/login|/auth/login");
    }

    #[test]
    fn a_bad_parameter_is_an_error() {
        let env = env(Some(table()));
        for (source, expected) in [
            ("{{ route('/blog/posts/{id}') }}", "missing parameter `id`"),
            (
                "{{ route('/blog/posts/{id}', id=post.idd) }}",
                "`id` is undefined",
            ),
            ("{{ route('/blog/posts/{id}', id=none) }}", "`id` is none"),
            ("{{ route('/blog/posts/{id}', id='') }}", "`id` is empty"),
            (
                "{{ route('/blog/posts/{id}', id=[1]) }}",
                "`id` must be a string or a number",
            ),
            (
                "{{ route('/blog/posts', tags=[1]) }}",
                "`tags` must be a string or a number",
            ),
        ] {
            let error = render(
                &env,
                "page.html.j2",
                source,
                context! { post => context! {} },
            )
            .unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains(expected), "{source}: {message}");
        }
    }

    #[test]
    fn a_path_outside_the_table_is_an_error() {
        let env = env(Some(table()));
        let error = render(
            &env,
            "page.html.j2",
            "{{ route(path, id=1) }}",
            context! { path => "/blog/post/{id}" },
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains(
                "route(\"/blog/post/{id}\"): no such route; did you mean \"/blog/posts/{id}\"?"
            ),
            "{message}"
        );
    }

    #[test]
    fn without_a_table_it_only_builds_the_url() {
        let env = env(None);
        let html = render(
            &env,
            "page.html.j2",
            "{{ route('/anything/{id}', id='a b') }}",
            context! {},
        )
        .unwrap();
        assert_eq!(html, "/anything/a%20b");
        assert!(render(&env, "page.html.j2", "{{ route('nope') }}", context! {}).is_err());
    }
}
