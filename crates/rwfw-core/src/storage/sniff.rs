//! The type of an object by its first bytes (section 13 of the spec), for the types that can be
//! served inline.

/// How many bytes of the start of the object are looked at.
const HEAD: usize = 4096;
/// Where `%PDF-` must start, at the latest.
const PDF_WINDOW: usize = 1024;

/// Whether `head` (the first bytes of the object, up to 4096) fits `content_type` when it is one of the
/// inline types (`super::types::INLINE`); `true` for any other type.
pub(crate) fn bytes_match(content_type: &str, head: &[u8]) -> bool {
    if !super::types::INLINE.contains(&content_type) {
        return true;
    }
    let head = &head[..head.len().min(HEAD)];
    match content_type {
        "image/png" => head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "image/jpeg" => head.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a"),
        "image/webp" => head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"),
        "image/avif" => avif(head),
        "image/bmp" => head.starts_with(b"BM"),
        "image/tiff" => head.starts_with(b"II*\0") || head.starts_with(b"MM\0*"),
        "image/vnd.microsoft.icon" => head.starts_with(&[0, 0, 1, 0]),
        "image/vnd.adobe.photoshop" => head.starts_with(b"8BPS"),
        "application/pdf" => {
            let window = &head[..head.len().min(PDF_WINDOW)];
            window.windows(5).any(|w| w == b"%PDF-")
        }
        _ => true,
    }
}

fn is_avif_brand(brand: &[u8]) -> bool {
    brand == b"avif" || brand == b"avis"
}

/// An `ftyp` box with `avif` or `avis` as the major brand or among the compatible ones.
fn avif(head: &[u8]) -> bool {
    if head.len() < 12 || &head[4..8] != b"ftyp" {
        return false;
    }
    if is_avif_brand(&head[8..12]) {
        return true;
    }
    let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    // Size 0 (to the end of the file) and 1 (a 64-bit size follows) both read up to the end of `head`.
    let end = match size {
        0 | 1 => head.len(),
        n => n.min(head.len()),
    };
    let mut at = 16;
    while at + 4 <= end {
        if is_avif_brand(&head[at..at + 4]) {
            return true;
        }
        at += 4;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_tail(start: &[u8]) -> Vec<u8> {
        let mut v = start.to_vec();
        v.extend_from_slice(&[7; 32]);
        v
    }

    fn ftyp(size: u32, major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
        let mut v = size.to_be_bytes().to_vec();
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(major);
        v.extend_from_slice(&[0; 4]);
        for brand in compatible {
            v.extend_from_slice(*brand);
        }
        v
    }

    #[test]
    fn each_type_has_a_match_and_a_miss() {
        let cases: [(&str, Vec<u8>); 9] = [
            (
                "image/png",
                with_tail(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]),
            ),
            ("image/jpeg", with_tail(&[0xFF, 0xD8, 0xFF, 0xE0])),
            ("image/gif", with_tail(b"GIF89a")),
            ("image/webp", with_tail(b"RIFF\x10\0\0\0WEBPVP8 ")),
            ("image/avif", ftyp(24, b"avif", &[b"mif1"])),
            ("image/bmp", with_tail(b"BM")),
            ("image/tiff", with_tail(b"MM\0*")),
            ("image/vnd.microsoft.icon", with_tail(&[0, 0, 1, 0])),
            ("image/vnd.adobe.photoshop", with_tail(b"8BPS")),
        ];
        for (mime, head) in &cases {
            assert!(bytes_match(mime, head), "{mime}");
            assert!(
                !bytes_match(mime, b"<html><body>hi</body></html>"),
                "{mime}"
            );
            assert!(!bytes_match(mime, b""), "{mime} empty");
        }
        assert!(bytes_match("image/gif", &with_tail(b"GIF87a")));
        assert!(bytes_match("image/tiff", &with_tail(b"II*\0")));
        assert!(bytes_match("image/avif", &ftyp(24, b"avis", &[])));
        assert!(bytes_match("application/pdf", &with_tail(b"%PDF-1.7")));
        assert!(!bytes_match("application/pdf", b""));
    }

    #[test]
    fn a_png_that_is_html_is_refused() {
        assert!(!bytes_match(
            "image/png",
            b"<html><script>alert(1)</script></html>"
        ));
        assert!(!bytes_match("image/png", &[0x89, b'P', b'N', b'G']));
    }

    #[test]
    fn webp_needs_both_markers() {
        assert!(!bytes_match("image/webp", b"RIFF\x10\0\0\0AVI LIST"));
        assert!(!bytes_match("image/webp", b"RIFF\x10\0\0\0WEB"));
    }

    #[test]
    fn avif_brand_only_in_the_compatible_list() {
        let head = ftyp(28, b"mif1", &[b"miaf", b"avif", b"xxxx"]);
        assert!(bytes_match("image/avif", &head));
        let none = ftyp(28, b"mif1", &[b"miaf", b"heic", b"xxxx"]);
        assert!(!bytes_match("image/avif", &none));
        assert!(!bytes_match("image/avif", &ftyp(24, b"heic", &[b"mif1"])));
    }

    #[test]
    fn avif_with_a_truncated_or_short_box() {
        // The box ends at byte 16: the brand after it does not count.
        assert!(!bytes_match("image/avif", &ftyp(16, b"mif1", &[b"avif"])));
        // `head` ends in the middle of the brand.
        let mut cut = ftyp(28, b"mif1", &[b"avif"]);
        cut.truncate(18);
        assert!(!bytes_match("image/avif", &cut));
        // Too short for a major brand.
        assert!(!bytes_match("image/avif", b"\0\0\0\x18ftyp"));
        // Not `ftyp`.
        let mut other = ftyp(24, b"avif", &[]);
        other[4..8].copy_from_slice(b"moov");
        assert!(!bytes_match("image/avif", &other));
    }

    #[test]
    fn pdf_marker_within_the_first_kib() {
        let mut inside = vec![b'x'; 500];
        inside.extend_from_slice(b"%PDF-1.4");
        assert!(bytes_match("application/pdf", &inside));
        let mut outside = vec![b'x'; 1100];
        outside.extend_from_slice(b"%PDF-1.4");
        assert!(!bytes_match("application/pdf", &outside));
        // The marker has to fit entirely in the window.
        let mut straddle = vec![b'x'; 1022];
        straddle.extend_from_slice(b"%PDF-");
        assert!(!bytes_match("application/pdf", &straddle));
    }

    #[test]
    fn other_types_take_anything() {
        assert!(bytes_match("text/csv", b""));
        assert!(bytes_match("text/csv", b"<html>"));
        assert!(bytes_match("application/octet-stream", &[0, 1, 2]));
    }
}
