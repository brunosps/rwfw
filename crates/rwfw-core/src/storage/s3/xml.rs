//! The XML of the S3 answers and of the `CompleteMultipartUpload` request.

use chrono::{DateTime, Utc};
use quick_xml::events::Event;
use serde::Deserialize;
use serde::de::IgnoredAny;

/// The most characters of the body a message may repeat.
const SNIPPET: usize = 200;

/// The error of a body that is not the XML expected.
#[derive(Debug, thiserror::Error)]
#[error("the S3 answer is not the XML expected: {0}")]
pub(crate) struct XmlError(pub String);

/// `<Error><Code>..</Code><Message>..</Message></Error>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ErrorBody {
    pub code: String,
    pub message: String,
}

/// `CompleteMultipartUploadResult`, or an `<Error>` that comes with a 200.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Completed {
    Done,
    Failed(ErrorBody),
}

/// `ListMultipartUploadsResult`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Uploads {
    /// `(Key, UploadId)`.
    pub uploads: Vec<(String, String)>,
    pub truncated: bool,
    pub next_key_marker: Option<String>,
    pub next_upload_id_marker: Option<String>,
}

/// An object of a `ListObjectsV2` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListedObject {
    pub key: String,
    pub size: u64,
    /// Without the quotes.
    pub etag: String,
    pub last_modified: DateTime<Utc>,
}

/// `ListBucketResult` of `ListObjectsV2`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Listed {
    pub objects: Vec<ListedObject>,
    /// `CommonPrefixes/Prefix`.
    pub prefixes: Vec<String>,
    pub truncated: bool,
    /// `NextContinuationToken`.
    pub next_token: Option<String>,
}

// ---- the wire shapes ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RawError {
    #[serde(rename = "Code", default)]
    code: String,
    #[serde(rename = "Message", default)]
    message: String,
}

#[derive(Deserialize)]
struct RawInitiate {
    #[serde(rename = "UploadId")]
    upload_id: String,
}

#[derive(Deserialize)]
struct RawUpload {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "UploadId")]
    upload_id: String,
}

#[derive(Deserialize)]
struct RawUploads {
    #[serde(rename = "Upload", default)]
    uploads: Vec<RawUpload>,
    #[serde(rename = "IsTruncated", default)]
    truncated: bool,
    #[serde(rename = "NextKeyMarker", default)]
    next_key_marker: Option<String>,
    #[serde(rename = "NextUploadIdMarker", default)]
    next_upload_id_marker: Option<String>,
}

#[derive(Deserialize)]
struct RawObject {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "Size")]
    size: u64,
    #[serde(rename = "ETag", default)]
    etag: String,
    #[serde(rename = "LastModified")]
    last_modified: String,
}

#[derive(Deserialize)]
struct RawPrefix {
    #[serde(rename = "Prefix")]
    prefix: String,
}

#[derive(Deserialize)]
struct RawListed {
    #[serde(rename = "Contents", default)]
    objects: Vec<RawObject>,
    #[serde(rename = "CommonPrefixes", default)]
    prefixes: Vec<RawPrefix>,
    #[serde(rename = "IsTruncated", default)]
    truncated: bool,
    #[serde(rename = "NextContinuationToken", default)]
    next_token: Option<String>,
}

// ---- helpers -----------------------------------------------------------------------------------

/// The body as text, without the white space the S3 sends before the XML.
fn text(body: &[u8]) -> Result<&str, XmlError> {
    let text =
        std::str::from_utf8(body).map_err(|_| XmlError("the body is not UTF-8".to_owned()))?;
    Ok(text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']))
}

/// At most `SNIPPET` characters.
fn snippet(text: &str) -> String {
    text.chars().take(SNIPPET).collect()
}

fn bad(text: &str, why: impl std::fmt::Display) -> XmlError {
    XmlError(format!(
        "{}; the body begins with: {}",
        snippet(&why.to_string()),
        snippet(text)
    ))
}

/// The name of the root element, without the namespace prefix, or `None` when the text has none.
fn root(text: &str) -> Option<String> {
    let mut reader = quick_xml::Reader::from_str(text);
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) | Event::Empty(e) => {
                let name = e.local_name();
                return Some(name.as_ref().to_owned());
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// The text of a body whose root is `name`.
fn expect<'a>(body: &'a [u8], name: &str) -> Result<&'a str, XmlError> {
    let text = text(body)?;
    match root(text) {
        Some(found) if found == name => Ok(text),
        Some(found) => Err(bad(text, format!("the root is <{found}>, not <{name}>"))),
        None => Err(bad(text, "there is no XML element")),
    }
}

fn parse<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T, XmlError> {
    quick_xml::de::from_str(text).map_err(|e| bad(text, e))
}

fn error_of(raw: RawError) -> ErrorBody {
    ErrorBody {
        code: raw.code,
        message: raw.message,
    }
}

/// An empty element (`<NextKeyMarker/>`) is no marker.
fn marker(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

// ---- the answers -------------------------------------------------------------------------------

/// The `<Error>` of a body, or `None` when the body is not one.
pub(crate) fn error(body: &[u8]) -> Option<ErrorBody> {
    let text = expect(body, "Error").ok()?;
    parse::<RawError>(text).ok().map(error_of)
}

/// `InitiateMultipartUploadResult`: the `UploadId`.
pub(crate) fn upload_id(body: &[u8]) -> Result<String, XmlError> {
    let text = expect(body, "InitiateMultipartUploadResult")?;
    Ok(parse::<RawInitiate>(text)?.upload_id)
}

/// `CompleteMultipartUploadResult`, or an `<Error>` that comes with a 200.
pub(crate) fn completed(body: &[u8]) -> Result<Completed, XmlError> {
    let text = text(body)?;
    match root(text).as_deref() {
        Some("Error") => Ok(Completed::Failed(error_of(parse::<RawError>(text)?))),
        Some("CompleteMultipartUploadResult") => {
            parse::<IgnoredAny>(text)?;
            Ok(Completed::Done)
        }
        Some(other) => Err(bad(text, format!("unexpected root <{other}>"))),
        None => Err(bad(text, "there is no XML element")),
    }
}

/// `ListMultipartUploadsResult`.
pub(crate) fn uploads(body: &[u8]) -> Result<Uploads, XmlError> {
    let text = expect(body, "ListMultipartUploadsResult")?;
    let raw: RawUploads = parse(text)?;
    Ok(Uploads {
        uploads: raw
            .uploads
            .into_iter()
            .map(|u| (u.key, u.upload_id))
            .collect(),
        truncated: raw.truncated,
        next_key_marker: marker(raw.next_key_marker),
        next_upload_id_marker: marker(raw.next_upload_id_marker),
    })
}

/// `ListBucketResult` of `ListObjectsV2`.
pub(crate) fn listed(body: &[u8]) -> Result<Listed, XmlError> {
    let text = expect(body, "ListBucketResult")?;
    let raw: RawListed = parse(text)?;
    let mut objects = Vec::with_capacity(raw.objects.len());
    for o in raw.objects {
        let last_modified = DateTime::parse_from_rfc3339(o.last_modified.trim())
            .map_err(|e| bad(text, format!("LastModified of {:?}: {e}", snippet(&o.key))))?
            .with_timezone(&Utc);
        objects.push(ListedObject {
            key: o.key,
            size: o.size,
            etag: o.etag.trim().trim_matches('"').to_owned(),
            last_modified,
        });
    }
    Ok(Listed {
        objects,
        prefixes: raw.prefixes.into_iter().map(|p| p.prefix).collect(),
        truncated: raw.truncated,
        next_token: marker(raw.next_token),
    })
}

// ---- the request -------------------------------------------------------------------------------

/// The body of `CompleteMultipartUpload`, with the ETags as the answers of the parts gave them
/// (quotes included), escaped for XML.
pub(crate) fn complete_body(parts: &[(u32, String)]) -> String {
    let mut out = String::from("<CompleteMultipartUpload>");
    for (number, etag) in parts {
        out.push_str("<Part><PartNumber>");
        out.push_str(&number.to_string());
        out.push_str("</PartNumber><ETag>");
        out.push_str(&quick_xml::escape::escape(etag));
        out.push_str("</ETag></Part>");
    }
    out.push_str("</CompleteMultipartUpload>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

    #[test]
    fn error_reads_code_and_message() {
        let body = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>NoSuchKey</Code>\
             <Message>The specified key does not exist.</Message><Key>a.txt</Key>\
             <RequestId>4442587FB7D0A2F9</RequestId></Error>";
        let got = error(body.as_bytes()).unwrap();
        assert_eq!(got.code, "NoSuchKey");
        assert_eq!(got.message, "The specified key does not exist.");
    }

    #[test]
    fn error_is_none_for_what_is_not_an_error() {
        assert_eq!(error(b""), None);
        assert_eq!(error(b"   \n"), None);
        assert_eq!(error(b"plain text"), None);
        assert_eq!(error(&[0xff, 0xfe, 0x00]), None);
        let other = format!(
            "<InitiateMultipartUploadResult xmlns=\"{NS}\"><UploadId>x</UploadId></InitiateMultipartUploadResult>"
        );
        assert_eq!(error(other.as_bytes()), None);
    }

    #[test]
    fn upload_id_reads_the_initiate_result() {
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <InitiateMultipartUploadResult xmlns=\"{NS}\"><Bucket>example-bucket</Bucket>\
             <Key>example-object</Key><UploadId>VXBsb2FkIElEIGZvciA2aWWpbmcncyBteS1tb3ZpZS5tMnRzIHVwbG9hZA</UploadId>\
             </InitiateMultipartUploadResult>"
        );
        assert_eq!(
            upload_id(body.as_bytes()).unwrap(),
            "VXBsb2FkIElEIGZvciA2aWWpbmcncyBteS1tb3ZpZS5tMnRzIHVwbG9hZA"
        );
    }

    #[test]
    fn upload_id_refuses_other_roots_and_missing_ids() {
        assert!(upload_id(b"<Error><Code>X</Code><Message>m</Message></Error>").is_err());
        assert!(
            upload_id(
                b"<InitiateMultipartUploadResult><Key>k</Key></InitiateMultipartUploadResult>"
            )
            .is_err()
        );
    }

    #[test]
    fn completed_reads_the_result() {
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <CompleteMultipartUploadResult xmlns=\"{NS}\">\
             <Location>http://Example-Bucket.s3.amazonaws.com/Example-Object</Location>\
             <Bucket>Example-Bucket</Bucket><Key>Example-Object</Key>\
             <ETag>\"3858f62230ac3c915f300c664312c11f-9\"</ETag></CompleteMultipartUploadResult>"
        );
        assert_eq!(completed(body.as_bytes()).unwrap(), Completed::Done);
    }

    #[test]
    fn completed_sees_the_error_that_comes_with_a_200() {
        let body = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>InternalError</Code>\
                    <Message>We encountered an internal error. Please try again.</Message>\
                    <RequestId>656c76696e6727732072657175657374</RequestId></Error>";
        assert_eq!(
            completed(body.as_bytes()).unwrap(),
            Completed::Failed(ErrorBody {
                code: "InternalError".to_owned(),
                message: "We encountered an internal error. Please try again.".to_owned(),
            })
        );
    }

    #[test]
    fn completed_refuses_anything_else() {
        assert!(completed(b"").is_err());
        assert!(completed(b"garbage").is_err());
        assert!(completed(b"<Other/>").is_err());
        assert!(completed(&[0xc3, 0x28]).is_err());
    }

    #[test]
    fn white_space_before_the_xml_is_skipped() {
        let done = format!(
            "  \n\n \r\n<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<CompleteMultipartUploadResult xmlns=\"{NS}\"><Key>k</Key></CompleteMultipartUploadResult>"
        );
        assert_eq!(completed(done.as_bytes()).unwrap(), Completed::Done);
        let failed = "\n\n<Error><Code>SlowDown</Code><Message>slow</Message></Error>";
        assert!(
            matches!(completed(failed.as_bytes()).unwrap(), Completed::Failed(e) if e.code == "SlowDown")
        );
        assert_eq!(error(failed.as_bytes()).unwrap().code, "SlowDown");
        let id = " \n<InitiateMultipartUploadResult><UploadId>u</UploadId></InitiateMultipartUploadResult>";
        assert_eq!(upload_id(id.as_bytes()).unwrap(), "u");
    }

    #[test]
    fn uploads_reads_two_uploads() {
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <ListMultipartUploadsResult xmlns=\"{NS}\"><Bucket>b</Bucket>\
             <KeyMarker></KeyMarker><UploadIdMarker></UploadIdMarker>\
             <NextKeyMarker>my-movie.m2ts</NextKeyMarker><NextUploadIdMarker>YW5vdGhlcg</NextUploadIdMarker>\
             <MaxUploads>3</MaxUploads><IsTruncated>true</IsTruncated>\
             <Upload><Key>my-divisor</Key><UploadId>XMgbGlrZSBlbHZpbmcncyBub3QgaGF2aW5nIHRvIGJl</UploadId>\
             <Initiator><ID>arn:aws:iam::111122223333:user/user1</ID><DisplayName>user1</DisplayName></Initiator>\
             <StorageClass>STANDARD</StorageClass><Initiated>2010-11-10T20:48:33.000Z</Initiated></Upload>\
             <Upload><Key>my-movie.m2ts</Key><UploadId>VXBsb2FkIElEIGZvciBlbHZpbmcncyBteS1tb3ZpZS5tMnRzIHVwbG9hZA</UploadId>\
             <StorageClass>STANDARD</StorageClass><Initiated>2010-11-10T20:48:33.000Z</Initiated></Upload>\
             </ListMultipartUploadsResult>"
        );
        let got = uploads(body.as_bytes()).unwrap();
        assert_eq!(
            got.uploads,
            vec![
                (
                    "my-divisor".to_owned(),
                    "XMgbGlrZSBlbHZpbmcncyBub3QgaGF2aW5nIHRvIGJl".to_owned()
                ),
                (
                    "my-movie.m2ts".to_owned(),
                    "VXBsb2FkIElEIGZvciBlbHZpbmcncyBteS1tb3ZpZS5tMnRzIHVwbG9hZA".to_owned()
                ),
            ]
        );
        assert!(got.truncated);
        assert_eq!(got.next_key_marker.as_deref(), Some("my-movie.m2ts"));
        assert_eq!(got.next_upload_id_marker.as_deref(), Some("YW5vdGhlcg"));
    }

    #[test]
    fn uploads_empty_has_no_markers() {
        let body = format!(
            "<ListMultipartUploadsResult xmlns=\"{NS}\"><Bucket>b</Bucket><NextKeyMarker/><NextUploadIdMarker></NextUploadIdMarker><IsTruncated>false</IsTruncated></ListMultipartUploadsResult>"
        );
        assert_eq!(uploads(body.as_bytes()).unwrap(), Uploads::default());
    }

    #[test]
    fn listed_reads_objects() {
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <ListBucketResult xmlns=\"{NS}\"><Name>bucket</Name><Prefix/><KeyCount>2</KeyCount>\
             <MaxKeys>1000</MaxKeys><IsTruncated>false</IsTruncated>\
             <Contents><Key>my-image.jpg</Key><LastModified>2009-10-12T17:50:30.000Z</LastModified>\
             <ETag>&quot;fba9dede5f27731c9771645a39863328&quot;</ETag><Size>434234</Size>\
             <StorageClass>STANDARD</StorageClass></Contents>\
             <Contents><Key>b&amp;c.txt</Key><LastModified>2010-01-02T03:04:05Z</LastModified>\
             <ETag>\"abc\"</ETag><Size>0</Size></Contents></ListBucketResult>"
        );
        let got = listed(body.as_bytes()).unwrap();
        assert_eq!(got.objects.len(), 2);
        assert_eq!(got.objects[0].key, "my-image.jpg");
        assert_eq!(got.objects[0].size, 434234);
        assert_eq!(got.objects[0].etag, "fba9dede5f27731c9771645a39863328");
        assert_eq!(
            got.objects[0].last_modified,
            DateTime::parse_from_rfc3339("2009-10-12T17:50:30Z")
                .unwrap()
                .with_timezone(&Utc)
        );
        assert_eq!(got.objects[1].key, "b&c.txt");
        assert_eq!(got.objects[1].etag, "abc");
        assert!(!got.truncated);
        assert_eq!(got.next_token, None);
        assert!(got.prefixes.is_empty());
    }

    #[test]
    fn listed_empty() {
        let body = format!(
            "<ListBucketResult xmlns=\"{NS}\"><Name>bucket</Name><Prefix>p/</Prefix><KeyCount>0</KeyCount><MaxKeys>1000</MaxKeys><IsTruncated>false</IsTruncated></ListBucketResult>"
        );
        assert_eq!(listed(body.as_bytes()).unwrap(), Listed::default());
    }

    #[test]
    fn listed_truncated_with_token_and_prefixes() {
        let body = format!(
            "<ListBucketResult xmlns=\"{NS}\"><Name>bucket</Name><Prefix>photos/</Prefix><Delimiter>/</Delimiter>\
             <KeyCount>3</KeyCount><MaxKeys>3</MaxKeys><IsTruncated>true</IsTruncated>\
             <NextContinuationToken>1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=</NextContinuationToken>\
             <Contents><Key>photos/a.jpg</Key><LastModified>2020-05-01T10:00:00.000Z</LastModified>\
             <ETag>&quot;e1&quot;</ETag><Size>10</Size></Contents>\
             <CommonPrefixes><Prefix>photos/2019/</Prefix></CommonPrefixes>\
             <CommonPrefixes><Prefix>photos/2020/</Prefix></CommonPrefixes></ListBucketResult>"
        );
        let got = listed(body.as_bytes()).unwrap();
        assert!(got.truncated);
        assert_eq!(
            got.next_token.as_deref(),
            Some("1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=")
        );
        assert_eq!(got.prefixes, vec!["photos/2019/", "photos/2020/"]);
        assert_eq!(got.objects.len(), 1);
        assert_eq!(got.objects[0].key, "photos/a.jpg");
    }

    #[test]
    fn listed_refuses_a_bad_date() {
        let body = "<ListBucketResult><Contents><Key>k</Key><LastModified>yesterday</LastModified><ETag>\"e\"</ETag><Size>1</Size></Contents></ListBucketResult>";
        assert!(listed(body.as_bytes()).is_err());
    }

    #[test]
    fn garbage_empty_and_invalid_bytes_are_errors() {
        for body in [
            &b""[..],
            b"   ",
            b"not xml at all",
            b"<ListBucketResult>",
            &[0xff, 0xfe, 0xfd],
        ] {
            assert!(listed(body).is_err(), "listed {body:?}");
            assert!(uploads(body).is_err(), "uploads {body:?}");
            assert!(upload_id(body).is_err(), "upload_id {body:?}");
            assert!(completed(body).is_err(), "completed {body:?}");
        }
        assert!(listed(b"<Error><Code>c</Code><Message>m</Message></Error>").is_err());
    }

    #[test]
    fn the_message_does_not_repeat_the_whole_body() {
        let body = format!("<Other>{}</Other>", "x".repeat(5000));
        let err = listed(body.as_bytes()).unwrap_err();
        assert!(err.0.chars().count() < 600, "{}", err.0.chars().count());
        assert!(!err.0.contains(&"x".repeat(201)));
    }

    #[test]
    fn complete_body_has_the_exact_text() {
        let body = complete_body(&[(1, "\"etag-1\"".to_owned()), (2, "\"a&b\"".to_owned())]);
        assert_eq!(
            body,
            "<CompleteMultipartUpload>\
             <Part><PartNumber>1</PartNumber><ETag>&quot;etag-1&quot;</ETag></Part>\
             <Part><PartNumber>2</PartNumber><ETag>&quot;a&amp;b&quot;</ETag></Part>\
             </CompleteMultipartUpload>"
        );
    }

    #[test]
    fn complete_body_reads_back() {
        #[derive(Deserialize)]
        struct Back {
            #[serde(rename = "Part")]
            parts: Vec<BackPart>,
        }
        #[derive(Deserialize)]
        struct BackPart {
            #[serde(rename = "PartNumber")]
            number: u32,
            #[serde(rename = "ETag")]
            etag: String,
        }
        let body = complete_body(&[(1, "\"x\"".to_owned()), (2, "\"y&z\"".to_owned())]);
        let back: Back = quick_xml::de::from_str(&body).unwrap();
        assert_eq!(back.parts.len(), 2);
        assert_eq!(back.parts[0].number, 1);
        assert_eq!(back.parts[0].etag, "\"x\"");
        assert_eq!(back.parts[1].etag, "\"y&z\"");
    }
}
