//! The errors of a mail's job, without personal data (`docs/specs/r22-email.md`, section 10):
//! what goes to `rwfw_jobs.last_error` and to the log. The full text stays in the ledger only.

use super::Address;

const MASK: &str = "<address>";

/// `text` with each address of `addresses`, its local part and its display name replaced, in
/// any case, and anything else that looks like an address.
pub(crate) fn scrub<'a>(text: &str, addresses: impl IntoIterator<Item = &'a Address>) -> String {
    let mut needles: Vec<String> = Vec::new();
    for address in addresses {
        needles.push(address.email().to_string());
        needles.push(address.local_part().to_string());
        if let Some(name) = address.name() {
            needles.push(name.to_string());
        }
    }
    // The longest first: the address before its local part.
    needles.retain(|needle| needle.chars().count() >= 3);
    needles.sort_by_key(|needle| std::cmp::Reverse(needle.len()));
    needles.dedup();
    let mut out = text.to_string();
    for needle in &needles {
        out = replace_ignoring_case(&out, needle);
    }
    mask_lookalikes(&out)
}

/// Replace every `needle` in `text`, in any case (ASCII and Unicode simple folding).
fn replace_ignoring_case(text: &str, needle: &str) -> String {
    let lower_text = text.to_lowercase();
    let lower_needle = needle.to_lowercase();
    // Lowercasing may change byte lengths outside ASCII: fall back to the exact match then.
    if lower_text.len() != text.len() || lower_needle.len() != needle.len() {
        return text.replace(needle, MASK);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower_text[at..].find(&lower_needle) {
        let start = at + found;
        out.push_str(&text[at..start]);
        out.push_str(MASK);
        at = start + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

/// Each word with an `@` between other characters: `ana@example.com`, `<ana@x>`.
fn mask_lookalikes(text: &str) -> String {
    let is_part = |c: char| {
        c.is_alphanumeric()
            || matches!(
                c,
                '.' | '_'
                    | '%'
                    | '+'
                    | '-'
                    | '\''
                    | '!'
                    | '#'
                    | '$'
                    | '&'
                    | '*'
                    | '/'
                    | '='
                    | '?'
                    | '^'
                    | '`'
                    | '{'
                    | '|'
                    | '}'
                    | '~'
            )
    };
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '@' {
            let mut start = i;
            while start > 0 && is_part(chars[start - 1]) {
                start -= 1;
            }
            let mut end = i + 1;
            while end < chars.len()
                && (chars[end].is_alphanumeric() || matches!(chars[end], '.' | '-' | '_'))
            {
                end += 1;
            }
            if start < i && end > i + 1 {
                // Take back what was already written of the local part.
                let written: usize = chars[start..i].iter().map(|c| c.len_utf8()).sum();
                out.truncate(out.len() - written);
                out.push_str(MASK);
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_the_addresses_their_parts_and_names() {
        let ana = Address::named("Ana Souza", "ana.souza@example.com").unwrap();
        let text = "permanent error (550): 5.1.1 <ANA.SOUZA@example.com>: user unknown; \
                    mailbox ana.souza full; Ana Souza; bob@other.example.org bounced";
        let clean = scrub(text, [&ana]);
        assert!(!clean.to_lowercase().contains("ana"), "{clean}");
        assert!(!clean.contains("bob"), "{clean}");
        assert!(clean.contains("5.1.1 <<address>>: user unknown"), "{clean}");
    }

    #[test]
    fn keeps_what_is_not_an_address() {
        assert_eq!(
            scrub("connect to smtp.example.com:587: refused", []),
            "connect to smtp.example.com:587: refused"
        );
        assert_eq!(scrub("a @ b", []), "a @ b");
    }
}
