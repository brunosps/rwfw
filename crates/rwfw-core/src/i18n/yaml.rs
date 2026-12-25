//! The YAML of a catalog file, read with the event parser of `yaml-rust2` so every refusal has
//! the line it came from.
//!
//! A file is a map. Nested keys and keys with dots are the same thing, so
//! `auth: {login: {title: X}}` and `auth.login.title: X` give the key `auth.login.title`. A map
//! whose children are all CLDR categories (`zero`, `one`, `two`, `few`, `many`, `other`) with an
//! `other` among them is a plural text; any other map is a group of keys.
//!
//! What is refused, with the file and the line:
//!
//! - a key written twice in the same map;
//! - a value that is not text (`null`, a number, a boolean, a list): a number or a boolean as a
//!   *key* is fine and becomes text;
//! - a key with an empty segment or a space;
//! - YAML that does not parse: a value that starts with `{` and is not in quotes is the usual one.
//!
//! The collisions between two forms of the same key, or between a text and a group of the same
//! name, need every key of the layer, so [`super::catalog`] finds them.

use std::collections::HashMap;

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::{Marker, TScalarStyle};

use super::plural::Category;

/// One text or plural text of a file, with its full key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Raw {
    /// The key, with its groups joined by `.`.
    pub(crate) path: String,
    /// 1-based.
    pub(crate) line: usize,
    pub(crate) value: RawValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RawValue {
    Text(String),
    /// The forms, in the order of the file, each with its line.
    Plural(Vec<(Category, String, usize)>),
}

/// What the parser built, before the keys are flattened.
#[derive(Debug)]
enum Node {
    Text {
        text: String,
        line: usize,
    },
    /// Something that is not text, and what it is.
    NotText {
        what: &'static str,
        line: usize,
    },
    Map {
        entries: Vec<(String, usize, Node)>,
        line: usize,
    },
}

enum Frame {
    Map {
        entries: Vec<(String, usize, Node)>,
        /// The key waiting for its value.
        key: Option<(String, usize)>,
        seen: HashMap<String, usize>,
        line: usize,
    },
    /// A list: its items are ignored, it is one `NotText`.
    Seq { line: usize },
}

#[derive(Default)]
struct Builder {
    stack: Vec<Frame>,
    root: Option<Node>,
    problems: Vec<(usize, String)>,
}

impl Builder {
    fn push_value(&mut self, node: Node, line: usize) {
        match self.stack.last_mut() {
            Some(Frame::Map { key, entries, .. }) => match key.take() {
                Some((name, key_line)) => entries.push((name, key_line, node)),
                None => self
                    .problems
                    .push((line, "a key must be text, not a map or a list".to_string())),
            },
            Some(Frame::Seq { .. }) => {}
            None => self.root = Some(node),
        }
    }
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, event: Event, mark: Marker) {
        let line = mark.line();
        match event {
            Event::Scalar(value, style, _anchor, tag) => {
                if let Some(Frame::Map { key, seen, .. }) = self.stack.last_mut()
                    && key.is_none()
                {
                    match seen.get(&value) {
                        Some(first) => self.problems.push((
                            line,
                            format!("the key `{value}` is written twice in the same map (first at line {first})"),
                        )),
                        None => {
                            seen.insert(value.clone(), line);
                        }
                    }
                    *key = Some((value, line));
                    return;
                }
                let node = scalar(value, style, tag.as_ref().map(|t| t.suffix.as_str()), line);
                self.push_value(node, line);
            }
            Event::MappingStart(..) => {
                if let Some(Frame::Map { key: None, .. }) = self.stack.last() {
                    self.problems
                        .push((line, "a key must be text, not a map".to_string()));
                }
                self.stack.push(Frame::Map {
                    entries: Vec::new(),
                    key: None,
                    seen: HashMap::new(),
                    line,
                });
            }
            Event::MappingEnd => {
                if let Some(Frame::Map { entries, line, .. }) = self.stack.pop() {
                    self.push_value(Node::Map { entries, line }, line);
                }
            }
            Event::SequenceStart(..) => self.stack.push(Frame::Seq { line }),
            Event::SequenceEnd => {
                if let Some(Frame::Seq { line }) = self.stack.pop() {
                    self.push_value(
                        Node::NotText {
                            what: "a list",
                            line,
                        },
                        line,
                    );
                }
            }
            Event::Alias(_) => self.push_value(
                Node::NotText {
                    what: "an alias",
                    line,
                },
                line,
            ),
            _ => {}
        }
    }
}

/// The node of a scalar: text, unless it is a plain scalar YAML reads as something else.
fn scalar(value: String, style: TScalarStyle, tag: Option<&str>, line: usize) -> Node {
    if let Some(tag) = tag {
        return if tag == "str" {
            Node::Text { text: value, line }
        } else {
            Node::NotText {
                what: "a value with a tag",
                line,
            }
        };
    }
    if style == TScalarStyle::Plain
        && let Some(what) = plain_not_text(&value)
    {
        return Node::NotText { what, line };
    }
    Node::Text { text: value, line }
}

/// What a plain (unquoted) scalar is, when it is not text.
fn plain_not_text(value: &str) -> Option<&'static str> {
    match value {
        "" | "~" | "null" | "Null" | "NULL" => return Some("empty (null)"),
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" => return Some("a boolean"),
        _ => {}
    }
    let digits = value.trim_start_matches(['+', '-']);
    if matches!(digits, ".inf" | ".Inf" | ".INF" | ".nan" | ".NaN" | ".NAN") {
        return Some("a number");
    }
    let starts_like_a_number = digits.starts_with(|c: char| c.is_ascii_digit())
        || (digits.starts_with('.') && digits[1..].starts_with(|c: char| c.is_ascii_digit()));
    if !starts_like_a_number {
        return None;
    }
    let hex = digits
        .strip_prefix("0x")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_hexdigit()));
    let octal = digits
        .strip_prefix("0o")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| ('0'..='7').contains(&c)));
    if hex || octal || value.parse::<f64>().is_ok() {
        Some("a number")
    } else {
        None
    }
}

/// A key is one or more segments joined by `.`, each of them not empty and without spaces.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.split('.').all(|segment| {
            !segment.is_empty() && !segment.chars().any(|c| c.is_whitespace() || c.is_control())
        })
}

fn join(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_string()
    } else {
        format!("{prefix}.{key}")
    }
}

/// The forms of a map that is a plural text: every child is text under a CLDR category, and one
/// of them is `other`.
fn plural_forms(entries: &[(String, usize, Node)]) -> Option<Vec<(Category, String, usize)>> {
    if !entries.iter().any(|(key, ..)| key == "other") {
        return None;
    }
    entries
        .iter()
        .map(|(key, _, node)| match (Category::parse(key), node) {
            (Some(category), Node::Text { text, line }) => Some((category, text.clone(), *line)),
            _ => None,
        })
        .collect()
}

fn flatten(
    entries: &[(String, usize, Node)],
    prefix: &str,
    out: &mut Vec<Raw>,
    problems: &mut Vec<(usize, String)>,
) {
    for (key, key_line, node) in entries {
        if !valid_key(key) {
            problems.push((
                *key_line,
                format!(
                    "`{key}` is not a key: each part between dots needs at least one character, \
                     and no spaces"
                ),
            ));
            continue;
        }
        let path = join(prefix, key);
        match node {
            Node::Text { text, line } => out.push(Raw {
                path,
                line: *line,
                value: RawValue::Text(text.clone()),
            }),
            Node::NotText { what, line } => problems.push((
                *line,
                format!(
                    "the value of `{path}` is {what}, not text: write it in quotes \
                     (a value that starts with `{{` needs them)"
                ),
            )),
            Node::Map { entries, line } => match plural_forms(entries) {
                Some(forms) => out.push(Raw {
                    path,
                    line: *line,
                    value: RawValue::Plural(forms),
                }),
                None => flatten(entries, &path, out, problems),
            },
        }
    }
}

/// The keys of a catalog file, flattened, or every problem found, as `file:line: text`.
pub(crate) fn parse(file: &str, source: &str) -> Result<Vec<Raw>, Vec<String>> {
    let mut builder = Builder::default();
    let mut parser = Parser::new_from_str(source);
    if let Err(error) = parser.load(&mut builder, false) {
        let line = error.marker().line();
        let near = |at: usize| source.lines().nth(at.saturating_sub(1)).unwrap_or("");
        let brace = [line, line.saturating_sub(1)].into_iter().any(|at| {
            near(at)
                .split_once(':')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('{'))
        });
        let hint = if brace {
            "; a value that starts with `{` needs quotes"
        } else {
            ""
        };
        return Err(vec![format!("{file}:{line}: {}{hint}", error.info())]);
    }
    let mut problems = std::mem::take(&mut builder.problems);
    let mut out = Vec::new();
    match builder.root {
        // An empty file, or one with only comments.
        None => {}
        Some(Node::Map { entries, .. }) => flatten(&entries, "", &mut out, &mut problems),
        // `~`, `null` or an empty document.
        Some(Node::NotText {
            what: "empty (null)",
            ..
        }) => {}
        Some(Node::Text { line, .. } | Node::NotText { line, .. }) => problems.push((
            line,
            "a catalog file is a map of keys, such as `auth:` with its keys under it".to_string(),
        )),
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        problems.sort();
        Err(problems
            .into_iter()
            .map(|(line, text)| format!("{file}:{line}: {text}"))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(source: &str) -> Vec<(String, String)> {
        parse("test.yaml", source)
            .unwrap()
            .into_iter()
            .map(|raw| {
                let value = match raw.value {
                    RawValue::Text(text) => text,
                    RawValue::Plural(forms) => forms
                        .iter()
                        .map(|(category, text, _)| format!("{}={text}", category.name()))
                        .collect::<Vec<_>>()
                        .join("|"),
                };
                (raw.path, value)
            })
            .collect()
    }

    fn refused(source: &str) -> String {
        parse("test.yaml", source).unwrap_err().join("\n")
    }

    #[test]
    fn nested_keys_and_dotted_keys_are_the_same() {
        let nested = keys("auth:\n  login:\n    title: Sign in\n");
        let dotted = keys("auth.login.title: Sign in\n");
        assert_eq!(nested, dotted);
        assert_eq!(nested, [("auth.login.title".into(), "Sign in".into())]);
        let mixed = keys("auth:\n  login.title: Sign in\n  login.button: Go\n");
        assert_eq!(mixed.len(), 2);
        assert_eq!(mixed[0].0, "auth.login.title");
    }

    #[test]
    fn a_map_of_categories_with_other_is_a_plural() {
        let found = keys("invites:\n  one: \"{count} invite\"\n  other: \"{count} invites\"\n");
        assert_eq!(
            found,
            [(
                "invites".into(),
                "one={count} invite|other={count} invites".into()
            )]
        );
    }

    #[test]
    fn a_map_without_other_is_a_group() {
        let found = keys("numbers:\n  one: um\n  two: dois\n");
        assert_eq!(
            found,
            [
                ("numbers.one".into(), "um".into()),
                ("numbers.two".into(), "dois".into())
            ]
        );
    }

    #[test]
    fn a_map_with_a_key_that_is_not_a_category_is_a_group() {
        let found = keys("x:\n  one: a\n  other: b\n  title: c\n");
        assert_eq!(found.len(), 3);
        assert_eq!(found[2].0, "x.title");
    }

    #[test]
    fn a_dotted_key_may_hold_a_plural() {
        let found = keys("app.invites.sent:\n  one: One\n  other: Many\n");
        assert_eq!(found[0].0, "app.invites.sent");
        assert!(found[0].1.starts_with("one=One"));
    }

    #[test]
    fn numeric_and_boolean_keys_become_text() {
        let found = keys("codes:\n  404: Not found\n  true: Yes\n  no: No\n");
        let names: Vec<_> = found.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(names, ["codes.404", "codes.true", "codes.no"]);
    }

    #[test]
    fn a_duplicate_key_is_refused_with_its_line() {
        let text = refused("auth:\n  login: A\nauth:\n  other: B\n");
        assert!(
            text.contains("test.yaml:3: the key `auth` is written twice")
                && text.contains("first at line 1"),
            "{text}"
        );
        let nested = refused("a:\n  b: 1x\n  b: 2x\n");
        assert!(nested.contains("test.yaml:3:"), "{nested}");
    }

    #[test]
    fn a_value_that_is_not_text_is_refused_with_its_line() {
        for (source, what) in [
            ("a:\n  b: 12\n", "a number"),
            ("a:\n  b: 1.5\n", "a number"),
            ("a:\n  b: true\n", "a boolean"),
            ("a:\n  b: ~\n", "null"),
            ("a:\n  b:\n", "null"),
            ("a:\n  b: [x, y]\n", "a list"),
        ] {
            let text = refused(source);
            assert!(text.contains(what), "{source:?}: {text}");
            if !source.ends_with("b:\n") {
                assert!(text.contains("test.yaml:2:"), "{source:?}: {text}");
            }
        }
    }

    #[test]
    fn a_value_in_quotes_is_text_whatever_it_looks_like() {
        let found = keys("a: \"12\"\nb: 'true'\nc: |\n  two\n  lines\n");
        assert_eq!(found[0].1, "12");
        assert_eq!(found[1].1, "true");
        assert_eq!(found[2].1, "two\nlines\n");
    }

    #[test]
    fn a_text_that_only_starts_like_a_number_is_text() {
        let found = keys("a: 3 items\nb: 2024-01-01\nc: 1.2.3\nd: 10:30\n");
        assert_eq!(found.len(), 4);
    }

    #[test]
    fn a_brace_without_quotes_is_refused_with_a_hint() {
        let text = refused("invites:\n  one: {count} invite\n  other: \"{count} invites\"\n");
        assert!(text.contains("test.yaml:"), "{text}");
        assert!(text.contains("needs quotes"), "{text}");
        let alone = refused("invites:\n  one: {count}\n");
        assert!(
            alone.contains("test.yaml:") && alone.contains("needs them"),
            "{alone}"
        );
    }

    #[test]
    fn a_key_with_an_empty_segment_or_a_space_is_refused() {
        assert!(refused("a..b: x\n").contains("test.yaml:1:"));
        assert!(refused("\"a b\": x\n").contains("test.yaml:1:"));
    }

    #[test]
    fn a_file_that_is_not_a_map_is_refused() {
        assert!(refused("- a\n- b\n").contains("a map of keys"));
        assert!(refused("just text\n").contains("a map of keys"));
    }

    #[test]
    fn an_empty_file_has_no_keys() {
        assert!(keys("").is_empty());
        assert!(keys("# only a comment\n").is_empty());
        assert!(keys("{}\n").is_empty());
    }

    #[test]
    fn every_problem_of_a_file_is_listed() {
        let text = refused("a: 1\nb: true\nc: ok\n");
        assert!(
            text.contains("test.yaml:1:") && text.contains("test.yaml:2:"),
            "{text}"
        );
        assert!(!text.contains("test.yaml:3:"), "{text}");
    }
}
