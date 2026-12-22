//! The name of a file as the client sent it, cleaned for a `Content-Disposition` (section 8 of the
//! spec): no path, no control character, no Unicode format, line or paragraph separator (the
//! categories `Cf`, `Zl` and `Zp`, which hold the direction marks), no quotes nor backslash, up
//! to 255 bytes.

/// The longest name kept, in bytes.
pub(crate) const MAX_NAME: usize = 255;

/// The ranges of the categories `Cf`, `Zl` and `Zp` (Unicode 16).
const FORMAT: [(u32, u32); 21] = [
    (0x00AD, 0x00AD),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x180E, 0x180E),
    (0x200B, 0x200F),
    (0x2028, 0x202E),
    (0x2060, 0x2064),
    (0x2066, 0x206F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0001, 0xE0001),
    (0xE0020, 0xE007F),
];

fn is_dropped(c: char) -> bool {
    let code = c as u32;
    c.is_control()
        || matches!(c, '"' | '\\')
        || FORMAT
            .iter()
            .any(|(low, high)| (*low..=*high).contains(&code))
}

/// The last segment of `name` (after `/` or `\`), without what [`is_dropped`] drops, trimmed,
/// cut at 255 bytes on a character boundary. `None` when nothing is left.
pub(crate) fn clean(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let kept: String = last.chars().filter(|c| !is_dropped(*c)).collect();
    let kept = kept.trim();
    if kept.is_empty() || kept == "." || kept == ".." {
        return None;
    }
    let mut end = kept.len().min(MAX_NAME);
    while !kept.is_char_boundary(end) {
        end -= 1;
    }
    Some(kept[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_loses_its_path_quotes_and_controls() {
        assert_eq!(
            clean("relatório final.pdf").as_deref(),
            Some("relatório final.pdf")
        );
        assert_eq!(clean("../../etc/passwd").as_deref(), Some("passwd"));
        assert_eq!(clean("C:\\Users\\a\\b.txt").as_deref(), Some("b.txt"));
        assert_eq!(clean("a\"b\\c").as_deref(), Some("c"));
        assert_eq!(clean("say \"hi\".txt").as_deref(), Some("say hi.txt"));
        assert_eq!(clean("a\r\nb\t.txt").as_deref(), Some("ab.txt"));
        assert_eq!(clean("  .  "), None);
        assert_eq!(clean(""), None);
        assert_eq!(clean("dir/"), None);
    }

    #[test]
    fn a_name_loses_the_direction_marks_and_the_invisible_characters() {
        // U+202E turns "fdp.exe" into what reads as "exe.pdf".
        assert_eq!(
            clean("photo\u{202E}fdp.exe").as_deref(),
            Some("photofdp.exe")
        );
        assert_eq!(
            clean("a\u{200B}b\u{FEFF}c\u{2028}d.txt").as_deref(),
            Some("abcd.txt")
        );
    }

    #[test]
    fn a_long_name_is_cut_on_a_character() {
        let name = "é".repeat(200);
        let cleaned = clean(&name).unwrap();
        assert!(cleaned.len() <= MAX_NAME);
        assert!(cleaned.chars().all(|c| c == 'é'));
    }
}
