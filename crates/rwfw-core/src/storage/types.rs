//! The types: normalized, the lists of the inline and the binary ones, and the extension a type
//! goes with (sections 2 and 8 of the spec).

/// `application/octet-stream`.
pub(crate) const OCTET_STREAM: &str = "application/octet-stream";

/// The types that may be served inline (the list of Rails).
pub(crate) const INLINE: [&str; 10] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
    "image/bmp",
    "image/tiff",
    "image/vnd.microsoft.icon",
    "image/vnd.adobe.photoshop",
    "application/pdf",
];

/// The types always served as `application/octet-stream` and `attachment` (the list of Rails,
/// and JavaScript).
pub(crate) const BINARY: [&str; 11] = [
    "text/html",
    "image/svg+xml",
    "text/xml",
    "application/xml",
    "application/xhtml+xml",
    "application/mathml+xml",
    "text/cache-manifest",
    "application/postscript",
    "application/x-shockwave-flash",
    "application/javascript",
    "text/javascript",
];

/// `type/subtype` in lower case, without parameters, in the token grammar; `image/x-icon` is
/// `image/vnd.microsoft.icon`. `None` when it does not parse.
pub(crate) fn normalize(mime: &str) -> Option<String> {
    let essence = mime.split(';').next()?.trim().to_ascii_lowercase();
    let (kind, subtype) = essence.split_once('/')?;
    let token = |part: &str| !part.is_empty() && part.bytes().all(is_token_byte);
    if !token(kind) || !token(subtype) {
        return None;
    }
    Some(match essence.as_str() {
        "image/x-icon" => "image/vnd.microsoft.icon".to_string(),
        _ => essence,
    })
}

/// RFC 9110 `tchar`.
fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// The framework's table, before `mime_guess`: the inline and binary types, and the common
/// ones, so they do not move with the crate. The first extension of a type is the one a
/// generated key takes.
const TABLE: [(&str, &str); 33] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("tiff", "image/tiff"),
    ("tif", "image/tiff"),
    ("ico", "image/vnd.microsoft.icon"),
    ("psd", "image/vnd.adobe.photoshop"),
    ("pdf", "application/pdf"),
    ("svg", "image/svg+xml"),
    ("html", "text/html"),
    ("htm", "text/html"),
    ("xml", "application/xml"),
    ("xhtml", "application/xhtml+xml"),
    ("mml", "application/mathml+xml"),
    ("appcache", "text/cache-manifest"),
    ("ps", "application/postscript"),
    ("eps", "application/postscript"),
    ("swf", "application/x-shockwave-flash"),
    ("js", "text/javascript"),
    ("mjs", "text/javascript"),
    ("csv", "text/csv"),
    ("txt", "text/plain"),
    ("json", "application/json"),
    ("zip", "application/zip"),
    ("xpi", "application/x-xpinstall"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
];

/// The type of an extension (any case): the framework's table, then `mime_guess`.
pub(crate) fn type_for_extension(extension: &str) -> Option<String> {
    let extension = extension.to_ascii_lowercase();
    if let Some((_, mime)) = TABLE.iter().find(|(ext, _)| *ext == extension) {
        return Some((*mime).to_string());
    }
    mime_guess::from_ext(&extension)
        .first_raw()
        .and_then(normalize)
}

/// The extension a generated key takes for a normalized type, only when
/// [`type_for_extension`] of it gives the type back.
pub(crate) fn extension_for_type(mime: &str) -> Option<String> {
    if let Some((ext, _)) = TABLE.iter().find(|(_, known)| *known == mime) {
        return Some((*ext).to_string());
    }
    mime_guess::get_mime_extensions_str(mime)?
        .iter()
        .find(|ext| type_for_extension(ext).as_deref() == Some(mime))
        .map(|ext| (*ext).to_string())
}

/// The type of a key, by its extension; `application/octet-stream` without one, or with one
/// nobody knows.
pub(crate) fn type_of_key(key: &str) -> String {
    let segment = key.rsplit('/').next().unwrap_or(key);
    segment
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| !ext.is_empty())
        .and_then(type_for_extension)
        .unwrap_or_else(|| OCTET_STREAM.to_string())
}

/// The type the disk stores and serves for a type: a binary one is `application/octet-stream`.
pub(crate) fn served_type(mime: &str) -> &str {
    if is_binary(mime) { OCTET_STREAM } else { mime }
}

pub(crate) fn is_inline(mime: &str) -> bool {
    INLINE.contains(&mime)
}

pub(crate) fn is_binary(mime: &str) -> bool {
    BINARY.contains(&mime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_is_normalized() {
        assert_eq!(normalize("Image/PNG").as_deref(), Some("image/png"));
        assert_eq!(
            normalize(" text/csv; charset=utf-8 ").as_deref(),
            Some("text/csv")
        );
        assert_eq!(
            normalize("image/x-icon").as_deref(),
            Some("image/vnd.microsoft.icon")
        );
        assert_eq!(normalize("image/svg+xml").as_deref(), Some("image/svg+xml"));
        for bad in [
            "",
            "image",
            "image/",
            "/png",
            "image/p ng",
            "image/png/x",
            "ímage/png",
        ] {
            assert_eq!(normalize(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_listed_type_goes_back_and_forth_with_its_extension() {
        for mime in INLINE.iter().chain(BINARY.iter()) {
            let Some(ext) = extension_for_type(mime) else {
                // text/xml and application/javascript share the extension of another type.
                assert!(
                    ["text/xml", "application/javascript"].contains(mime),
                    "{mime}"
                );
                continue;
            };
            assert_eq!(type_for_extension(&ext).as_deref(), Some(*mime), "{mime}");
            assert_eq!(type_of_key(&format!("a/b.{ext}")), *mime);
        }
        for (ext, mime) in TABLE {
            assert_eq!(type_for_extension(ext).as_deref(), Some(mime));
            let first = extension_for_type(mime).unwrap();
            assert_eq!(type_for_extension(&first).as_deref(), Some(mime));
        }
    }

    #[test]
    fn a_type_beyond_the_table_comes_from_mime_guess_only_when_it_goes_back() {
        let ext = extension_for_type("audio/mpeg").expect("mime_guess knows mp3");
        assert_eq!(type_for_extension(&ext).as_deref(), Some("audio/mpeg"));
        assert_eq!(extension_for_type("application/x-rwfw-nobody-knows"), None);
    }

    #[test]
    fn the_type_of_a_key_is_the_one_of_its_extension() {
        assert_eq!(type_of_key("a/b.PNG"), "image/png");
        assert_eq!(type_of_key("a/b.tar.gz"), type_for_extension("gz").unwrap());
        assert_eq!(type_of_key("a/b"), OCTET_STREAM);
        assert_eq!(type_of_key("a.d/b"), OCTET_STREAM);
        assert_eq!(type_of_key("a/b.rwfwnobody"), OCTET_STREAM);
    }

    #[test]
    fn a_binary_type_is_stored_and_served_as_octet_stream() {
        assert_eq!(served_type("image/svg+xml"), OCTET_STREAM);
        assert_eq!(served_type("text/html"), OCTET_STREAM);
        assert_eq!(served_type("image/png"), "image/png");
        assert_eq!(served_type("text/csv"), "text/csv");
        assert!(is_inline("application/pdf") && !is_inline("image/svg+xml"));
    }
}
