//! A statement without its values: what of a query may leave the process.
//!
//! One pass, by character, and no parser of SQL. Whenever the pass is not sure where a value
//! ends, the text stays behind and only the verb goes.

/// The most bytes of a text that goes out, the `…` of a cut one included.
const MAX_TEXT: usize = 2_000;
/// The most letters of a verb.
const MAX_VERB: usize = 16;
/// The statements whose text may go. The others name things that are the app's customers (`SET
/// LOCAL ROLE tenant_acme`, `NOTIFY`) and take no parameters: only their verb goes.
const WITH_TEXT: [&str; 5] = ["SELECT", "INSERT", "UPDATE", "DELETE", "WITH"];

/// A statement without its values.
pub(crate) struct Clean {
    /// `None` when there is any doubt.
    pub text: Option<String>,
    /// The first word in upper case, or `SQL`.
    pub verb: String,
    /// The table the statement names first.
    pub table: Option<String>,
}

/// `sqlite`: a text in double quotes is a value there when no column has its name.
pub(crate) fn clean(sql: &str, sqlite: bool) -> Clean {
    let mut out = Out {
        strict: sqlite,
        ..Out::default()
    };
    let sure = scan(&sql.chars().collect::<Vec<_>>(), &mut out).is_some();
    // Also from a scan that stopped: what is in `out` has no value in it.
    let verb = verb(&out.text);
    let sure = sure && WITH_TEXT.contains(&verb.as_str());
    let table = if sure { table(&out.text) } else { None };
    let text = sure.then(|| cut(out.text));
    Clean { text, verb, table }
}

/// The statement with a `?` for each value written in it, whole: what makes two of them the same.
/// It stays in the process, so the names in double quotes are kept.
pub(crate) fn shape(sql: &str) -> Option<String> {
    let mut out = Out::default();
    scan(&sql.chars().collect::<Vec<_>>(), &mut out)?;
    Some(out.text)
}

#[derive(Default)]
struct Out {
    text: String,
    /// Spaces and comments seen since the last thing written.
    space: bool,
    /// Where the identifier just written starts: a quote glued to it makes it a prefix.
    word: Option<usize>,
    /// Keep a name in double quotes only where a value cannot be.
    strict: bool,
}

impl Out {
    fn push(&mut self, piece: impl IntoIterator<Item = char>) {
        if self.space && !self.text.is_empty() {
            self.text.push(' ');
        }
        self.space = false;
        self.word = None;
        self.text.extend(piece);
    }

    fn gap(&mut self) {
        self.space = true;
        self.word = None;
    }

    /// Whether a name, and never a value, comes next: after a `.`, after the words that take a
    /// table or an alias, and in the list of columns of an `INSERT`.
    fn takes_a_name(&self) -> bool {
        let last = self.text.rsplit(' ').next().unwrap_or_default();
        if self.text.ends_with('.')
            || ["from", "into", "update", "join", "as", "set"]
                .iter()
                .any(|word| last.eq_ignore_ascii_case(word))
        {
            return true;
        }
        let Some((before, inside)) = self.text.rsplit_once('(') else {
            return false;
        };
        let mut words = before.trim_end().rsplit(' ');
        let (table, into) = (words.next(), words.next());
        table.is_some_and(|table| !table.is_empty())
            && into.is_some_and(|into| into.eq_ignore_ascii_case("into"))
            && !inside.contains(')')
            && matches!(inside.chars().next_back(), None | Some(','))
    }
}

fn starts_word(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (!c.is_ascii() && !c.is_whitespace() && !c.is_control())
}

fn in_word(c: char) -> bool {
    starts_word(c) || c.is_ascii_digit() || c == '$'
}

/// The first index from `from` where `keep` no longer holds.
fn skip(chars: &[char], from: usize, keep: impl Fn(char) -> bool) -> usize {
    let mut i = from;
    while i < chars.len() && keep(chars[i]) {
        i += 1;
    }
    i
}

/// The index after the quote that closes the one before `from`. A doubled quote is inside.
fn close(chars: &[char], from: usize, quote: char, backslash: bool) -> Option<usize> {
    let mut i = from;
    while i < chars.len() {
        if backslash && chars[i] == '\\' {
            i += 2;
        } else if chars[i] != quote {
            i += 1;
        } else if chars.get(i + 1) == Some(&quote) {
            i += 2;
        } else {
            return Some(i + 1);
        }
    }
    None
}

/// The index after the block comment that opens at `from`. Comments nest.
fn comment(chars: &[char], from: usize) -> Option<usize> {
    let mut depth = 0_u32;
    let mut i = from;
    while i + 1 < chars.len() {
        match (chars[i], chars[i + 1]) {
            ('/', '*') => depth += 1,
            ('*', '/') => depth -= 1,
            _ => {
                i += 1;
                continue;
            }
        }
        i += 2;
        if depth == 0 {
            return Some(i);
        }
    }
    None
}

/// The index after the number that starts at `from`: `12`, `1.5`, `1e-5`, `0xFF`, `1_000`.
fn number(chars: &[char], from: usize) -> usize {
    let hex = chars[from] == '0' && matches!(chars.get(from + 1), Some('x' | 'X'));
    let mut i = from + 1;
    while i < chars.len() {
        let c = chars[i];
        let exponent_sign = !hex && matches!(c, '+' | '-') && matches!(chars[i - 1], 'e' | 'E');
        if !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || exponent_sign) {
            break;
        }
        i += 1;
    }
    i
}

/// A dollar quote that opens at `from`: the index after it, `Some(None)` when `from` opens
/// none, `None` when it never closes.
fn dollar(chars: &[char], from: usize) -> Option<Option<usize>> {
    let tag_end = match chars.get(from + 1) {
        Some(&c) if starts_word(c) => skip(chars, from + 2, |c| in_word(c) && c != '$'),
        _ => from + 1,
    };
    if chars.get(tag_end) != Some(&'$') {
        return Some(None);
    }
    let delimiter = &chars[from..=tag_end];
    chars[tag_end + 1..]
        .windows(delimiter.len())
        .position(|window| window == delimiter)
        .map(|at| Some(tag_end + 1 + at + delimiter.len()))
}

/// Write `chars` to `out` without their values; `None` when not sure.
fn scan(chars: &[char], out: &mut Out) -> Option<()> {
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let digit_next = next.is_some_and(|c| c.is_ascii_digit());
        if c.is_whitespace() {
            out.gap();
            i += 1;
        } else if c.is_control() || c == '\\' {
            // No SQL has a `\` outside a text: one here says the quotes were read wrong (an
            // `E'..'` that goes on in another line, `standard_conforming_strings` off).
            return None;
        } else if c == '-' && next == Some('-') {
            i = skip(chars, i, |c| c != '\n' && c != '\r');
            out.gap();
        } else if c == '/' && next == Some('*') {
            i = comment(chars, i)?;
            out.gap();
        } else if c == '\'' {
            let mut backslash = false;
            if let Some(start) = out.word.take() {
                backslash = out.text[start..].eq_ignore_ascii_case("e");
                out.text.truncate(start);
            }
            i = close(chars, i + 1, '\'', backslash)?;
            out.push(['?']);
        } else if c == '"' || c == '`' {
            let end = close(chars, i + 1, c, false)?;
            // SQLite takes a text in double quotes: only what looks like a name stays, and there
            // only where a name has to be.
            let inside = &chars[i + 1..end - 1];
            let place = !out.strict || chars.get(end) == Some(&'.') || out.takes_a_name();
            let name = place
                && !inside.is_empty()
                && inside
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$');
            if name {
                out.push(chars[i..end].iter().copied());
            } else {
                out.push(['?']);
            }
            i = end;
        } else if c == '$' && !digit_next {
            match dollar(chars, i)? {
                Some(end) => {
                    out.push(['?']);
                    i = end;
                }
                None => {
                    out.push(['$']);
                    i += 1;
                }
            }
        } else if c == '$' || (c == '?' && digit_next) {
            // A parameter: `$1`, `?1`.
            let end = skip(chars, i + 1, |c| c.is_ascii_digit());
            out.push(chars[i..end].iter().copied());
            i = end;
        } else if c.is_ascii_digit() || (c == '.' && digit_next) {
            i = number(chars, i);
            out.push(['?']);
        } else if starts_word(c) {
            let end = skip(chars, i + 1, in_word);
            // `U&'..'`: the prefix has a character that is not of a word.
            if end == i + 1
                && matches!(c, 'u' | 'U')
                && chars.get(end) == Some(&'&')
                && chars.get(end + 1) == Some(&'\'')
            {
                i = end + 1;
                continue;
            }
            out.push([]);
            let start = out.text.len();
            out.text.extend(&chars[i..end]);
            out.word = Some(start);
            i = end;
        } else {
            out.push([c]);
            i += 1;
        }
    }
    Some(())
}

fn verb(text: &str) -> String {
    let verb: String = text
        .trim_start_matches(['(', ' '])
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .take(MAX_VERB)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if verb.is_empty() {
        "SQL".to_string()
    } else {
        verb
    }
}

/// The words and marks of a clean text; `schema.table`, quoted or not, is one word.
fn tokens(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut rest = text.trim_start();
    while let Some(first) = rest.chars().next() {
        let end = if starts_word(first) || first == '"' || first == '`' {
            // A quote opens a part of a name only at the start or after a `.`: in `from"t"`
            // the word ends at it.
            let (mut quote, mut previous) = (None, '.');
            rest.find(|c: char| {
                let ends = match quote {
                    Some(open) => {
                        if c == open {
                            quote = None;
                        }
                        false
                    }
                    None if (c == '"' || c == '`') && previous == '.' => {
                        quote = Some(c);
                        false
                    }
                    None => !(in_word(c) || c == '.'),
                };
                previous = c;
                ends
            })
            .unwrap_or(rest.len())
        } else {
            first.len_utf8()
        };
        tokens.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    tokens
}

fn table(text: &str) -> Option<String> {
    let mut tokens = tokens(text).into_iter();
    tokens.find(|token| {
        ["from", "into", "update", "join"]
            .iter()
            .any(|keyword| token.eq_ignore_ascii_case(keyword))
    })?;
    let mut name = tokens.next()?;
    if name.eq_ignore_ascii_case("only") {
        name = tokens.next()?;
    }
    let first = name.chars().next()?;
    // A name that ends in `.` had a part that became `?`.
    if !(starts_word(first) || first == '"' || first == '`') || name.ends_with('.') {
        return None;
    }
    let name = name.replace(['"', '`'], "");
    Some(match name.strip_prefix("public.") {
        Some(rest) => rest.to_string(),
        None => name,
    })
}

fn cut(mut text: String) -> String {
    if text.len() > MAX_TEXT {
        let mut end = MAX_TEXT - '…'.len_utf8();
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_leave_the_text() {
        let cases = [
            ("  SELECT \n\t a  FROM   t  ", "SELECT a FROM t"),
            ("SELECT 'abc', 'it''s', ''", "SELECT ?, ?, ?"),
            (
                "SELECT E'a\\'b', e'\\\\', B'01', X'ff', N'x'",
                "SELECT ?, ?, ?, ?, ?",
            ),
            ("SELECT 'a\\', b", "SELECT ?, b"),
            ("SELECT U&'d\\0061t', u&'x'", "SELECT ?, ?"),
            ("SELECT _utf8'x'", "SELECT ?"),
            (
                r#"SELECT "name", `col_1$` FROM "t""#,
                r#"SELECT "name", `col_1$` FROM "t""#,
            ),
            (r#"SELECT "a b", "a""b", "", `a-b`"#, "SELECT ?, ?, ?, ?"),
            (
                "WHERE id = $1 AND x = ?2 AND y = ?",
                "WHERE id = $1 AND x = ?2 AND y = ?",
            ),
            ("SELECT $$a'b$$, $tag$ $$ $tag$, $é$x$é$", "SELECT ?, ?, ?"),
            ("SELECT $name", "SELECT $name"),
            (
                "SELECT 1, 2.5, .5, 1e-5, 1E+5, 0xFF, 1_000",
                "SELECT ?, ?, ?, ?, ?, ?, ?",
            ),
            ("SELECT 0xE-1, a-1, (3)", "SELECT ?-?, a-?, (?)"),
            (
                "SELECT table_2, t2.c3, é1, a$1 FROM s.t_9",
                "SELECT table_2, t2.c3, é1, a$1 FROM s.t_9",
            ),
            ("SELECT a -- secret\nFROM t -- secret", "SELECT a FROM t"),
            ("SELECT/* a /* nested */ secret */a", "SELECT a"),
            ("SELECT a - b / c", "SELECT a - b / c"),
        ];
        for (sql, text) in cases {
            assert_eq!(shape(sql).as_deref(), Some(text), "{sql}");
        }
    }

    #[test]
    fn on_sqlite_a_text_in_double_quotes_is_a_value() {
        for (sql, text) in [
            (
                r#"SELECT nome FROM t WHERE cpf IN ("secret", "secret")"#,
                "SELECT nome FROM t WHERE cpf IN (?, ?)",
            ),
            (
                r#"INSERT INTO t (cpf, "nome") VALUES ("secret", "secret")"#,
                r#"INSERT INTO t (cpf, "nome") VALUES (?, ?)"#,
            ),
            (
                r#"INSERT INTO "t" ("a", "b") VALUES (?, ?) RETURNING "a""#,
                r#"INSERT INTO "t" ("a", "b") VALUES (?, ?) RETURNING ?"#,
            ),
            (
                r#"SELECT "t"."id" AS "x" FROM "t" JOIN "u" ON "t"."id" = "u"."id" WHERE a BETWEEN "secret" AND "secret""#,
                r#"SELECT "t"."id" AS "x" FROM "t" JOIN "u" ON "t"."id" = "u"."id" WHERE a BETWEEN ? AND ?"#,
            ),
            (
                r#"UPDATE "t" SET "a" = "secret" WHERE b = ("secret") OR b IS "secret""#,
                r#"UPDATE "t" SET "a" = ? WHERE b = (?) OR b IS ?"#,
            ),
            (
                r#"SELECT lower("secret"), CASE WHEN a THEN "secret" END"#,
                "SELECT lower(?), CASE WHEN a THEN ? END",
            ),
        ] {
            assert_eq!(clean(sql, true).text.as_deref(), Some(text), "{sql}");
            // Elsewhere what is in double quotes is a name, and stays.
            assert_eq!(clean(sql, false).text.as_deref(), Some(sql), "{sql}");
        }
    }

    #[test]
    fn a_statement_that_names_a_customer_goes_by_its_verb() {
        for (sql, verb) in [
            ("SET LOCAL ROLE tenant_acme", "SET"),
            (r#"SET LOCAL search_path TO "acme""#, "SET"),
            ("NOTIFY canal_acme, 'x'", "NOTIFY"),
            ("CREATE SCHEMA acme", "CREATE"),
        ] {
            let clean = clean(sql, false);
            assert_eq!((clean.text, clean.table), (None, None), "{sql}");
            assert_eq!(clean.verb, verb, "{sql}");
        }
    }

    #[test]
    fn a_doubt_keeps_the_text_behind() {
        for sql in [
            "SELECT 'abc",
            "SELECT E'abc\\'",
            "SELECT \"abc",
            "SELECT `abc",
            "SELECT $$abc",
            "SELECT $x$abc$y$",
            "SELECT /* abc",
            "SELECT /* /* abc */",
            "SELECT a\u{0}",
            // Balanced quotes, read wrong: the text goes on in the next line with its escapes.
            "SELECT E'a'\n'b\\' secret \\'c'",
            "SELECT 'it\\'s secret', 'it\\'s'",
            "SELECT \u{7} a",
        ] {
            let clean = clean(sql, false);
            assert_eq!(clean.text, None, "{sql:?}");
            assert_eq!(clean.table, None, "{sql:?}");
            assert_eq!(clean.verb, "SELECT", "{sql:?}");
        }
    }

    #[test]
    fn a_statement_cut_anywhere_never_shows_a_value() {
        let sql =
            "SELECT 'segredo', E'a\\'segredo', $x$segredo$x$, \"segredo x\" FROM t -- segredo";
        let ends = sql.char_indices().map(|(at, _)| at).chain([sql.len()]);
        for end in ends {
            let text = clean(&sql[..end], false).text;
            assert!(
                !text.as_deref().unwrap_or_default().contains("segredo"),
                "{}: {text:?}",
                &sql[..end]
            );
        }
        let text = clean(sql, false).text;
        assert_eq!(text.as_deref(), Some("SELECT ?, ?, ?, ? FROM t"));
    }

    #[test]
    fn the_verb_is_the_first_word() {
        for (sql, verb) in [
            ("select 1", "SELECT"),
            ("  /* c */ WITH x AS (SELECT 1) SELECT 1", "WITH"),
            ("(SELECT 1) UNION (SELECT 2)", "SELECT"),
            ("abcdefghijklmnopqrst", "ABCDEFGHIJKLMNOP"),
            ("'x'", "SQL"),
            ("", "SQL"),
        ] {
            assert_eq!(clean(sql, false).verb, verb, "{sql}");
        }
    }

    #[test]
    fn the_table_is_the_first_one_named() {
        for (sql, table) in [
            (r#"SELECT "a"."id" FROM "a" JOIN "b""#, Some("a")),
            (
                r#"INSERT INTO "public"."users" ("x") VALUES ($1)"#,
                Some("users"),
            ),
            ("UPDATE ONLY audit.entries SET a = 1", Some("audit.entries")),
            ("DELETE FROM public.t", Some("t")),
            ("select * from`t`", Some("t")),
            (r#"SELECT "from" FROM t"#, Some("t")),
            ("SELECT * FROM (SELECT 1) x", None),
            ("SELECT * FROM 'file'", None),
            (r#"SELECT * FROM "public"."a b""#, None),
            ("SELECT 1", None),
        ] {
            assert_eq!(clean(sql, false).table.as_deref(), table, "{sql}");
        }
    }

    #[test]
    fn a_long_text_is_cut_between_characters() {
        // rwfw: raw sql: a text to cut, never executed.
        let sql = format!("SELECT {} FROM t", "é, ".repeat(1_000));
        let text = clean(&sql, false).text.unwrap();
        assert!(text.len() <= MAX_TEXT && text.len() > MAX_TEXT - 6);
        assert!(text.ends_with('…'));
        assert_eq!(clean(&sql, false).table.as_deref(), Some("t"));
    }
}
