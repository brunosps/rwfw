//! Template filters rwfw adds to MiniJinja. `striptags` and `truncate` have the
//! semantics they have in Jinja2; the layout uses them for page metadata
//! (`docs/FRONTEND.md`, "Page metadata"). `duration_ms` turns `"10s"` into
//! milliseconds for `<x-poll>`. Any template can use them.

use minijinja::value::Kwargs;
use minijinja::{Error, ErrorKind, Value};

/// `{{ html | striptags }}`: removes comments and tags, joins runs of whitespace into
/// one space, then decodes HTML entities. The result is plain text, so autoescape
/// escapes it again on output: an entity that was in the input comes out once, not
/// twice. Undefined and none give an empty string.
pub fn striptags(value: &Value) -> String {
    if value.is_undefined() || value.is_none() {
        return String::new();
    }
    let text = match value.as_str() {
        Some(text) => text.to_string(),
        None => value.to_string(),
    };
    let stripped = strip_between(&strip_between(&text, "<!--", "-->"), "<", ">");
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    decode_entities(&collapsed)
}

/// `{{ link | local_path }}`: a path of the app as it is, `#` for anything else (another site,
/// `//host`, a scheme): for a link from data the template does not trust, such as a
/// notification's `data`.
pub fn local_path(value: &Value) -> Value {
    match value.as_str().and_then(crate::flash::local_path) {
        Some(path) => Value::from(path),
        None => Value::from("#"),
    }
}

/// `{{ text | truncate(length=255, killwords=false, end="...", leeway=5) }}`: a text
/// longer than `length + leeway` characters is cut so that, with `end`, it fits in
/// `length`. Without `killwords` the cut falls back to the last space. Counts
/// characters, not bytes. A safe string stays safe, as in Jinja2. `leeway` goes by
/// name only: MiniJinja filters take at most five parameters.
pub fn truncate(
    value: &Value,
    length: Option<usize>,
    killwords: Option<bool>,
    end: Option<String>,
    kwargs: Kwargs,
) -> Result<Value, Error> {
    let length = argument(length, &kwargs, "length")?.unwrap_or(255);
    let killwords = argument(killwords, &kwargs, "killwords")?.unwrap_or(false);
    let end = argument(end, &kwargs, "end")?.unwrap_or_else(|| "...".to_string());
    let leeway: usize = kwargs.get::<Option<usize>>("leeway")?.unwrap_or(5);
    kwargs.assert_all_used()?;

    let end_len = end.chars().count();
    if length < end_len {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("truncate: length must be at least {end_len}, the length of end"),
        ));
    }

    if value.is_undefined() || value.is_none() {
        return Ok(Value::from(""));
    }
    let text = match value.as_str() {
        Some(text) => text.to_string(),
        None => value.to_string(),
    };
    if text.chars().count() <= length + leeway {
        return Ok(value.clone());
    }

    let kept: String = text.chars().take(length - end_len).collect();
    let cut = if killwords {
        kept
    } else {
        match kept.rfind(' ') {
            Some(space) => kept[..space].to_string(),
            None => kept,
        }
    };
    let result = cut + &end;
    Ok(if value.is_safe() {
        Value::from_safe_string(result)
    } else {
        Value::from(result)
    })
}

/// `{{ "10s" | duration_ms }}` gives `10000`: a whole number followed by `ms`, `s` or
/// `m`. Anything else is a template error that shows the expected format, so a typo
/// in `<x-poll every="..">` breaks the page in development instead of polling at a
/// rate nobody chose. `duration_ms(min="1s")` also rejects a shorter duration.
pub fn duration_ms(value: &Value, kwargs: Kwargs) -> Result<u64, Error> {
    let min: Option<String> = kwargs.get("min")?;
    kwargs.assert_all_used()?;

    let ms = parse_duration(value)?;
    if let Some(min) = min {
        let min_ms = parse_duration(&Value::from(min.as_str()))?;
        if ms < min_ms {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("duration_ms: {value} is shorter than the minimum, {min}"),
            ));
        }
    }
    Ok(ms)
}

fn parse_duration(value: &Value) -> Result<u64, Error> {
    let invalid = || {
        Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "duration_ms: {} is not a duration; write a whole number and a unit, \
                 as in 500ms, 10s or 2m",
                if value.is_undefined() {
                    "an undefined value".to_string()
                } else {
                    format!("{value:?}")
                }
            ),
        )
    };
    let text = value.as_str().ok_or_else(invalid)?;
    let (number, factor) = if let Some(number) = text.strip_suffix("ms") {
        (number, 1)
    } else if let Some(number) = text.strip_suffix('s') {
        (number, 1_000)
    } else if let Some(number) = text.strip_suffix('m') {
        (number, 60_000)
    } else {
        return Err(invalid());
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(invalid)
}

/// A parameter given by position or by name, not both.
fn argument<T>(positional: Option<T>, kwargs: &Kwargs, name: &str) -> Result<Option<T>, Error>
where
    T: for<'a> minijinja::value::ArgType<'a, Output = T>,
{
    let named: Option<T> = kwargs.get(name)?;
    match (positional, named) {
        (Some(_), Some(_)) => Err(Error::new(
            ErrorKind::TooManyArguments,
            format!("truncate: `{name}` given by position and by name"),
        )),
        (positional, named) => Ok(positional.or(named)),
    }
}

/// Removes every `open … close` span, as markupsafe does: an `open` without its
/// `close` stays in the text.
fn strip_between(text: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        let Some(end) = rest[start..].find(close) else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[start + end + close.len()..];
    }
    out.push_str(rest);
    out
}

/// Decodes numeric entities and the named ones MiniJinja and HTML authors write.
/// An unknown or malformed entity stays as written.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest[1..]
            .find(';')
            .filter(|&semi| semi > 0 && semi <= 32)
            .and_then(|semi| entity(&rest[1..=semi]).map(|ch| (ch, semi + 2)));
        match decoded {
            Some((ch, consumed)) => {
                out.push(ch);
                rest = &rest[consumed..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        return char::from_u32(code).filter(|&ch| ch != '\0');
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        "middot" => '·',
        "laquo" => '«',
        "raquo" => '»',
        "ldquo" => '“',
        "rdquo" => '”',
        "lsquo" => '‘',
        "rsquo" => '’',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "larr" => '←',
        "rarr" => '→',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use minijinja::{Environment, context};

    fn env() -> Environment<'static> {
        let mut env = Environment::new();
        env.add_filter("striptags", super::striptags);
        env.add_filter("truncate", super::truncate);
        env.add_filter("duration_ms", super::duration_ms);
        env.add_filter("local_path", super::local_path);
        env
    }

    fn render(source: &str, ctx: minijinja::Value) -> String {
        let mut env = env();
        // `.html` turns autoescape on, as for the app's `.html.j2` templates.
        env.add_template_owned("t.html", source.to_string())
            .unwrap();
        env.get_template("t.html").unwrap().render(ctx).unwrap()
    }

    fn render_err(source: &str) -> String {
        let mut env = env();
        env.add_template_owned("t.html", source.to_string())
            .unwrap();
        env.get_template("t.html")
            .unwrap()
            .render(context! {})
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn striptags_removes_tags_and_comments_and_joins_whitespace() {
        let out = render(
            "{{ v | striptags }}",
            context! { v => "  <p>Hello <b>world</b></p>\n<!-- a <b>note</b> -->\n\n  again  " },
        );
        assert_eq!(out, "Hello world again");
    }

    #[test]
    fn striptags_keeps_an_unclosed_bracket() {
        let out = render("{{ v | striptags }}", context! { v => "a < b" });
        assert_eq!(out, "a &lt; b");
    }

    #[test]
    fn striptags_decodes_entities_so_autoescape_does_not_double_them() {
        // A captured block is already escaped; striptags gives the text back and
        // the output escapes it once.
        let out = render(
            "{% set b %}{{ v }}{% endset %}<meta content=\"{{ b | striptags }}\">",
            context! { v => "Tom & \"Jerry\" <3 it's" },
        );
        assert_eq!(
            out,
            "<meta content=\"Tom &amp; &quot;Jerry&quot; &lt;3 it&#x27;s\">"
        );
    }

    #[test]
    fn striptags_escapes_literal_quotes_written_in_the_template() {
        let out = render(
            "{% set b %}O \"melhor\"{% endset %}<meta content=\"{{ b | striptags }}\">",
            context! {},
        );
        assert_eq!(out, "<meta content=\"O &quot;melhor&quot;\">");
    }

    #[test]
    fn striptags_decodes_numeric_and_named_entities() {
        let out = super::striptags(&minijinja::Value::from(
            "&#233;t&#xE9; &hellip; &copy; &bogus; & &#0; &;",
        ));
        assert_eq!(out, "été … © &bogus; & &#0; &;");
    }

    #[test]
    fn striptags_of_nothing_is_empty() {
        let out = render(
            "[{{ missing | striptags }}][{{ none | striptags }}]",
            context! {},
        );
        assert_eq!(out, "[][]");
    }

    #[test]
    fn truncate_keeps_a_short_text() {
        let out = render("{{ v | truncate(10) }}", context! { v => "short" });
        assert_eq!(out, "short");
    }

    #[test]
    fn truncate_cuts_at_the_last_whole_word() {
        let out = render(
            "{{ v | truncate(9, leeway=0) }}",
            context! { v => "foo bar baz qux" },
        );
        // 9 - len("...") = 6 chars: "foo ba" -> "foo" + "..."
        assert_eq!(out, "foo...");
    }

    #[test]
    fn truncate_killwords_cuts_mid_word() {
        let out = render(
            "{{ v | truncate(9, true, leeway=0) }}",
            context! { v => "foo bar baz qux" },
        );
        assert_eq!(out, "foo ba...");
    }

    #[test]
    fn truncate_end_by_name() {
        let out = render(
            "{{ v | truncate(length=9, end=\"…\", leeway=0) }}",
            context! { v => "foo bar baz qux" },
        );
        assert_eq!(out, "foo bar…");
    }

    #[test]
    fn truncate_leeway_spares_a_text_just_over_length() {
        let text = "foo bar baz q"; // 13 chars
        assert_eq!(
            render("{{ v | truncate(9) }}", context! { v => text }),
            text
        );
        assert_eq!(
            render("{{ v | truncate(9, leeway=3) }}", context! { v => text }),
            "foo..."
        );
    }

    #[test]
    fn truncate_counts_characters_not_bytes() {
        let out = render(
            "{{ v | truncate(8, leeway=0) }}",
            context! { v => "ação é já ótima" },
        );
        // 8 - 3 = 5 chars: "ação " -> "ação" + "..."
        assert_eq!(out, "ação...");
    }

    #[test]
    fn truncate_without_spaces_keeps_the_prefix() {
        let out = render(
            "{{ v | truncate(6, leeway=0) }}",
            context! { v => "abcdefghij" },
        );
        assert_eq!(out, "abc...");
    }

    #[test]
    fn truncate_rejects_a_length_shorter_than_end() {
        let err = render_err("{{ \"abcdefghij\" | truncate(2) }}");
        assert!(err.contains("length must be at least 3"), "{err}");
    }

    #[test]
    fn truncate_rejects_a_parameter_given_twice() {
        let err = render_err("{{ \"abcdefghij\" | truncate(5, length=5) }}");
        assert!(err.contains("by position and by name"), "{err}");
    }

    #[test]
    fn truncate_after_striptags_for_a_description() {
        let out = render(
            "{{ v | striptags | truncate(20) }}",
            context! { v => "<p>Um texto <em>longo</em> sobre o framework rwfw.</p>" },
        );
        assert_eq!(out, "Um texto longo...");
    }

    #[test]
    fn duration_ms_reads_each_unit() {
        let out = render(
            "{{ '500ms' | duration_ms }} {{ '10s' | duration_ms }} {{ '2m' | duration_ms }}",
            context! {},
        );
        assert_eq!(out, "500 10000 120000");
    }

    #[test]
    fn duration_ms_rejects_what_is_not_a_duration() {
        for bad in [
            "'10'", "'fast'", "'1.5s'", "'-1s'", "' 10s'", "'s'", "10", "nothing",
        ] {
            let err = render_err(&format!("{{{{ {bad} | duration_ms }}}}"));
            assert!(err.contains("is not a duration"), "{bad}: {err}");
            assert!(err.contains("500ms, 10s or 2m"), "{bad}: {err}");
        }
    }

    #[test]
    fn duration_ms_enforces_the_minimum() {
        assert_eq!(
            render("{{ '1s' | duration_ms(min='1s') }}", context! {}),
            "1000"
        );
        let err = render_err("{{ '500ms' | duration_ms(min='1s') }}");
        assert!(err.contains("shorter than the minimum, 1s"), "{err}");
    }

    #[test]
    fn duration_ms_rejects_an_unknown_parameter() {
        let err = render_err("{{ '1s' | duration_ms(max='1m') }}");
        assert!(err.contains("max"), "{err}");
    }
}
