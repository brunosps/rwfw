//! Find the calls of a template function (`route('…')`, `asset('…')`) with a literal path in a
//! template source, for the checks at boot.
//!
//! It reads the template as written, before the `<x-…>` compiler runs. It looks inside `{{ … }}`,
//! `{% … %}` and the `:attr="…"` expressions of components, and skips `{# … #}` and
//! `{% raw %}…{% endraw %}`. A call whose path is not a string literal is left to the render.

/// One call with a literal path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TemplateCall {
    pub pattern: String,
    /// The keyword names, or `None` when the call has something else the scan can't read (a
    /// positional argument after the path).
    pub kwargs: Option<Vec<String>>,
    /// 1-based.
    pub line: usize,
}

/// The calls of `function` in `source` whose first argument is a string literal.
pub(crate) fn scan_template(source: &str, function: &str) -> Vec<TemplateCall> {
    let mut calls = Vec::new();
    for (start, end) in expressions(source) {
        scan_region(source, function, start, end, &mut calls);
    }
    calls
}

/// Whether `source` calls `function` at all, whatever its arguments: `importmap()`.
pub(crate) fn calls_function(source: &str, function: &str) -> bool {
    expressions(source).into_iter().any(|(start, end)| {
        let mut found = false;
        each_call(source, function, start, end, |_, _| found = true);
        found
    })
}

/// Where the expressions of `source` are: `{{ … }}`, `{% … %}` and the `:attr="…"` of components,
/// without `{# … #}` and `{% raw %}`.
fn expressions(source: &str) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut regions = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at..].starts_with(b"{#") {
            at = find(bytes, at + 2, b"#}").map_or(bytes.len(), |end| end + 2);
        } else if bytes[at..].starts_with(b"{%") {
            if word_at(bytes, skip_marks(bytes, at + 2), "raw") {
                at = end_of_raw(bytes, at + 2);
            } else {
                let end = region_end(bytes, at + 2, b"%}");
                regions.push((at + 2, end));
                at = end + 2;
            }
        } else if bytes[at..].starts_with(b"{{") {
            let end = region_end(bytes, at + 2, b"}}");
            regions.push((at + 2, end));
            at = end + 2;
        } else if bytes[at] == b':' && at > 0 && bytes[at - 1].is_ascii_whitespace() {
            // A component attribute that holds an expression: `<x-link :href="route('/x')">`.
            let mut name_end = at + 1;
            while name_end < bytes.len()
                && (bytes[name_end].is_ascii_alphanumeric()
                    || matches!(bytes[name_end], b'-' | b'_'))
            {
                name_end += 1;
            }
            let quote = bytes.get(name_end + 1).copied();
            if name_end > at + 1
                && bytes.get(name_end) == Some(&b'=')
                && matches!(quote, Some(b'"' | b'\''))
            {
                let start = name_end + 2;
                let end = quote
                    .and_then(|quote| bytes[start..].iter().position(|&b| b == quote))
                    .map_or(bytes.len(), |len| start + len);
                regions.push((start, end));
                at = end + 1;
            } else {
                at += 1;
            }
        } else {
            at += 1;
        }
    }
    regions
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

/// Skip whitespace and the whitespace-control marks (`-`, `+`, `~`) after `{%`.
fn skip_marks(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len()
        && (bytes[at].is_ascii_whitespace() || matches!(bytes[at], b'-' | b'+' | b'~'))
    {
        at += 1;
    }
    at
}

fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn word_at(bytes: &[u8], at: usize, word: &str) -> bool {
    bytes[at.min(bytes.len())..].starts_with(word.as_bytes())
        && !bytes.get(at + word.len()).copied().is_some_and(is_ident)
}

/// Where a `{% raw %}` block ends: after the `%}` of its `{% endraw %}`.
fn end_of_raw(bytes: &[u8], mut at: usize) -> usize {
    while let Some(open) = find(bytes, at, b"{%") {
        if word_at(bytes, skip_marks(bytes, open + 2), "endraw") {
            return find(bytes, open + 2, b"%}").map_or(bytes.len(), |close| close + 2);
        }
        at = open + 2;
    }
    bytes.len()
}

/// Skip a string literal that starts at `at`; returns the index after its closing quote.
fn skip_string(bytes: &[u8], at: usize, end: usize) -> usize {
    let quote = bytes[at];
    let mut i = at + 1;
    while i < end {
        match bytes[i] {
            b'\\' => i += 2,
            b if b == quote => return i + 1,
            _ => i += 1,
        }
    }
    end
}

/// The start of the closing `terminator` of a `{{`/`{%` region, outside string literals.
fn region_end(bytes: &[u8], mut at: usize, terminator: &[u8]) -> usize {
    while at < bytes.len() {
        if matches!(bytes[at], b'"' | b'\'') {
            at = skip_string(bytes, at, bytes.len());
        } else if bytes[at..].starts_with(terminator) {
            return at;
        } else {
            at += 1;
        }
    }
    bytes.len()
}

fn scan_region(
    source: &str,
    function: &str,
    start: usize,
    end: usize,
    calls: &mut Vec<TemplateCall>,
) {
    each_call(source, function, start, end, |word_start, open| {
        if let Some(mut call) = parse_call(source, open + 1, end) {
            call.line = source[..word_start].matches('\n').count() + 1;
            calls.push(call);
        }
    });
}

/// Each call of `function` between `start` and `end`: where its name starts, and where its `(` is.
fn each_call(
    source: &str,
    function: &str,
    start: usize,
    end: usize,
    mut found: impl FnMut(usize, usize),
) {
    let bytes = source.as_bytes();
    let mut at = start;
    while at < end {
        let byte = bytes[at];
        if matches!(byte, b'"' | b'\'') {
            at = skip_string(bytes, at, end);
        } else if is_ident(byte) {
            let word_start = at;
            while at < end && is_ident(bytes[at]) {
                at += 1;
            }
            if &source[word_start..at] != function || preceded_by_dot(bytes, start, word_start) {
                continue;
            }
            let mut open = at;
            while open < end && bytes[open].is_ascii_whitespace() {
                open += 1;
            }
            if open < end && bytes[open] == b'(' {
                found(word_start, open);
            }
        } else {
            at += 1;
        }
    }
}

fn preceded_by_dot(bytes: &[u8], start: usize, at: usize) -> bool {
    bytes[start..at]
        .iter()
        .rev()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|&b| b == b'.')
}

/// Read the arguments of a call whose `(` is just before `start`.
fn parse_call(source: &str, start: usize, end: usize) -> Option<TemplateCall> {
    let bytes = source.as_bytes();
    let mut args = Vec::new();
    let mut depth = 0usize;
    let mut arg_start = start;
    let mut at = start;
    let mut closed = false;
    while at < end {
        match bytes[at] {
            b'"' | b'\'' => {
                at = skip_string(bytes, at, end);
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b')' => {
                args.push(source[arg_start..at].trim());
                closed = true;
                break;
            }
            b',' if depth == 0 => {
                args.push(source[arg_start..at].trim());
                arg_start = at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    if !closed {
        return None;
    }
    let mut args = args.into_iter().filter(|arg| !arg.is_empty());
    let pattern = string_literal(args.next()?)?;
    let mut kwargs = Some(Vec::new());
    for arg in args {
        match keyword(arg) {
            Some(name) => {
                if let Some(names) = kwargs.as_mut() {
                    names.push(name.to_string());
                }
            }
            None => kwargs = None,
        }
    }
    Some(TemplateCall {
        pattern,
        kwargs,
        line: 0,
    })
}

/// The text of `arg` when it is exactly one string literal.
fn string_literal(arg: &str) -> Option<String> {
    let bytes = arg.as_bytes();
    let quote = *bytes.first()?;
    if !matches!(quote, b'"' | b'\'') || skip_string(bytes, 0, bytes.len()) != bytes.len() {
        return None;
    }
    let inner = arg.get(1..arg.len() - 1)?;
    let mut text = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            text.extend(chars.next());
        } else {
            text.push(c);
        }
    }
    Some(text)
}

/// The name of a keyword argument (`id=post.id`), not a comparison (`a == b`).
fn keyword(arg: &str) -> Option<&str> {
    let name_end = arg.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
    let name = &arg[..name_end];
    let rest = arg[name_end..].trim_start();
    let first = name.chars().next()?;
    if (first.is_ascii_alphabetic() || first == '_')
        && rest.starts_with('=')
        && !rest.starts_with("==")
    {
        Some(name)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(pattern: &str, kwargs: Option<&[&str]>, line: usize) -> TemplateCall {
        TemplateCall {
            pattern: pattern.to_string(),
            kwargs: kwargs.map(|names| names.iter().map(|n| (*n).to_string()).collect()),
            line,
        }
    }

    #[test]
    fn it_tells_whether_a_function_is_called_at_all() {
        assert!(calls_function("{{ importmap() }}", "importmap"));
        assert!(calls_function(
            "{{ importmap(preload=[\"@hotwired/turbo\"]) }}",
            "importmap"
        ));
        assert!(calls_function("{%- set m = importmap ( ) %}", "importmap"));
        for source in [
            "{# {{ importmap() }} #}",
            "{% raw %}{{ importmap() }}{% endraw %}",
            "<p>importmap()</p>",
            "{{ 'importmap()' }}",
            "{{ helpers.importmap() }}",
            "{{ my_importmap() }}",
            "{{ importmap }}",
        ] {
            assert!(!calls_function(source, "importmap"), "{source}");
        }
    }

    #[test]
    fn it_finds_literal_calls_and_their_keywords() {
        let source = "<a href=\"{{ route('/blog/posts/{id}', id=post.id) }}\">\n\
                      <a href=\"{{ route(\"/auth/login\", return_to=return_to, next = x ) }}\">\n\
                      {% set target = route('/blog/posts') %}";
        assert_eq!(
            scan_template(source, "route"),
            [
                call("/blog/posts/{id}", Some(&["id"]), 1),
                call("/auth/login", Some(&["return_to", "next"]), 2),
                call("/blog/posts", Some(&[]), 3),
            ]
        );
    }

    #[test]
    fn it_reads_component_expressions() {
        let source =
            "<x-button :href=\"route('/blog/posts/{id}/edit', id=post.id)\" variant=\"ghost\">";
        assert_eq!(
            scan_template(source, "route"),
            [call("/blog/posts/{id}/edit", Some(&["id"]), 1)]
        );
    }

    #[test]
    fn a_path_from_a_variable_is_left_to_the_render() {
        assert!(scan_template("{{ route(path, id=1) }}{{ route('/a' ~ b) }}", "route").is_empty());
    }

    #[test]
    fn comments_raw_blocks_and_other_names_are_skipped() {
        let source = "{# {{ route('/old') }} #}\
                      {% raw %}{{ route('/raw') }}{% endraw %}\
                      {%- raw -%}{{ route('/raw2') }}{%- endraw %}\
                      {{ my_route('/x') }}{{ links.route('/y') }}{{ 'route(\"/z\")' }}\
                      <p>the route(\"/prose\") here</p>\
                      {{ route('/kept') }}";
        assert_eq!(
            scan_template(source, "route"),
            [call("/kept", Some(&[]), 1)]
        );
    }

    #[test]
    fn a_positional_argument_leaves_the_keywords_unknown() {
        assert_eq!(
            scan_template("{{ route('/blog/posts/{id}', 5) }}", "route"),
            [call("/blog/posts/{id}", None, 1)]
        );
    }

    #[test]
    fn nested_calls_and_strings_with_terminators() {
        let source = "{{ route('/blog/posts/{id}', id=ids[route('/x')|length], q='}}') }}";
        let found = scan_template(source, "route");
        assert_eq!(found[0], call("/blog/posts/{id}", Some(&["id", "q"]), 1));
        assert_eq!(found[1], call("/x", Some(&[]), 1));
    }

    #[test]
    fn it_finds_the_function_it_is_asked_for() {
        let source = "{{ asset('app.css') }}{{ route('/a') }}\n\
                      <x-img :src=\"asset('brand/logo.svg')\" />\
                      {{ my_asset('x') }}{{ h.asset('y') }}{# {{ asset('old.css') }} #}";
        assert_eq!(
            scan_template(source, "asset"),
            [
                call("app.css", Some(&[]), 1),
                call("brand/logo.svg", Some(&[]), 2),
            ]
        );
    }

    #[test]
    fn keywords_are_not_comparisons() {
        assert_eq!(keyword("id=post.id"), Some("id"));
        assert_eq!(keyword("id = 1"), Some("id"));
        assert_eq!(keyword("a == b"), None);
        assert_eq!(keyword("'x'"), None);
        assert_eq!(keyword("1=2"), None);
    }
}
