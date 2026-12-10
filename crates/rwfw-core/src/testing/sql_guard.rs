//! [`assert_sql_is_bound`]: a test that fails where code builds SQL from text and a value
//! instead of `sql!`.
//!
//! It reads the `.rs` files of every `src/` under a folder, the code only (not strings or
//! comments), and finds:
//!
//! - `escape_sql(`, the framework's old escaper or an app's copy;
//! - a `format!` whose string has SQL (`SELECT `, `INSERT INTO`, `UPDATE `, `DELETE FROM`,
//!   ` WHERE `, ` VALUES`) and something put in it (`{}`, `{name}`); `{{` does not count.
//!
//! A `// rwfw: raw sql: <reason>` comment lets the statement after it through, up to its `;`.
//! The reason is required. The guide is `docs/SQL.md`.

use std::path::{Path, PathBuf};

/// The comment that lets the next statement build its SQL as text.
const MARK: &str = "rwfw: raw sql:";

/// Words that make the string of a `format!` SQL.
const KEYWORDS: [&str; 6] = [
    "SELECT ",
    "INSERT INTO",
    "UPDATE ",
    "DELETE FROM",
    " WHERE ",
    " VALUES",
];

/// Fail, with file and line, where the `.rs` files of every `src/` under `root` build SQL from
/// text and a value. Folders named `target` or `node_modules`, and hidden ones, are skipped.
///
/// ```ignore
/// // crates/app/tests/sql_guard.rs
/// #[test]
/// fn sql_takes_values_as_parameters() {
///     rwfw_core::testing::assert_sql_is_bound(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
/// }
/// ```
#[track_caller]
pub fn assert_sql_is_bound(root: impl AsRef<Path>) {
    let root = root.as_ref();
    let mut files = Vec::new();
    collect(root, false, &mut files)
        .unwrap_or_else(|error| panic!("assert_sql_is_bound: reading {}: {error}", root.display()));
    assert!(
        !files.is_empty(),
        "assert_sql_is_bound: no .rs file in a src/ folder under {}; is the path right?",
        root.display()
    );
    files.sort();
    let mut findings = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file).unwrap_or_else(|error| {
            panic!("assert_sql_is_bound: reading {}: {error}", file.display())
        });
        let shown = file
            .strip_prefix(root)
            .unwrap_or(file)
            .display()
            .to_string();
        findings.extend(
            scan(&source)
                .into_iter()
                .map(|(line, problem)| format!("{shown}:{line}: {problem}")),
        );
    }
    assert!(
        findings.is_empty(),
        "assert_sql_is_bound: {} place(s) build SQL from text and a value:\n{}",
        findings.len(),
        findings.join("\n")
    );
}

/// The `.rs` files under `dir`, counting only those inside a folder named `src`.
fn collect(dir: &Path, in_src: bool, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            collect(&path, in_src || name == "src", files)?;
        } else if kind.is_file() && in_src && name.ends_with(".rs") {
            files.push(path);
        }
    }
    Ok(())
}

const FORMAT_PROBLEM: &str = "SQL built with format! and a value; use sql! (docs/SQL.md), or mark \
                              it with `// rwfw: raw sql: <reason>`";
const ESCAPE_PROBLEM: &str = "escape_sql puts a value in the SQL text; use sql! (docs/SQL.md), or \
                              mark it with `// rwfw: raw sql: <reason>`";
const REASON_PROBLEM: &str = "`// rwfw: raw sql:` needs a reason after the colon";

/// What is wrong in one file, by line (from 1).
pub(crate) fn scan(source: &str) -> Vec<(usize, &'static str)> {
    let lexed = lex(source);
    let mut excused: Vec<(usize, usize)> = Vec::new();
    let mut problems = Vec::new();
    for (line, text) in &lexed.comments {
        let Some(at) = text.find(MARK) else {
            continue;
        };
        if text[at + MARK.len()..].trim().is_empty() {
            problems.push((*line, REASON_PROBLEM));
            continue;
        }
        let end = source
            .lines()
            .enumerate()
            .skip(*line)
            .find(|(_, text)| text.trim_end().ends_with(';'))
            .map_or(usize::MAX, |(index, _)| index + 1);
        excused.push((*line + 1, end));
    }
    let is_excused = |line: usize| {
        excused
            .iter()
            .any(|(from, to)| (*from..=*to).contains(&line))
    };
    for (line, call) in &lexed.calls {
        let problem = match call {
            Call::Escape => Some(ESCAPE_PROBLEM),
            Call::Format(text) if is_sql(text) && interpolates(text) => Some(FORMAT_PROBLEM),
            Call::Format(_) => None,
        };
        if let Some(problem) = problem
            && !is_excused(*line)
        {
            problems.push((*line, problem));
        }
    }
    problems.sort();
    problems
}

/// Whether the string of a `format!` has SQL, with its line breaks and `\` continuations read as
/// spaces.
fn is_sql(text: &str) -> bool {
    let text = text
        .replace("\\n", " ")
        .replace("\\t", " ")
        .replace('\\', " ");
    let flat = format!(
        " {} ",
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    KEYWORDS.iter().any(|keyword| flat.contains(keyword))
}

/// Whether the string puts something in: a `{` that is not `{{`.
fn interpolates(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            if chars.peek() == Some(&'{') {
                chars.next();
            } else {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, PartialEq)]
enum Call {
    /// `escape_sql(` in code.
    Escape,
    /// `format!(` in code, with its first string.
    Format(String),
}

#[derive(Default)]
struct Lexed {
    /// Each `//` comment, with its line.
    comments: Vec<(usize, String)>,
    calls: Vec<(usize, Call)>,
}

/// Read the code apart from strings and comments, enough to find the calls above and the
/// comments; a line count goes along.
fn lex(source: &str) -> Lexed {
    let chars: Vec<char> = source.chars().collect();
    let mut lexed = Lexed::default();
    let mut line = 1;
    let mut i = 0;
    let at = |i: usize, word: &str| {
        word.chars()
            .enumerate()
            .all(|(offset, c)| chars.get(i + offset) == Some(&c))
    };
    let ident = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_');
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if at(i, "//") {
            let start = i;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            lexed
                .comments
                .push((line, chars[start..i].iter().collect()));
        } else if at(i, "/*") {
            let mut depth = 0;
            while i < chars.len() {
                if at(i, "/*") {
                    depth += 1;
                    i += 2;
                } else if at(i, "*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if chars[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
        } else if let Some((_, end, lines)) = string_at(
            &chars,
            i,
            ident(i.checked_sub(1).and_then(|p| chars.get(p))),
        ) {
            line += lines;
            i = end;
        } else if c == '\'' {
            // A char literal ('x', '\n', '"'), or a lifetime ('a), which has no closing quote.
            if chars.get(i + 1) == Some(&'\\') {
                i += 2;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if chars.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                i += 1;
            }
        } else if !ident(i.checked_sub(1).and_then(|p| chars.get(p))) && at(i, "escape_sql(") {
            lexed.calls.push((line, Call::Escape));
            i += "escape_sql(".len();
        } else if !ident(i.checked_sub(1).and_then(|p| chars.get(p))) && at(i, "format!(") {
            let call_line = line;
            i += "format!(".len();
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if let Some((text, _, _)) = string_at(&chars, j, false) {
                lexed.calls.push((call_line, Call::Format(text)));
            }
        } else {
            i += 1;
        }
    }
    lexed
}

/// The string literal starting at `i`, if one does: its text, where it ends, and how many line
/// breaks it has. `"..."`, `r"..."`, `r#"..."#`, and their `b` forms. `after_ident` says the
/// character before is part of a name, so an `r` there is not a raw string.
fn string_at(chars: &[char], i: usize, after_ident: bool) -> Option<(String, usize, usize)> {
    let mut j = i;
    if !after_ident && chars.get(j) == Some(&'b') {
        j += 1;
    }
    let raw = !after_ident && chars.get(j) == Some(&'r');
    if raw {
        j += 1;
        let mut hashes = 0;
        while chars.get(j) == Some(&'#') {
            hashes += 1;
            j += 1;
        }
        if chars.get(j) != Some(&'"') {
            return None;
        }
        j += 1;
        let start = j;
        while j < chars.len() {
            if chars[j] == '"' && (1..=hashes).all(|k| chars.get(j + k) == Some(&'#')) {
                let text: String = chars[start..j].iter().collect();
                let lines = text.matches('\n').count();
                return Some((text, j + 1 + hashes, lines));
            }
            j += 1;
        }
        return Some((chars[start..].iter().collect(), chars.len(), 0));
    }
    if j > i && after_ident {
        return None;
    }
    if chars.get(j) != Some(&'"') {
        return None;
    }
    j += 1;
    let start = j;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '"' => {
                let text: String = chars[start..j].iter().collect();
                let lines = text.matches('\n').count();
                return Some((text, j + 1, lines));
            }
            _ => j += 1,
        }
    }
    Some((chars[start..].iter().collect(), chars.len(), 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(source: &str) -> Vec<usize> {
        scan(source).into_iter().map(|(line, _)| line).collect()
    }

    #[test]
    fn sql_formatted_with_a_value_is_found() {
        let source =
            "fn a(id: &str) -> String {\n    format!(\"SELECT * FROM t WHERE id = '{id}'\")\n}\n";
        assert_eq!(scan(source), [(2, FORMAT_PROBLEM)]);
        // Built first, run later; a continuation and a raw string.
        let source = "let sql = format!(\n    \"DELETE FROM t \\\n     WHERE id = {}\",\n    id\n);\nlet other = format!(r#\"UPDATE t SET a = '{a}'\"#);\n";
        assert_eq!(lines(source), [1, 6]);
        assert_eq!(
            lines("let s = format!(\"INSERT INTO t VALUES ({})\", x);"),
            [1]
        );
    }

    #[test]
    fn what_is_not_sql_or_puts_nothing_in_passes() {
        for source in [
            "let s = format!(\"SELECT 1\");",
            "let s = format!(\"Failed to update {name}\");",
            "let s = format!(\"SELECT '{{\\\"a\\\": 1}}'::jsonb\");",
            "let s = format!(\"CREATE DATABASE {}\", quote(name));",
            "let s = sql!(\"SELECT * FROM t WHERE id = {id}\");",
            "let s = \"format!(\\\"SELECT * FROM t WHERE id = {}\\\", id)\";",
            "// format!(\"SELECT * FROM t WHERE id = {}\", id)",
            "/* format!(\"SELECT * FROM t WHERE id = {}\", id) */",
            "let quote = '\"'; let s = sql!(\"SELECT 1\");",
            "fn f<'a>(x: &'a str) -> String { reformat!(\"SELECT * WHERE a = {}\", x) }",
        ] {
            assert!(scan(source).is_empty(), "{source}: {:?}", scan(source));
        }
    }

    #[test]
    fn escape_sql_is_found_in_code_only() {
        assert_eq!(
            scan("let a = escape_sql(&name);\n// escape_sql(&old)\nlet b = \"escape_sql(\";"),
            [(1, ESCAPE_PROBLEM)]
        );
        assert!(scan("let a = my_escape_sql(&name);").is_empty());
    }

    #[test]
    fn the_comment_lets_one_statement_through_with_a_reason() {
        let source = "\
// rwfw: raw sql: DDL takes no parameter; the name is generated.
db.execute_unprepared(&format!(
    \"DELETE FROM {} WHERE true\",
    quote(name)
))
.await?;
let again = format!(\"DELETE FROM {} WHERE true\", name);
";
        assert_eq!(lines(source), [7]);
        let source = "// rwfw: raw sql:\nlet s = format!(\"SELECT * FROM {t} WHERE a = 1\");";
        assert_eq!(scan(source), [(1, REASON_PROBLEM), (2, FORMAT_PROBLEM)]);
        // The reason may go on over more comment lines.
        let source = "// rwfw: raw sql: a long reason that goes\n// on here.\nlet s = format!(\"SELECT * FROM {t}\");";
        assert!(scan(source).is_empty());
    }

    #[test]
    fn the_files_under_src_are_read_and_named() {
        let root = std::env::temp_dir().join(format!("rwfw-sql-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("crates/app/src/lib.rs", "pub fn ok() {}\n");
        write(
            "crates/modules/shop/src/repo/mod.rs",
            "fn f(id: &str) -> String {\n    format!(\"SELECT * FROM t WHERE id = '{id}'\")\n}\n",
        );
        write("crates/app/tests/skip.rs", "let s = escape_sql(&x);");
        write("target/debug/build/src/skip.rs", "let s = escape_sql(&x);");
        write(".hidden/src/skip.rs", "let s = escape_sql(&x);");

        let failure =
            std::panic::catch_unwind(|| assert_sql_is_bound(&root)).expect_err("one finding");
        let message = failure
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(
            message.contains("1 place(s)")
                && message
                    .contains("crates/modules/shop/src/repo/mod.rs:2: SQL built with format!"),
            "{message}"
        );
        std::fs::remove_dir_all(&root).unwrap();

        let empty = std::panic::catch_unwind(|| assert_sql_is_bound(root.join("nowhere")));
        assert!(empty.is_err());
    }
}
