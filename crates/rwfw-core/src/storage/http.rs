//! The pure parts of serving a file (sections 7 and 8 of the spec): the `Range`, `If-None-Match`,
//! `ETag`, `Content-Disposition` and `Last-Modified` headers.

use axum::http::HeaderValue;

use super::read::ByteRange;

/// What a `Range` header asks: one range, or the whole object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RangeAsk {
    Whole,
    One(ByteRange),
}

fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The `Range` header's value: `bytes=a-b`, `bytes=a-` or `bytes=-n`. Several ranges, another
/// unit and anything malformed ask for the whole object.
pub(crate) fn parse_range(value: &str) -> RangeAsk {
    let Some((unit, spec)) = value.split_once('=') else {
        return RangeAsk::Whole;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return RangeAsk::Whole;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return RangeAsk::Whole;
    };
    let (first, last) = (first.trim(), last.trim());
    let range = match (first.is_empty(), last.is_empty()) {
        (true, false) => number(last).filter(|n| *n > 0).map(ByteRange::Last),
        (false, true) => number(first).map(ByteRange::From),
        (false, false) => match (number(first), number(last)) {
            (Some(a), Some(b)) if a <= b => Some(ByteRange::FromTo(a, b)),
            _ => None,
        },
        (true, true) => None,
    };
    range.map_or(RangeAsk::Whole, RangeAsk::One)
}

fn bare(tag: &str) -> &str {
    let tag = tag.trim();
    let tag = tag.strip_prefix("W/").unwrap_or(tag);
    tag.trim_matches('"')
}

/// Whether an `If-None-Match` header value matches the object's entity tag `etag` (given unquoted, as
/// `Metadata::etag`): `*`, a comma list, weak comparison (`W/` ignored on either side).
pub(crate) fn none_match(value: &str, etag: &str) -> bool {
    let wanted = bare(etag);
    value
        .split(',')
        .map(str::trim)
        .any(|tag| tag == "*" || bare(tag) == wanted)
}

/// `"<etag>"`, the `ETag` header's value.
pub(crate) fn quoted_etag(etag: &str) -> String {
    format!("\"{etag}\"")
}

/// Whether the byte stays as it is in a `filename*` (the `attr-char` of RFC 5987).
fn is_attr_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte)
}

/// The `Content-Disposition` value (RFC 6266): `inline` or `attachment`, and with a name
/// `; filename="<ASCII fallback>"; filename*=UTF-8''<percent-encoded>`.
pub(crate) fn content_disposition(inline: bool, filename: Option<&str>) -> HeaderValue {
    let kind = if inline { "inline" } else { "attachment" };
    let Some(name) = filename.and_then(super::filename::clean) else {
        return HeaderValue::from_static(if inline { "inline" } else { "attachment" });
    };
    let fallback: String = name
        .chars()
        .map(|c| match c {
            '%' => '_',
            ' '..='~' => c,
            _ => '_',
        })
        .collect();
    let mut encoded = String::with_capacity(name.len() * 3);
    for byte in name.bytes() {
        if is_attr_char(byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    let value = format!("{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}");
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// An HTTP date (`Last-Modified`): `Sun, 06 Nov 1994 08:49:37 GMT`.
pub(crate) fn http_date(at: chrono::DateTime<chrono::Utc>) -> String {
    at.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn one(value: &str) -> RangeAsk {
        parse_range(value)
    }

    #[test]
    fn valid_ranges() {
        assert_eq!(one("bytes=0-99"), RangeAsk::One(ByteRange::FromTo(0, 99)));
        assert_eq!(one("bytes=5-5"), RangeAsk::One(ByteRange::FromTo(5, 5)));
        assert_eq!(one("bytes=100-"), RangeAsk::One(ByteRange::From(100)));
        assert_eq!(one("bytes=-500"), RangeAsk::One(ByteRange::Last(500)));
        assert_eq!(one("BYTES=0-1"), RangeAsk::One(ByteRange::FromTo(0, 1)));
        assert_eq!(
            one("  bytes = 1 - 2  "),
            RangeAsk::One(ByteRange::FromTo(1, 2))
        );
        assert_eq!(
            one("bytes=0-18446744073709551615"),
            RangeAsk::One(ByteRange::FromTo(0, u64::MAX))
        );
    }

    #[test]
    fn invalid_ranges_ask_for_the_whole() {
        for value in [
            "bytes=0-1,5-6",
            "bytes=5-1",
            "bytes=0-18446744073709551616",
            "bytes=18446744073709551616-",
            "bytes=-0",
            "bytes=-",
            "bytes=",
            "",
            "items=0-1",
            "0-1",
            "bytes=a-b",
            "bytes=+1-2",
            "bytes=1",
            "garbage",
        ] {
            assert_eq!(one(value), RangeAsk::Whole, "{value:?}");
        }
    }

    #[test]
    fn none_match_cases() {
        assert!(none_match("*", "abc"));
        assert!(none_match("\"abc\"", "abc"));
        assert!(none_match("\"x\", \"abc\" ,\"y\"", "abc"));
        assert!(none_match("W/\"abc\"", "abc"));
        assert!(none_match("\"abc\"", "W/abc"));
        assert!(none_match("W/\"abc\"", "W/abc"));
        assert!(!none_match("\"abd\"", "abc"));
        assert!(!none_match("", "abc"));
        assert!(!none_match("\"x\", \"y\"", "abc"));
    }

    #[test]
    fn the_etag_is_quoted() {
        assert_eq!(quoted_etag("abc"), "\"abc\"");
    }

    fn disposition(inline: bool, name: Option<&str>) -> String {
        content_disposition(inline, name)
            .to_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn disposition_without_a_name() {
        assert_eq!(disposition(true, None), "inline");
        assert_eq!(disposition(false, None), "attachment");
    }

    #[test]
    fn disposition_with_a_plain_name() {
        assert_eq!(
            disposition(false, Some("report.pdf")),
            "attachment; filename=\"report.pdf\"; filename*=UTF-8''report.pdf"
        );
        assert_eq!(
            disposition(true, Some("a b.png")),
            "inline; filename=\"a b.png\"; filename*=UTF-8''a%20b.png"
        );
    }

    #[test]
    fn disposition_with_unicode_and_quotes() {
        assert_eq!(
            disposition(false, Some("relatório \"final\".pdf")),
            "attachment; filename=\"relat_rio final.pdf\"; \
             filename*=UTF-8''relat%C3%B3rio%20final.pdf"
        );
    }

    #[test]
    fn disposition_drops_direction_marks() {
        let value = disposition(false, Some("abc\u{202E}fdp.exe"));
        assert_eq!(
            value,
            "attachment; filename=\"abcfdp.exe\"; filename*=UTF-8''abcfdp.exe"
        );
    }

    #[test]
    fn disposition_escapes_percent() {
        assert_eq!(
            disposition(false, Some("100%.txt")),
            "attachment; filename=\"100_.txt\"; filename*=UTF-8''100%25.txt"
        );
    }

    #[test]
    fn disposition_drops_the_path() {
        assert_eq!(
            disposition(false, Some("../../etc/passwd")),
            "attachment; filename=\"passwd\"; filename*=UTF-8''passwd"
        );
    }

    #[test]
    fn disposition_with_nothing_left() {
        assert_eq!(disposition(false, Some("\u{202E}\"\\")), "attachment");
        assert_eq!(disposition(true, Some("")), "inline");
        assert_eq!(disposition(false, Some("..")), "attachment");
    }

    #[test]
    fn a_known_http_date() {
        let at = chrono::Utc
            .with_ymd_and_hms(1994, 11, 6, 8, 49, 37)
            .unwrap();
        assert_eq!(http_date(at), "Sun, 06 Nov 1994 08:49:37 GMT");
    }
}
