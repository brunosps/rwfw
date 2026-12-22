//! The key, the tenant's segment and the locator (section 2 of the spec).

use super::StorageError;

/// The longest key, in bytes.
pub(crate) const MAX_KEY: usize = 512;
/// The longest segment of a key, in bytes.
pub(crate) const MAX_SEGMENT: usize = 255;

/// Check `key` against the format: segments split by `/`, each starting with `[A-Za-z0-9]`,
/// then `[A-Za-z0-9._-]`, not ending with `.`, up to 255 bytes, not a Windows device name
/// (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`, any case, with or without an
/// extension); up to 512 bytes in all. [`StorageError::InvalidKey`] says which rule failed.
pub(crate) fn check_key(key: &str) -> Result<(), StorageError> {
    if key.len() > MAX_KEY {
        return Err(StorageError::invalid_key(key, "key longer than 512 bytes"));
    }
    for segment in key.split('/') {
        check_segment(segment).map_err(|reason| StorageError::invalid_key(key, reason))?;
    }
    Ok(())
}

/// The rules of one segment; the reason of the first one it breaks.
fn check_segment(segment: &str) -> Result<(), &'static str> {
    let bytes = segment.as_bytes();
    if bytes.is_empty() {
        return Err("empty segment");
    }
    if bytes.len() > MAX_SEGMENT {
        return Err("segment longer than 255 bytes");
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return Err("segment starts with a character other than a letter or digit");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("byte outside [A-Za-z0-9._-]");
    }
    if bytes[bytes.len() - 1] == b'.' {
        return Err("segment ends with a dot");
    }
    if is_device_name(segment) {
        return Err("Windows device name");
    }
    Ok(())
}

/// Whether the segment, or the part before its first dot, is a Windows device name.
fn is_device_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    const NAMES: [&str; 4] = ["con", "prn", "aux", "nul"];
    if NAMES.iter().any(|name| stem.eq_ignore_ascii_case(name)) {
        return true;
    }
    let bytes = stem.as_bytes();
    bytes.len() == 4
        && (bytes[..3].eq_ignore_ascii_case(b"com") || bytes[..3].eq_ignore_ascii_case(b"lpt"))
        && (b'1'..=b'9').contains(&bytes[3])
}

/// A folder for [`generated_key`]: the same format as a key.
pub(crate) fn check_folder(folder: &str) -> Result<(), StorageError> {
    check_key(folder)
}

/// A disk name: `[a-z0-9_]`, 1 to 40 bytes, so it fits an environment variable's name.
pub(crate) fn valid_disk_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The tenant's segment: the id itself when it matches `[a-z0-9][a-z0-9_-]{0,63}` and is not a
/// Windows device name (which no key may hold), else `h.` and the first 32 hex characters of the
/// SHA-256 of the id.
pub(crate) fn tenant_segment(tenant_id: &str) -> String {
    let bytes = tenant_id.as_bytes();
    let simple = (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
        && !is_device_name(tenant_id);
    if simple {
        return tenant_id.to_string();
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut segment = String::with_capacity(34);
    segment.push_str("h.");
    for byte in &digest[..16] {
        segment.push_str(&format!("{byte:02x}"));
    }
    segment
}

/// `tenants/<segment>/`, with the slash.
pub(crate) fn tenant_prefix(tenant_id: &str) -> String {
    format!("tenants/{}/", tenant_segment(tenant_id))
}

/// `<folder>/<id in hex, no dashes>[.<extension>]`.
pub(crate) fn generated_key(folder: &str, id: uuid::Uuid, extension: Option<&str>) -> String {
    match extension {
        Some(extension) => format!("{folder}/{}.{extension}", id.simple()),
        None => format!("{folder}/{}", id.simple()),
    }
}

/// Split a key or a locator: `files:a/b.png` is `(Some("files"), "a/b.png")`, `a/b.png` is
/// `(None, "a/b.png")`. A disk part outside [`valid_disk_name`] is
/// [`StorageError::InvalidKey`]. The key part is not checked here.
pub(crate) fn split_locator(text: &str) -> Result<(Option<&str>, &str), StorageError> {
    match text.split_once(':') {
        Some((disk, rest)) if valid_disk_name(disk) => Ok((Some(disk), rest)),
        Some(_) => Err(StorageError::invalid_key(
            text,
            "invalid disk name in locator",
        )),
        None => Ok((None, text)),
    }
}

/// `<disk>:<key>`.
pub(crate) fn locator(disk: &str, key: &str) -> String {
    format!("{disk}:{key}")
}

/// The extension of the key's last segment, without the dot, as written: `a/b.tar.gz` is
/// `gz`, `a/b` is `None`.
pub(crate) fn extension(key: &str) -> Option<&str> {
    let last = key.rsplit('/').next().unwrap_or(key);
    let (_, extension) = last.rsplit_once('.')?;
    (!extension.is_empty()).then_some(extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn refused(key: &str, reason: &str) {
        match check_key(key) {
            Err(StorageError::InvalidKey { reason: got, .. }) => {
                assert_eq!(got, reason, "key {key:?}")
            }
            other => panic!("key {key:?} should be refused, got {other:?}"),
        }
    }

    #[test]
    fn ordinary_keys_pass() {
        for key in [
            "a",
            "a/b/c.pdf",
            "Exports/ABC_1-2.tar.gz",
            "a..b",
            "a/b..c/d",
        ] {
            check_key(key).unwrap_or_else(|e| panic!("{key}: {e}"));
        }
    }

    #[test]
    fn an_empty_key_is_refused() {
        refused("", "empty segment");
    }

    #[test]
    fn an_empty_segment_is_refused() {
        refused("a//b", "empty segment");
        refused("/a", "empty segment");
        refused("a/", "empty segment");
    }

    #[test]
    fn dot_and_dot_dot_segments_are_refused() {
        let start = "segment starts with a character other than a letter or digit";
        refused("a/./b", start);
        refused("a/../b", start);
        refused("..", start);
    }

    #[test]
    fn a_segment_starting_with_a_dot_is_refused() {
        refused(
            ".a",
            "segment starts with a character other than a letter or digit",
        );
    }

    #[test]
    fn a_segment_starting_with_a_dash_or_underscore_is_refused() {
        let start = "segment starts with a character other than a letter or digit";
        refused("-a", start);
        refused("a/_b", start);
    }

    #[test]
    fn a_segment_ending_with_a_dot_is_refused() {
        refused("a.", "segment ends with a dot");
        refused("a./b", "segment ends with a dot");
    }

    #[test]
    fn bytes_outside_the_alphabet_are_refused() {
        for key in [
            "a~b", "~a", "a b", "a:b", "C:/a", "a\\b", "a?b", "ação", "a\0b",
        ] {
            assert!(check_key(key).is_err(), "{key:?}");
        }
        refused("a:b", "byte outside [A-Za-z0-9._-]");
        refused("a~", "byte outside [A-Za-z0-9._-]");
    }

    #[test]
    fn a_tilde_start_is_refused() {
        assert!(check_key("~").is_err());
    }

    #[test]
    fn a_segment_of_255_bytes_passes_and_256_is_refused() {
        check_key(&"a".repeat(255)).unwrap();
        refused(&"a".repeat(256), "segment longer than 255 bytes");
        check_key(&format!("{}/{}", "a".repeat(255), "b".repeat(255))).unwrap();
    }

    #[test]
    fn a_key_of_512_bytes_passes_and_513_is_refused() {
        let at_limit = format!("{}/{}/{}", "a".repeat(255), "b".repeat(254), "c");
        assert_eq!(at_limit.len(), 512);
        check_key(&at_limit).unwrap();
        refused(&format!("{at_limit}c"), "key longer than 512 bytes");
    }

    #[test]
    fn windows_device_names_are_refused_in_any_case_and_with_extensions() {
        for key in [
            "con",
            "CON",
            "Con.txt",
            "a/prn",
            "aux.log",
            "NUL",
            "nul.txt",
            "com1",
            "COM9",
            "lpt1.tar.gz",
            "a/LPT9/b",
            "Com5.x.y",
        ] {
            refused(key, "Windows device name");
        }
    }

    #[test]
    fn names_that_only_look_like_devices_pass() {
        for key in [
            "console.txt",
            "com10",
            "com0",
            "lpt0",
            "com",
            "conx",
            "a.con",
            "x.com1",
            "nulls",
        ] {
            check_key(key).unwrap_or_else(|e| panic!("{key}: {e}"));
        }
    }

    #[test]
    fn a_folder_follows_the_key_rules() {
        check_folder("exports").unwrap();
        check_folder("a/b").unwrap();
        assert!(check_folder("").is_err());
        assert!(check_folder("a/").is_err());
        assert!(check_folder("../a").is_err());
        assert!(check_folder("nul").is_err());
    }

    #[test]
    fn disk_names_are_lowercase_alphanumerics_and_underscores() {
        for name in ["files", "a", "disk_2", "_x", &"a".repeat(40)] {
            assert!(valid_disk_name(name), "{name}");
        }
        for name in ["", "Files", "bad-name", "a b", "a:b", "ç", &"a".repeat(41)] {
            assert!(!valid_disk_name(name), "{name}");
        }
    }

    fn hashed(id: &str) -> String {
        let digest = Sha256::digest(id.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("h.{}", &hex[..32])
    }

    #[test]
    fn a_simple_tenant_id_is_its_own_segment() {
        for id in ["acme", "0193abcd-ef", "a_b-c", "0", &"a".repeat(64)] {
            assert_eq!(tenant_segment(id), id);
        }
    }

    #[test]
    fn other_tenant_ids_are_hashed() {
        for id in [
            "a.b",
            "Acme",
            "-x",
            "_x",
            "",
            "ação",
            "a b",
            &"a".repeat(65),
            // A device name is no segment of a key.
            "con",
            "nul",
            "com1",
            "lpt9",
        ] {
            let segment = tenant_segment(id);
            assert_eq!(segment, hashed(id), "{id:?}");
            assert_eq!(segment.len(), 34);
        }
    }

    #[test]
    fn ids_differing_only_in_case_do_not_collide() {
        assert_ne!(tenant_segment("Acme"), tenant_segment("ACME"));
        assert_ne!(tenant_segment("Acme"), tenant_segment("acme"));
    }

    #[test]
    fn every_tenant_segment_passes_check_key() {
        for id in [
            "acme",
            "0193abcd-ef",
            "a.b",
            "Acme",
            "-x",
            "_x",
            "",
            &"a".repeat(64),
            &"a".repeat(65),
            "con",
            "aux",
            "com3",
        ] {
            let segment = tenant_segment(id);
            check_key(&segment).unwrap_or_else(|e| panic!("{id:?}: {e}"));
            check_key(&format!("{}x", tenant_prefix(id))).unwrap();
        }
    }

    #[test]
    fn a_tenant_prefix_is_not_a_prefix_of_another_tenants() {
        assert_eq!(tenant_prefix("acme"), "tenants/acme/");
        assert!(!tenant_prefix("acme2").starts_with(&tenant_prefix("acme")));
        assert!(!tenant_prefix("acme").starts_with(&tenant_prefix("acme2")));
    }

    #[test]
    fn a_generated_key_is_the_folder_and_the_hex_id() {
        let id = uuid::Uuid::parse_str("0193abcd-ef01-7234-8567-89abcdef0123").unwrap();
        assert_eq!(
            generated_key("exports", id, None),
            "exports/0193abcdef0172348567".to_string() + "89abcdef0123"
        );
        assert_eq!(
            generated_key("a/b", id, Some("pdf")),
            "a/b/0193abcdef017234856789abcdef0123.pdf"
        );
        check_key(&generated_key("a/b", id, Some("pdf"))).unwrap();
        check_key(&generated_key("exports", id, None)).unwrap();
    }

    #[test]
    fn a_locator_splits_at_the_first_colon() {
        assert_eq!(split_locator("files:a/b").unwrap(), (Some("files"), "a/b"));
        assert_eq!(split_locator("a/b").unwrap(), (None, "a/b"));
        assert_eq!(split_locator("f:a:b").unwrap(), (Some("f"), "a:b"));
        assert_eq!(locator("files", "a/b"), "files:a/b");
    }

    #[test]
    fn a_locator_with_a_bad_disk_name_is_refused() {
        for text in ["Files:a", "bad-name:a", ":a"] {
            match split_locator(text) {
                Err(StorageError::InvalidKey { reason, .. }) => {
                    assert_eq!(reason, "invalid disk name in locator", "{text}")
                }
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn the_extension_is_the_text_after_the_last_dot_of_the_last_segment() {
        assert_eq!(extension("a/b.tar.gz"), Some("gz"));
        assert_eq!(extension("a/b.PDF"), Some("PDF"));
        assert_eq!(extension("a/b"), None);
        assert_eq!(extension("a.b/c"), None);
        assert_eq!(extension("a/b."), None);
        assert_eq!(extension("b.png"), Some("png"));
        assert_eq!(extension(""), None);
    }
}
