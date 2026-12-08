//! Writing `web/vendor.lock`. The reader, and what a `source` URL names, live in
//! `rwfw_core::assets::lock`, which the import map uses too.
//!
//! The CLI writes the file whole, in a fixed order: the entries the app asked for, as they were
//! added, then the dependencies, by key.

use base64::Engine as _;
use sha2::{Digest, Sha384};

pub use rwfw_core::assets::lock::{
    CDN_ORIGIN, Entry, Lock, Source, Target, check_package, check_path, check_version,
    is_module_path,
};

pub const HEADER: &str = "# Vendored frontend files — pinned, with the SHA-384 of the copy in this repository (no npm).\n\
# Managed by `rwfw vendor add` and `rwfw vendor remove`; check it in CI with `rwfw vendor verify`.\n";

/// The lock as the CLI writes it.
pub fn render(lock: &Lock) -> String {
    let mut out = String::from(HEADER);
    let asked = lock.entries.iter().filter(|(_, entry)| !entry.dependency);
    let mut dependencies: Vec<_> = lock
        .entries
        .iter()
        .filter(|(_, entry)| entry.dependency)
        .collect();
    dependencies.sort_by(|a, b| a.0.cmp(&b.0));
    for (key, entry) in asked.chain(dependencies) {
        out.push('\n');
        out.push_str(&format!("[{}]\n", toml_key(key)));
        out.push_str(&format!("version = {}\n", toml_string(&entry.version)));
        out.push_str(&format!("file = {}\n", toml_string(&entry.file)));
        out.push_str(&format!("source = {}\n", toml_string(&entry.source)));
        out.push_str(&format!("integrity = {}\n", toml_string(&entry.integrity)));
        if !entry.requires.is_empty() {
            let keys: Vec<String> = entry.requires.iter().map(|k| toml_string(k)).collect();
            out.push_str(&format!("requires = [{}]\n", keys.join(", ")));
        }
        if entry.dependency {
            out.push_str("dependency = true\n");
        }
        for (name, value) in &entry.extra {
            out.push_str(&format!("{} = {}\n", toml_key(name), value));
        }
    }
    out
}

/// A key as TOML writes it: bare when it can be, quoted otherwise (`["chart.js"]`).
fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        key.to_string()
    } else {
        toml_string(key)
    }
}

fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `sha384-<base64>`: the value of an `integrity` attribute.
pub fn integrity_of(bytes: &[u8]) -> String {
    format!(
        "sha384-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha384::digest(bytes))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const RWFW_APP_LOCK: &str = include_str!("../../../../rwfw-app/web/vendor.lock");

    fn entry(file: &str, source: &str, requires: &[&str], dependency: bool) -> Entry {
        Entry {
            version: "1.0.0".into(),
            file: file.into(),
            source: source.into(),
            integrity: "sha384-x".into(),
            requires: requires.iter().map(|k| (*k).to_string()).collect(),
            dependency,
            extra: Vec::new(),
        }
    }

    #[test]
    fn the_rwfw_app_lock_comes_back_the_same_but_for_the_header() {
        let lock = Lock::parse(RWFW_APP_LOCK).unwrap();
        assert_eq!(lock.entries.len(), 2);
        assert_eq!(lock.entries[0].0, "turbo");
        let body = |text: &str| {
            text.lines()
                .skip_while(|l| l.starts_with('#'))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(body(&render(&lock)), body(RWFW_APP_LOCK));
        assert!(render(&lock).starts_with(HEADER));
    }

    #[test]
    fn keys_with_dots_and_slashes_are_quoted_and_dependencies_come_last() {
        let mut lock = Lock::default();
        lock.insert(
            "@kurkle/color@0.3.4",
            entry("vendor/@kurkle/color@0.3.4.js", "s1", &[], true),
        );
        lock.insert(
            "chart.js",
            entry(
                "vendor/chart.js@4.4.9.js",
                "s2",
                &["@kurkle/color@0.3.4"],
                false,
            ),
        );
        lock.entries[1]
            .1
            .extra
            .push(("note".into(), toml::Value::String("kept".into())));
        let text = render(&lock);
        assert!(
            text.contains(
                "\n[\"chart.js\"]\nversion = \"1.0.0\"\nfile = \"vendor/chart.js@4.4.9.js\"\nsource = \"s2\"\n\
                 integrity = \"sha384-x\"\nrequires = [\"@kurkle/color@0.3.4\"]\nnote = \"kept\"\n\n\
                 [\"@kurkle/color@0.3.4\"]\n"
            ),
            "{text}"
        );
        assert!(text.contains("dependency = true\n"), "{text}");
        assert_eq!(render(&Lock::parse(&text).unwrap()), text);
    }

    #[test]
    fn integrity_is_sha384_in_base64() {
        // printf abc | openssl dgst -sha384 -binary | base64
        assert_eq!(
            integrity_of(b"abc"),
            "sha384-ywB1P0WjXou1oD1pmsZQBycsMqsO3tFjGotgWkP/W+2AhgcroefMI1i67KE0yCWn"
        );
    }
}
