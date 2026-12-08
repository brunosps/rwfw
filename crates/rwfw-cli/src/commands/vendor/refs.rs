//! Where the app names its vendored files: the templates and the JS of `web/assets`, in the app's
//! `web/` folder and in each module's (`crates/modules/*/web`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The folders that hold templates and assets: `web` first, then each module's `web/`.
pub fn web_roots(web: &Path) -> Vec<PathBuf> {
    let mut roots = vec![web.to_path_buf()];
    if let Ok(modules) = std::fs::read_dir("crates/modules") {
        let mut found: Vec<PathBuf> = modules
            .flatten()
            .map(|module| module.path().join("web"))
            .filter(|path| path.is_dir())
            .collect();
        found.sort();
        roots.extend(found.into_iter().filter(|path| path != web));
    }
    roots
}

/// The templates (`templates/**/*.j2`) and scripts (`assets/**/*.js`, `*.mjs`) under `roots`.
pub fn reference_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        collect(&root.join("templates"), &["j2"], &mut files);
        collect(&root.join("assets"), &["js", "mjs"], &mut files);
    }
    files
}

fn collect(dir: &Path, extensions: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect(&path, extensions, out);
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| extensions.contains(&ext))
        {
            out.push(path);
        }
    }
}

/// Whether one of the templates in `files` calls `importmap(`: then the app imports a vendored
/// package by its name.
pub fn uses_import_map(files: &[PathBuf]) -> bool {
    files
        .iter()
        .filter(|file| file.extension().is_some_and(|ext| ext == "j2"))
        .filter_map(|file| std::fs::read_to_string(file).ok())
        .any(|text| text.contains("importmap("))
}

/// Replace each `(old, new)` text in `files`. Returns the files that changed.
pub fn replace_in(files: &[PathBuf], replacements: &[(String, String)]) -> Result<Vec<PathBuf>> {
    let mut changed = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        let mut updated = text.clone();
        for (old, new) in replacements {
            if old != new {
                updated = updated.replace(old.as_str(), new);
            }
        }
        if updated != text {
            std::fs::write(file, updated)
                .with_context(|| format!("could not write {}", file.display()))?;
            changed.push(file.clone());
        }
    }
    Ok(changed)
}

/// The files that still contain one of `needles`, with the needle found.
pub fn mentions(files: &[PathBuf], needles: &[String]) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        for needle in needles {
            if text.contains(needle.as_str()) {
                found.push((file.clone(), needle.clone()));
            }
        }
    }
    found
}

/// A `<link>` or `<script>` with an `integrity` attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityRef {
    /// 1-based line of the tag.
    pub line: usize,
    /// The `href` or `src`, as written.
    pub url: String,
    pub integrity: String,
}

/// Every `<link …>` and `<script …>` in `text` that has both a URL and an `integrity`.
pub fn integrity_refs(text: &str) -> Vec<IntegrityRef> {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut refs = Vec::new();
    let mut at = 0;
    while let Some(offset) = lower[at..].find('<') {
        let start = at + offset;
        at = start + 1;
        let tag = if lower[start + 1..].starts_with("link") {
            "link"
        } else if lower[start + 1..].starts_with("script") {
            "script"
        } else {
            continue;
        };
        let after = start + 1 + tag.len();
        if !bytes
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
        {
            continue;
        }
        let end = tag_end(bytes, after);
        let attributes = attributes(&text[after..end]);
        at = end;
        let url_name = if tag == "link" { "href" } else { "src" };
        let url = attributes.iter().find(|(name, _)| name == url_name);
        let integrity = attributes.iter().find(|(name, _)| name == "integrity");
        if let (Some((_, url)), Some((_, integrity))) = (url, integrity) {
            refs.push(IntegrityRef {
                line: text[..start].matches('\n').count() + 1,
                url: url.clone(),
                integrity: integrity.clone(),
            });
        }
    }
    refs
}

/// The `>` that closes a tag, outside quotes and `{{ }}`.
fn tag_end(bytes: &[u8], mut at: usize) -> usize {
    let mut quote = None;
    while at < bytes.len() {
        match (quote, bytes[at]) {
            (None, b'"' | b'\'') => quote = Some(bytes[at]),
            (Some(q), b) if b == q => quote = None,
            (None, b'{') if bytes.get(at + 1) == Some(&b'{') => {
                at = find(bytes, at + 2, b"}}").map_or(bytes.len(), |end| end + 1);
            }
            (None, b'>') => return at,
            _ => {}
        }
        at += 1;
    }
    bytes.len()
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

/// `name="value"` pairs of a tag, lowercase names; bare attributes have an empty value.
fn attributes(text: &str) -> Vec<(String, String)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_whitespace() || bytes[at] == b'/' {
            at += 1;
            continue;
        }
        if bytes[at..].starts_with(b"{{") || bytes[at..].starts_with(b"{%") {
            let close = if bytes[at + 1] == b'{' { b"}}" } else { b"%}" };
            at = find(bytes, at + 2, close).map_or(bytes.len(), |end| end + 2);
            continue;
        }
        let name_start = at;
        while at < bytes.len()
            && !bytes[at].is_ascii_whitespace()
            && !matches!(bytes[at], b'=' | b'/' | b'>')
        {
            at += 1;
        }
        let name = text[name_start..at].to_ascii_lowercase();
        let mut value = String::new();
        if bytes.get(at) == Some(&b'=') {
            at += 1;
            match bytes.get(at) {
                Some(&quote @ (b'"' | b'\'')) => {
                    let end = text[at + 1..]
                        .find(quote as char)
                        .map_or(bytes.len(), |len| at + 1 + len);
                    value = text[at + 1..end].to_string();
                    at = end + 1;
                }
                _ => {
                    let start = at;
                    while at < bytes.len() && !bytes[at].is_ascii_whitespace() {
                        at += 1;
                    }
                    value = text[start..at].to_string();
                }
            }
        }
        if !name.is_empty() {
            out.push((name, value));
        }
    }
    out
}

/// The vendored file a URL names: `vendor/turbo.min.js` for `/vendor/turbo.min.js?v=1` and for
/// `{{ prefix }}vendor/turbo.min.js`. `files` are the lock's `file` values.
pub fn vendored_file<'a>(
    url: &str,
    files: impl IntoIterator<Item = &'a String>,
) -> Option<&'a str> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    files.into_iter().map(String::as_str).find(|file| {
        path.strip_suffix(file).is_some_and(|before| {
            before.is_empty() || before.ends_with('/') || before.ends_with('}')
        })
    })
}

/// Whether a URL points under a `vendor/` folder.
pub fn names_vendor(url: &str) -> bool {
    url.starts_with("/vendor/") || url.contains("}vendor/") || url.contains("/vendor/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_finds_integrity_on_links_and_scripts() {
        let text = "<head>\n\
            <link rel=\"modulepreload\" href=\"/vendor/turbo.min.js\" integrity=\"sha384-T\">\n\
            <link rel=\"stylesheet\" href=\"{{ asset('app.css') }}\" data-turbo-track=\"reload\">\n\
            <LINK\n  rel=modulepreload\n  href='{{ r|safe }}vendor/stimulus.min.js?v=2'\n  integrity='sha384-S'\n  crossorigin>\n\
            <script type=\"module\" src=\"/vendor/x.js\" integrity=\"sha384-X\" {% if a %}async{% endif %}></script>\n\
            <linker href=\"/vendor/no.js\" integrity=\"sha384-N\">\n\
            </head>";
        let found = integrity_refs(text);
        assert_eq!(
            found,
            [
                IntegrityRef {
                    line: 2,
                    url: "/vendor/turbo.min.js".into(),
                    integrity: "sha384-T".into()
                },
                IntegrityRef {
                    line: 4,
                    url: "{{ r|safe }}vendor/stimulus.min.js?v=2".into(),
                    integrity: "sha384-S".into()
                },
                IntegrityRef {
                    line: 9,
                    url: "/vendor/x.js".into(),
                    integrity: "sha384-X".into()
                },
            ]
        );
    }

    #[test]
    fn a_url_names_a_vendored_file_whatever_comes_before_vendor() {
        let files = vec!["vendor/turbo.min.js".to_string(), "vendor/x.js".to_string()];
        assert_eq!(
            vendored_file("/vendor/turbo.min.js", &files),
            Some("vendor/turbo.min.js")
        );
        assert_eq!(
            vendored_file("{{ r|safe }}vendor/turbo.min.js?v=1", &files),
            Some("vendor/turbo.min.js")
        );
        assert_eq!(
            vendored_file("/v/3/vendor/x.js#a", &files),
            Some("vendor/x.js")
        );
        assert_eq!(vendored_file("/vendor/myvendor/x.js", &files), None);
        assert_eq!(vendored_file("/assets/x.js", &files), None);
        assert!(names_vendor("{{ r }}vendor/a.js"));
        assert!(!names_vendor("/assets/a.js"));
    }
}
