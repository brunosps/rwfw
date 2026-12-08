//! The route table, `route()` in templates, `route!` in Rust, and the check at boot.
//!
//! A route is named by its full path pattern, in axum's syntax: `/blog/posts/{id}`,
//! `/assets/{*path}`. [`RwfwApp::build`](crate::app::RwfwApp::build) builds the table from:
//!
//! - the modules' file routes: the `rwfw_routes` macro passes each path through [`declare`];
//! - the routes a module mounts by hand with `.route(declare("/x"), ..)`;
//! - the framework's own routes;
//! - [`RwfwApp::declare_route`](crate::app::RwfwApp::declare_route), for routes the app mounts after
//!   `build()`.
//!
//! Before `build()` returns, it checks every `route!` in the binary and every `route('…')` with a
//! literal path in the templates. If one points to no route, the app does not start.

mod scan;
mod template;

pub(crate) use scan::{calls_function, scan_template};
pub(crate) use template::route_function;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;

use percent_encoding::{AsciiSet, CONTROLS, NON_ALPHANUMERIC, utf8_percent_encode};

/// A value in a path segment keeps only the unreserved characters; everything else becomes `%XX`.
/// The result has no quote, `<`, `>` or `&`, so it is safe inside an HTML attribute too.
const VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// A static segment of a pattern keeps what a route path may hold, and loses only what is unsafe in
/// a URL or an HTML attribute.
const STATIC: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'&')
    .add(b'\'')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'\\')
    .add(b'^')
    .add(b'|');

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Static(String),
    Param(String),
    CatchAll(String),
}

/// A parsed path pattern, such as `/blog/posts/{id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    raw: String,
    segments: Vec<Segment>,
}

impl Pattern {
    /// Parse a pattern: it starts with `/`, a parameter (`{id}`) or a catch-all (`{*path}`) takes a
    /// whole segment, a catch-all comes last, and no name repeats.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let Some(rest) = raw.strip_prefix('/') else {
            return Err("a route path starts with `/`".to_string());
        };
        let mut segments = Vec::new();
        if !rest.is_empty() {
            let parts: Vec<&str> = rest.split('/').collect();
            let last = parts.len() - 1;
            for (index, part) in parts.into_iter().enumerate() {
                if !part.contains(['{', '}']) {
                    if part.is_empty() && index != last {
                        return Err("a route path has no empty segment (`//`)".to_string());
                    }
                    segments.push(Segment::Static(part.to_string()));
                    continue;
                }
                let inner = part
                    .strip_prefix('{')
                    .and_then(|part| part.strip_suffix('}'))
                    .ok_or_else(|| {
                        format!("`{part}`: a parameter takes a whole segment, like `{{id}}`")
                    })?;
                let (catch_all, name) = match inner.strip_prefix('*') {
                    Some(name) => (true, name),
                    None => (false, inner),
                };
                if !is_identifier(name) {
                    return Err(format!("`{part}`: a parameter name is a plain identifier"));
                }
                if catch_all && index != last {
                    return Err(format!("`{part}`: a catch-all is the last segment"));
                }
                let repeated = segments.iter().any(|segment| {
                    matches!(segment, Segment::Param(n) | Segment::CatchAll(n) if n == name)
                });
                if repeated {
                    return Err(format!("`{name}` appears twice"));
                }
                segments.push(if catch_all {
                    Segment::CatchAll(name.to_string())
                } else {
                    Segment::Param(name.to_string())
                });
            }
        }
        Ok(Self {
            raw: raw.to_string(),
            segments,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// The parameter names, in order.
    pub fn params(&self) -> impl Iterator<Item = &str> {
        self.segments.iter().filter_map(|segment| match segment {
            Segment::Param(name) | Segment::CatchAll(name) => Some(name.as_str()),
            Segment::Static(_) => None,
        })
    }

    /// The pattern with the parameter names left out: `/blog/posts/{}`.
    fn shape(&self) -> String {
        if self.segments.is_empty() {
            return "/".to_string();
        }
        self.segments
            .iter()
            .map(|segment| match segment {
                Segment::Static(text) => format!("/{text}"),
                Segment::Param(_) => "/{}".to_string(),
                Segment::CatchAll(_) => "/{*}".to_string(),
            })
            .collect()
    }

    /// Build the URL. `params` fills the parameters (a missing one is left empty: callers check
    /// first); `query` becomes the query string, sorted by name.
    pub(crate) fn url(
        &self,
        params: &BTreeMap<&str, String>,
        mut query: Vec<(String, String)>,
    ) -> String {
        let mut url = String::new();
        for segment in &self.segments {
            url.push('/');
            match segment {
                Segment::Static(text) => url.extend(utf8_percent_encode(text, STATIC)),
                Segment::Param(name) => {
                    let value = params.get(name.as_str()).map_or("", String::as_str);
                    url.extend(utf8_percent_encode(value, VALUE));
                }
                Segment::CatchAll(name) => {
                    let value = params.get(name.as_str()).map_or("", String::as_str);
                    for (index, part) in value.trim_start_matches('/').split('/').enumerate() {
                        if index > 0 {
                            url.push('/');
                        }
                        url.extend(utf8_percent_encode(part, VALUE));
                    }
                }
            }
        }
        if url.is_empty() {
            url.push('/');
        }
        if !query.is_empty() {
            query.sort_by(|a, b| a.0.cmp(&b.0));
            url.push('?');
            url.push_str(&serde_urlencoded::to_string(&query).unwrap_or_default());
        }
        url
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Join a mount prefix (`/blog`) and a path declared inside it (`/posts/{id}`, or `/` for the
/// prefix itself).
fn join(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    match path {
        "/" | "" if !prefix.is_empty() => prefix.to_string(),
        _ => format!("{prefix}{path}"),
    }
}

/// Every route the app knows, by full path pattern.
#[derive(Debug, Clone, Default)]
pub struct RouteTable {
    routes: BTreeMap<String, Pattern>,
}

impl RouteTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a full path pattern.
    pub fn insert(&mut self, pattern: &str) -> Result<(), String> {
        let parsed = Pattern::parse(pattern).map_err(|error| format!("`{pattern}`: {error}"))?;
        self.routes.insert(pattern.to_string(), parsed);
        Ok(())
    }

    /// Add a path declared under a mount prefix.
    pub(crate) fn insert_under(&mut self, prefix: &str, path: &str) -> Result<(), String> {
        self.insert(&join(prefix, path))
    }

    pub fn contains(&self, pattern: &str) -> bool {
        self.routes.contains_key(pattern)
    }

    pub fn get(&self, pattern: &str) -> Option<&Pattern> {
        self.routes.get(pattern)
    }

    /// The patterns, sorted.
    pub fn patterns(&self) -> impl Iterator<Item = &str> {
        self.routes.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.routes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// The route a wrong pattern probably meant: one with the same shape (same segments, other
    /// parameter names), or else one a few characters away.
    pub fn suggest(&self, pattern: &str) -> Option<&str> {
        if let Ok(parsed) = Pattern::parse(pattern) {
            let shape = parsed.shape();
            if let Some(found) = self.routes.values().find(|route| route.shape() == shape) {
                return Some(found.as_str());
            }
        }
        self.routes
            .keys()
            .map(|known| (distance(known, pattern), known))
            .min()
            .filter(|(distance, _)| *distance <= 3 && *distance < pattern.len())
            .map(|(_, known)| known.as_str())
    }
}

/// The edit distance between `a` and `b`.
pub(crate) fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut current = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            current[j + 1] = (previous[j] + cost)
                .min(previous[j + 1] + 1)
                .min(current[j] + 1);
        }
        previous = current;
    }
    previous[b.len()]
}

thread_local! {
    static DECLARED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Put a route path in the app's route table, and hand it back for `.route(..)`:
///
/// ```ignore
/// Router::new().route(declare("/counter"), get(counter))
/// ```
///
/// The path is relative to where the router is mounted: `RwfwApp::build` adds the module prefix
/// (`/demo`) or the `api_prefix`. The `rwfw_routes` macro calls it for every file route. Outside
/// `Module::routes()` and `Module::api_routes()` it does nothing.
pub fn declare(path: &str) -> &str {
    DECLARED.with(|declared| {
        if let Some(paths) = declared.borrow_mut().as_mut() {
            paths.push(path.to_string());
        }
    });
    path
}

/// Run `build` and return what it passed to [`declare`].
pub(crate) fn collect<R>(build: impl FnOnce() -> R) -> (R, Vec<String>) {
    let outer = DECLARED.with(|declared| declared.replace(Some(Vec::new())));
    let built = build();
    let paths = DECLARED
        .with(|declared| declared.replace(outer))
        .unwrap_or_default();
    (built, paths)
}

/// One `route!` in the program: its pattern and where it is. The macro registers it, and the check
/// at boot reads every one linked into the binary.
#[derive(Debug)]
pub struct RouteUse {
    pub pattern: &'static str,
    pub file: &'static str,
    pub line: u32,
}

impl RouteUse {
    pub const fn new(pattern: &'static str, file: &'static str, line: u32) -> Self {
        Self {
            pattern,
            file,
            line,
        }
    }
}

inventory::collect!(RouteUse);

/// Every `route!` linked into the binary.
pub fn route_uses() -> impl Iterator<Item = &'static RouteUse> {
    inventory::iter::<RouteUse>.into_iter()
}

/// What `route!` expands to. The macro has already checked the pattern and that every parameter
/// is there.
#[doc(hidden)]
pub fn __url(
    pattern: &str,
    params: &[(&str, &dyn fmt::Display)],
    query: &[(&str, &dyn fmt::Display)],
) -> String {
    let Ok(parsed) = Pattern::parse(pattern) else {
        return pattern.to_string();
    };
    let params: BTreeMap<&str, String> = params
        .iter()
        .map(|(name, value)| (*name, value.to_string()))
        .collect();
    let query = query
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.to_string()))
        .collect();
    parsed.url(&params, query)
}

/// A template the check at boot reads: where it is, for the error, and its source.
#[derive(Debug, Clone)]
pub(crate) struct TemplateSource {
    pub location: String,
    pub source: String,
}

/// One link the check at boot found broken.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RouteProblem {
    /// `file:line`.
    pub location: String,
    /// The call as written: `route("/blog/post/{id}")`.
    pub call: String,
    pub problem: String,
}

/// The check at boot failed: the list of every broken link.
#[derive(Debug)]
pub struct RouteCheckError {
    pub problems: Vec<RouteProblem>,
}

impl fmt::Display for RouteCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.problems.len();
        let links = if count == 1 { "link" } else { "links" };
        write!(f, "route check failed: {count} {links} to fix")?;
        for problem in &self.problems {
            write!(
                f,
                "\n  {}  {}\n      {}",
                problem.location, problem.call, problem.problem
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for RouteCheckError {}

fn no_such_route(table: &RouteTable, pattern: &str) -> String {
    match Pattern::parse(pattern) {
        Err(error) => format!("not a route path: {error}"),
        Ok(_) => match table.suggest(pattern) {
            Some(known) => format!("no such route; did you mean \"{known}\"?"),
            None => "no such route".to_string(),
        },
    }
}

/// Check the `route('…')` calls with a literal path in `templates`, and the `route!` in `uses`,
/// against `table`.
pub(crate) fn check<'a>(
    table: &RouteTable,
    templates: &[TemplateSource],
    uses: impl IntoIterator<Item = &'a RouteUse>,
) -> Result<(), RouteCheckError> {
    let mut problems = Vec::new();
    for template in templates {
        for call in scan::scan_template(&template.source, "route") {
            let location = format!("{}:{}", template.location, call.line);
            let text = format!("route(\"{}\")", call.pattern);
            let Some(route) = table.get(&call.pattern) else {
                problems.push(RouteProblem {
                    location,
                    call: text,
                    problem: no_such_route(table, &call.pattern),
                });
                continue;
            };
            let Some(given) = call.kwargs else {
                continue;
            };
            let missing: Vec<String> = route
                .params()
                .filter(|name| !given.iter().any(|kwarg| kwarg == name))
                .map(|name| format!("`{name}`"))
                .collect();
            if !missing.is_empty() {
                let noun = if missing.len() == 1 {
                    "parameter"
                } else {
                    "parameters"
                };
                problems.push(RouteProblem {
                    location,
                    call: text,
                    problem: format!("missing {noun} {}", missing.join(", ")),
                });
            }
        }
    }
    for found in uses {
        if !table.contains(found.pattern) {
            problems.push(RouteProblem {
                location: format!("{}:{}", found.file, found.line),
                call: format!("route!(\"{}\")", found.pattern),
                problem: no_such_route(table, found.pattern),
            });
        }
    }
    problems.sort();
    problems.dedup();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(RouteCheckError { problems })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(pattern: &str, params: &[(&str, &str)], query: &[(&str, &str)]) -> String {
        let params = params
            .iter()
            .map(|(name, value)| (*name, (*value).to_string()))
            .collect();
        let query = query
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect();
        Pattern::parse(pattern).unwrap().url(&params, query)
    }

    #[test]
    fn a_pattern_names_its_parameters() {
        let pattern = Pattern::parse("/blog/posts/{id}/edit").unwrap();
        assert_eq!(pattern.params().collect::<Vec<_>>(), ["id"]);
        let catch_all = Pattern::parse("/assets/{*path}").unwrap();
        assert_eq!(catch_all.params().collect::<Vec<_>>(), ["path"]);
        assert_eq!(Pattern::parse("/").unwrap().params().count(), 0);
        assert!(
            Pattern::parse("/blog/").is_ok(),
            "a trailing slash is a route of its own"
        );
    }

    #[test]
    fn a_malformed_pattern_is_refused() {
        for bad in [
            "blog",
            "",
            "/blog//posts",
            "/posts/{id",
            "/posts/id}",
            "/posts/x{id}",
            "/posts/{}",
            "/posts/{1d}",
            "/posts/{*rest}/edit",
            "/posts/{id}/{id}",
        ] {
            assert!(Pattern::parse(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn values_are_encoded_in_the_path() {
        assert_eq!(
            url("/blog/posts/{id}", &[("id", "42")], &[]),
            "/blog/posts/42"
        );
        assert_eq!(
            url("/p/{slug}", &[("slug", "a/b?c#d&e'f\"g%h i")], &[]),
            "/p/a%2Fb%3Fc%23d%26e%27f%22g%25h%20i"
        );
        assert_eq!(
            url("/p/{slug}", &[("slug", "café<b>")], &[]),
            "/p/caf%C3%A9%3Cb%3E"
        );
        assert_eq!(
            url("/p/{slug}", &[("slug", "a-b.c_d~e")], &[]),
            "/p/a-b.c_d~e"
        );
    }

    #[test]
    fn a_catch_all_keeps_its_slashes() {
        assert_eq!(
            url("/assets/{*path}", &[("path", "css/app main.css")], &[]),
            "/assets/css/app%20main.css"
        );
        assert_eq!(
            url("/assets/{*path}", &[("path", "/js/boot.js")], &[]),
            "/assets/js/boot.js"
        );
    }

    #[test]
    fn the_query_is_encoded_and_sorted() {
        assert_eq!(
            url(
                "/auth/login",
                &[],
                &[("return_to", "/blog/posts?page=2&q=x y"), ("a", "1")]
            ),
            "/auth/login?a=1&return_to=%2Fblog%2Fposts%3Fpage%3D2%26q%3Dx+y"
        );
        assert_eq!(url("/", &[], &[]), "/");
        assert_eq!(url("/", &[], &[("q", "1")]), "/?q=1");
    }

    #[test]
    fn the_macro_helper_builds_the_same_url() {
        let id = 7;
        assert_eq!(
            __url("/blog/posts/{id}", &[("id", &id)], &[("tab", &"x&y")]),
            "/blog/posts/7?tab=x%26y"
        );
    }

    #[test]
    fn a_module_prefix_joins_its_paths() {
        assert_eq!(join("/blog", "/"), "/blog");
        assert_eq!(join("/blog", "/posts/{id}"), "/blog/posts/{id}");
        assert_eq!(join("/api/v1", "/status"), "/api/v1/status");
        assert_eq!(join("", "/health"), "/health");
        assert_eq!(join("", "/"), "/");
    }

    #[test]
    fn the_table_suggests_what_a_wrong_path_meant() {
        let mut table = RouteTable::new();
        for pattern in ["/blog/posts", "/blog/posts/{id}", "/auth/login"] {
            table.insert(pattern).unwrap();
        }
        assert_eq!(
            table.suggest("/blog/posts/{post_id}"),
            Some("/blog/posts/{id}")
        );
        assert_eq!(table.suggest("/blog/post/{id}"), Some("/blog/posts/{id}"));
        assert_eq!(table.suggest("/auth/logn"), Some("/auth/login"));
        assert_eq!(table.suggest("/shop/products"), None);
        assert!(table.insert("no-slash").is_err());
    }

    #[test]
    fn declare_records_only_while_collecting() {
        assert_eq!(declare("/outside"), "/outside");
        let (value, paths) = collect(|| {
            declare("/a");
            let (_, inner) = collect(|| declare("/inner"));
            assert_eq!(inner, ["/inner"]);
            declare("/b/{id}");
            5
        });
        assert_eq!(value, 5);
        assert_eq!(paths, ["/a", "/b/{id}"]);
        let (_, after) = collect(|| ());
        assert!(after.is_empty());
    }

    #[test]
    fn the_check_lists_every_broken_link() {
        let mut table = RouteTable::new();
        for pattern in ["/blog/posts", "/blog/posts/{id}", "/auth/login"] {
            table.insert(pattern).unwrap();
        }
        let templates = vec![TemplateSource {
            location: "show.html.j2".to_string(),
            source: "<a href=\"{{ route('/blog/posts/{id}', id=post.id) }}\">\n\
                         <a href=\"{{ route('/blog/post/{id}', id=post.id) }}\">\n\
                         <a href=\"{{ route('/blog/posts/{id}') }}\">\n\
                         <a href=\"{{ route(dynamic) }}\">"
                .to_string(),
        }];
        let uses = [
            RouteUse::new("/auth/login", "src/a.rs", 3),
            RouteUse::new("/auth/logn", "src/a.rs", 9),
        ];
        let error = check(&table, &templates, &uses).unwrap_err();
        let lines: Vec<(&str, &str)> = error
            .problems
            .iter()
            .map(|p| (p.location.as_str(), p.problem.as_str()))
            .collect();
        assert_eq!(
            lines,
            [
                (
                    "show.html.j2:2",
                    "no such route; did you mean \"/blog/posts/{id}\"?"
                ),
                ("show.html.j2:3", "missing parameter `id`"),
                ("src/a.rs:9", "no such route; did you mean \"/auth/login\"?"),
            ]
        );
        let message = error.to_string();
        assert!(
            message.starts_with("route check failed: 3 links to fix"),
            "{message}"
        );
        assert!(
            message.contains("show.html.j2:2  route(\"/blog/post/{id}\")"),
            "{message}"
        );
        assert!(
            message.contains("src/a.rs:9  route!(\"/auth/logn\")"),
            "{message}"
        );

        assert!(check(&table, &templates[..0], &uses[..1]).is_ok());
    }
}
