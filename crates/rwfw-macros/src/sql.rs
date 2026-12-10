//! `sql!("SELECT .. WHERE id = {id}")`: raw SQL whose captured variables go as bind parameters.
//!
//! The string is read here, when the code compiles: text, `{name}` (a value, or a nested `Sql`),
//! `{name:raw}` (a `&'static str` that goes into the text) and `{name:list}` (one parameter per
//! item). The expansion builds a `rwfw_core::sql::Sql`, which numbers the placeholders for the
//! backend when it runs. The guide is `docs/SQL.md`.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{LitStr, parse_macro_input};

/// One piece of the string, in order.
#[derive(Debug, PartialEq)]
pub(crate) enum Piece {
    Text(String),
    /// `{name}`: a value, or a nested `Sql`.
    Arg(Vec<String>),
    /// `{name:raw}`.
    Raw(Vec<String>),
    /// `{name:list}`, and whether `NOT IN (` comes right before it.
    List(Vec<String>, bool),
}

pub fn sql_impl(input: TokenStream) -> TokenStream {
    let literal = parse_macro_input!(input as LitStr);
    let pieces = match parse(&literal.value()) {
        Ok(pieces) => pieces,
        Err(problem) => {
            return syn::Error::new(literal.span(), problem)
                .to_compile_error()
                .into();
        }
    };
    let span = literal.span();
    let steps = pieces.iter().map(|piece| match piece {
        Piece::Text(text) => quote! { __rwfw_sql.__text(#text); },
        Piece::Arg(path) => {
            let path = expression(path, span);
            quote! { (#path).__rwfw_sql_arg(&mut __rwfw_sql); }
        }
        Piece::Raw(path) => {
            let path = expression(path, span);
            quote! { __rwfw_sql.__raw(#path); }
        }
        Piece::List(path, negated) => {
            let path = expression(path, span);
            quote! { (#path).__rwfw_sql_list(&mut __rwfw_sql, #negated); }
        }
    });
    quote! {
        {
            #[allow(unused_imports)]
            use ::rwfw_core::sql::__macro::{SqlFragment as _, SqlList as _, SqlValue as _};
            let mut __rwfw_sql = ::rwfw_core::sql::Sql::new();
            #(#steps)*
            __rwfw_sql
        }
    }
    .into()
}

/// `a.b.0` as an expression, its names spanned on the string so they resolve where it is written.
fn expression(path: &[String], span: Span) -> TokenStream2 {
    let mut segments = path.iter();
    let first = segments.next().expect("a path has a first name");
    let mut tokens = name(first, span);
    for segment in segments {
        let segment = if segment.chars().all(|c| c.is_ascii_digit()) {
            let index = syn::Index {
                index: segment.parse().expect("digits"),
                span,
            };
            quote! { #index }
        } else {
            name(segment, span)
        };
        tokens = quote! { #tokens.#segment };
    }
    tokens
}

fn name(segment: &str, span: Span) -> TokenStream2 {
    let ident = match segment.strip_prefix("r#") {
        Some(raw) => syn::Ident::new_raw(raw, span),
        None => syn::Ident::new(segment, span),
    };
    quote! { #ident }
}

/// Split the string into pieces, or say what is wrong with it.
pub(crate) fn parse(source: &str) -> Result<Vec<Piece>, String> {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                text.push('}');
            }
            '}' => return Err("sql!: unmatched `}`; write `}}` for a literal brace".into()),
            '{' => {
                let mut inner = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => inner.push(c),
                        None => {
                            return Err(
                                "sql!: unclosed `{`; write `{{` for a literal brace".into()
                            );
                        }
                    }
                }
                let (path, option) = match inner.split_once(':') {
                    Some((path, option)) => (path, Some(option)),
                    None => (inner.as_str(), None),
                };
                if path.is_empty() {
                    return Err("sql!: `{}` needs a name, such as `{id}`".into());
                }
                let written = path;
                let path = field_path(path).ok_or_else(|| {
                    format!(
                        "sql!: `{{{path}}}` is not a name or a field path; compute it in a \
                         `let` first"
                    )
                })?;
                let piece = match option {
                    None => Piece::Arg(path),
                    Some("raw") => Piece::Raw(path),
                    Some("list") => Piece::List(path, ends_with_not_in(&text)),
                    Some(other) => {
                        return Err(format!(
                            "sql!: `{{{written}:{other}}}`: the options are `{{{written}:raw}}` \
                             and `{{{written}:list}}`"
                        ));
                    }
                };
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                pieces.push(piece);
            }
            '$' if chars.peek().is_some_and(|next| next.is_ascii_digit()) => {
                let digits: String = std::iter::from_fn(|| chars.next_if(char::is_ascii_digit))
                    .collect();
                return Err(format!(
                    "sql!: `${digits}` in the text; capture the value with `{{name}}` instead"
                ));
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    Ok(pieces)
}

/// `a`, `a.b`, `self.0.c`, `r#type`: names joined by dots, the first one not a number.
fn field_path(path: &str) -> Option<Vec<String>> {
    let segments: Vec<String> = path.split('.').map(str::to_string).collect();
    let valid = segments.iter().enumerate().all(|(index, segment)| {
        let name = segment.strip_prefix("r#").unwrap_or(segment);
        let mut chars = name.chars();
        match chars.next() {
            Some(first) if first.is_ascii_digit() => {
                index > 0 && name == segment && name.chars().all(|c| c.is_ascii_digit())
            }
            Some(first) if first == '_' || first.is_alphabetic() => {
                chars.all(|c| c == '_' || c.is_alphanumeric()) && name != "_"
            }
            _ => false,
        }
    });
    valid.then_some(segments)
}

/// Whether the text ends with `NOT IN (`, in any case and spacing.
fn ends_with_not_in(text: &str) -> bool {
    let upper = text.to_uppercase();
    let Some(rest) = upper.trim_end().strip_suffix('(') else {
        return false;
    };
    let Some(rest) = rest.trim_end().strip_suffix("IN") else {
        return false;
    };
    if !rest.ends_with(char::is_whitespace) {
        return false;
    }
    let Some(rest) = rest.trim_end().strip_suffix("NOT") else {
        return false;
    };
    rest.is_empty() || rest.ends_with(|c: char| c.is_whitespace() || c == '(')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(path: &str) -> Vec<String> {
        path.split('.').map(str::to_string).collect()
    }

    #[test]
    fn values_raw_text_and_lists() {
        assert_eq!(
            parse("SELECT * FROM {table:raw} WHERE id = {conta.id} AND x IN ({ids:list})").unwrap(),
            [
                Piece::Text("SELECT * FROM ".into()),
                Piece::Raw(path("table")),
                Piece::Text(" WHERE id = ".into()),
                Piece::Arg(path("conta.id")),
                Piece::Text(" AND x IN (".into()),
                Piece::List(path("ids"), false),
                Piece::Text(")".into()),
            ]
        );
    }

    #[test]
    fn braces_and_casts() {
        assert_eq!(
            parse("SELECT '{{\"a\": 1}}'::jsonb, {dados}::jsonb, $$x$$").unwrap(),
            [
                Piece::Text("SELECT '{\"a\": 1}'::jsonb, ".into()),
                Piece::Arg(path("dados")),
                Piece::Text("::jsonb, $$x$$".into()),
            ]
        );
        assert_eq!(parse("").unwrap(), []);
        assert_eq!(
            parse("{self.0} {r#type}").unwrap(),
            [
                Piece::Arg(path("self.0")),
                Piece::Text(" ".into()),
                Piece::Arg(vec!["r#type".into()]),
            ]
        );
    }

    #[test]
    fn not_in_before_a_list() {
        for sql in [
            "id NOT IN ({ids:list})",
            "id not in({ids:list})",
            "id NOT\n  IN (  {ids:list})",
            "(NOT IN ({ids:list}))",
        ] {
            assert!(
                parse(sql)
                    .unwrap()
                    .iter()
                    .any(|piece| matches!(piece, Piece::List(_, true))),
                "{sql}"
            );
        }
        for sql in [
            "id IN ({ids:list})",
            "id CANNOT IN ({ids:list})",
            "id NOTIN ({ids:list})",
        ] {
            assert!(
                !parse(sql)
                    .unwrap()
                    .iter()
                    .any(|piece| matches!(piece, Piece::List(_, true))),
                "{sql}"
            );
        }
    }

    #[test]
    fn what_is_refused() {
        let error = |sql: &str| parse(sql).unwrap_err();
        assert_eq!(error("x = {}"), "sql!: `{}` needs a name, such as `{id}`");
        assert!(error("x = {usuario.nome()}").contains("is not a name or a field path"));
        assert!(error("x = {a + 1}").contains("is not a name or a field path"));
        assert!(error("x = {1}").contains("is not a name or a field path"));
        assert!(error("x = {a..b}").contains("is not a name or a field path"));
        assert_eq!(
            error("x = {a:foo}"),
            "sql!: `{a:foo}`: the options are `{a:raw}` and `{a:list}`"
        );
        assert!(error("x = {a").starts_with("sql!: unclosed `{`"));
        assert!(error("x = a}").starts_with("sql!: unmatched `}`"));
        assert_eq!(
            error("x = $1"),
            "sql!: `$1` in the text; capture the value with `{name}` instead"
        );
    }
}
