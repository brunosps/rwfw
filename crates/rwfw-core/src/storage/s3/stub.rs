//! A scripted S3 on the loopback, for the tests of the `s3` driver (`docs/specs/r27-storage.md`,
//! sections 3 and 14). Path-style only. It trusts nobody: it signs the request again from what
//! arrived, with its own HMAC and SHA-256 and never the `aws-sigv4` the client uses, and it refuses
//! the checksum headers the design never sends.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State as AxState};
use axum::response::Response;
use chrono::{DateTime, NaiveDateTime, Utc};
use hmac::{Hmac, Mac};
use http::{HeaderMap, StatusCode, header};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode, percent_encode};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::task::AbortHandle;

const XMLNS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";
const MIN_PART: usize = 5 * 1024 * 1024;
/// RFC 3986: only `A-Za-z0-9-._~` stay.
const ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// What the stub holds for a key.
#[derive(Clone, Debug)]
pub(crate) struct StubObject {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub content_disposition: Option<String>,
    pub etag: String,
    pub modified: DateTime<Utc>,
}

/// A request as it arrived, kept even when the stub refused it.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body_len: usize,
}

struct Upload {
    id: String,
    key: String,
    content_type: String,
    content_disposition: Option<String>,
    /// Part number to (bytes, etag).
    parts: BTreeMap<u32, (Vec<u8>, String)>,
}

#[derive(Clone, Copy)]
enum CompleteFault {
    ErrorBody,
    Whitespace,
    Lost,
}

#[derive(Default)]
struct State {
    objects: BTreeMap<String, StubObject>,
    uploads: Vec<Upload>,
    requests: Vec<Seen>,
    fail: VecDeque<u16>,
    complete: VecDeque<CompleteFault>,
    hang: usize,
}

struct Shared {
    bucket: String,
    key_id: String,
    secret: String,
    region: String,
    state: Mutex<State>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub(crate) struct Stub {
    shared: Arc<Shared>,
    port: u16,
    task: AbortHandle,
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Stub {
    /// Listens on 127.0.0.1:0. Path-style only: `/<bucket>` and `/<bucket>/<key>`.
    pub(crate) async fn start(bucket: &str, key_id: &str, secret: &str, region: &str) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let shared = Arc::new(Shared {
            bucket: bucket.to_string(),
            key_id: key_id.to_string(),
            secret: secret.to_string(),
            region: region.to_string(),
            state: Mutex::new(State::default()),
        });
        let app = Router::new().fallback(handle).with_state(shared.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Stub {
            shared,
            port,
            task: task.abort_handle(),
        }
    }

    pub(crate) fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Every request, in order, the refused ones too.
    pub(crate) fn requests(&self) -> Vec<Seen> {
        self.shared.state().requests.clone()
    }

    pub(crate) fn object(&self, key: &str) -> Option<StubObject> {
        self.shared.state().objects.get(key).cloned()
    }

    pub(crate) fn keys(&self) -> Vec<String> {
        self.shared.state().objects.keys().cloned().collect()
    }

    /// The multipart uploads in progress: `(key, upload_id)`, oldest first.
    pub(crate) fn uploads(&self) -> Vec<(String, String)> {
        self.shared
            .state()
            .uploads
            .iter()
            .map(|upload| (upload.key.clone(), upload.id.clone()))
            .collect()
    }

    pub(crate) fn seed(&self, key: &str, bytes: &[u8], content_type: &str) {
        self.shared.state().objects.insert(
            key.to_string(),
            new_object(bytes.to_vec(), content_type, None),
        );
    }

    /// The next `times` requests, whatever they are, answer `status` with an XML `Error`
    /// (`InternalError`, or `SlowDown` for 503), before the signature is even looked at.
    pub(crate) fn fail_next(&self, times: usize, status: u16) {
        let mut state = self.shared.state();
        for _ in 0..times {
            state.fail.push_back(status);
        }
    }

    /// The next Complete answers 200 with an `Error` in the body, and does nothing.
    pub(crate) fn complete_error_once(&self) {
        self.shared
            .state()
            .complete
            .push_back(CompleteFault::ErrorBody);
    }

    /// The next Complete answers with white space before the XML, and does its work.
    pub(crate) fn complete_whitespace_once(&self) {
        self.shared
            .state()
            .complete
            .push_back(CompleteFault::Whitespace);
    }

    /// The next Complete does its work and answers 500: a retry finds no upload.
    pub(crate) fn complete_lost_once(&self) {
        self.shared.state().complete.push_back(CompleteFault::Lost);
    }

    /// The next request is read and never answered.
    pub(crate) fn hang_next(&self) {
        self.shared.state().hang += 1;
    }
}

fn new_object(bytes: Vec<u8>, content_type: &str, disposition: Option<String>) -> StubObject {
    StubObject {
        etag: etag(&bytes),
        bytes,
        content_type: content_type.to_string(),
        content_disposition: disposition,
        modified: Utc::now(),
    }
}

// ---- small helpers ----

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The stub's ETag (no quotes): the first half of the SHA-256.
fn etag(bytes: &[u8]) -> String {
    sha256_hex(bytes)[..32].to_string()
}

/// SigV4's signature of `canonical_request`: the string to sign, the key derived from `secret`
/// along `scope` (`date/region/service/aws4_request`), and its HMAC, in hex.
fn sigv4_signature(secret: &str, scope: &str, amz_date: &str, canonical_request: &str) -> String {
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let mut fields = scope.split('/');
    let date = fields.next().unwrap_or_default();
    let mut key = hmac(format!("AWS4{secret}").as_bytes(), date);
    for field in fields {
        key = hmac(&key, field);
    }
    hex(&hmac(&key, &to_sign))
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn error(status: u16, code: &str, message: &str) -> Response {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{code}</Code><Message>{}</Message>\
         <RequestId>stub</RequestId></Error>",
        escape(message)
    );
    xml_response(status, body)
}

fn xml_response(status: u16, body: String) -> Response {
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(header::CONTENT_TYPE, "application/xml")
        .body(Body::from(body))
        .expect("a response")
}

/// A success XML: the declaration, and the root with the namespace.
fn success_xml(root: &str, inner: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{root} xmlns=\"{XMLNS}\">{inner}</{root}>"
    )
}

fn empty(status: u16) -> Response {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .expect("a response")
}

fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&format!("</{name}>"))?;
    Some(&text[start..start + end])
}

/// `<Part>` blocks of a Complete body: `(PartNumber, ETag without quotes)`, by plain text search.
fn parse_parts(body: &str) -> Option<Vec<(u32, String)>> {
    let mut parts = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<Part>") {
        let after = &rest[start + "<Part>".len()..];
        let end = after.find("</Part>")?;
        let part = &after[..end];
        let number = tag(part, "PartNumber")?.trim().parse().ok()?;
        let etag = unescape(tag(part, "ETag")?.trim())
            .trim_matches('"')
            .to_string();
        parts.push((number, etag));
        rest = &after[end + "</Part>".len()..];
    }
    (!parts.is_empty()).then_some(parts)
}

/// The query as it came: decoded name and value, in order. A name without `=` has an empty value.
struct Query(Vec<(Vec<u8>, Vec<u8>)>);

impl Query {
    fn parse(raw: &str) -> Query {
        let decode = |text: &str| percent_decode(text.as_bytes()).collect::<Vec<u8>>();
        Query(
            raw.split('&')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                    (decode(name), decode(value))
                })
                .collect(),
        )
    }

    fn get(&self, name: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(key, _)| key == name.as_bytes())
            .map(|(_, value)| String::from_utf8_lossy(value).into_owned())
    }

    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(key, _)| key == name.as_bytes())
    }

    /// Names and values encoded again, sorted by name and then by value; `skip` is left out.
    fn canonical(&self, skip: Option<&str>) -> String {
        let mut pairs: Vec<(String, String)> = self
            .0
            .iter()
            .filter(|(name, _)| skip.is_none_or(|skip| name != skip.as_bytes()))
            .map(|(name, value)| {
                (
                    percent_encode(name, ENCODE).to_string(),
                    percent_encode(value, ENCODE).to_string(),
                )
            })
            .collect();
        pairs.sort();
        pairs
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("&")
    }
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
}

// ---- the server ----

async fn handle(AxState(shared): AxState<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
        return error(400, "IncompleteBody", "the body did not arrive");
    };
    let path = parts.uri.path().to_string();
    let raw_query = parts.uri.query().unwrap_or("").to_string();
    let (hang, fail) = {
        let mut state = shared.state();
        state.requests.push(Seen {
            method: parts.method.to_string(),
            path: path.clone(),
            query: raw_query.clone(),
            headers: parts
                .headers
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_string(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
                .collect(),
            body_len: body.len(),
        });
        let hang = if state.hang > 0 {
            state.hang -= 1;
            true
        } else {
            false
        };
        (hang, if hang { None } else { state.fail.pop_front() })
    };
    if hang {
        std::future::pending::<()>().await;
    }
    let is_head = parts.method == http::Method::HEAD;
    let response = match fail {
        Some(status) => {
            let code = if status == 503 {
                "SlowDown"
            } else {
                "InternalError"
            };
            error(status, code, "injected failure")
        }
        None => {
            let query = Query::parse(&raw_query);
            let request = Incoming {
                method: parts.method.as_str(),
                path: &path,
                query: &query,
                headers: &parts.headers,
                body: &body,
            };
            match shared.check(&request) {
                Err(response) => response,
                Ok(()) => shared.route(&request),
            }
        }
    };
    if is_head && !response.status().is_success() {
        let (head, _) = response.into_parts();
        return Response::from_parts(head, Body::empty());
    }
    response
}

struct Incoming<'a> {
    method: &'a str,
    path: &'a str,
    query: &'a Query,
    headers: &'a HeaderMap,
    body: &'a Bytes,
}

impl Shared {
    /// The checksum headers, and then the signature, in the header or in the query.
    fn check(&self, request: &Incoming) -> Result<(), Response> {
        for name in request.headers.keys() {
            let name = name.as_str();
            if name.starts_with("x-amz-checksum-")
                || name == "x-amz-sdk-checksum-algorithm"
                || name == "content-md5"
            {
                return Err(error(400, "InvalidRequest", "no checksum header"));
            }
        }
        if let Some(authorization) = header_text(request.headers, "authorization") {
            return self.check_header(request, &authorization);
        }
        if request.query.has("X-Amz-Algorithm") || request.query.has("X-Amz-Signature") {
            return self.check_query(request);
        }
        Err(error(403, "AccessDenied", "Access Denied"))
    }

    fn check_scope(&self, credential: &str, amz_date: &str) -> Result<String, Response> {
        let (id, scope) = credential
            .split_once('/')
            .ok_or_else(|| error(400, "AuthorizationHeaderMalformed", "the credential"))?;
        if id != self.key_id {
            return Err(error(403, "InvalidAccessKeyId", "unknown access key id"));
        }
        let fields: Vec<&str> = scope.split('/').collect();
        if fields.len() != 4
            || fields[1] != self.region
            || fields[2] != "s3"
            || fields[3] != "aws4_request"
            || !amz_date.starts_with(fields[0])
        {
            return Err(error(
                403,
                "SignatureDoesNotMatch",
                "the credential scope does not match",
            ));
        }
        Ok(scope.to_string())
    }

    fn signature(&self, scope: &str, amz_date: &str, canonical_request: &str) -> String {
        sigv4_signature(&self.secret, scope, amz_date, canonical_request)
    }

    fn canonical_request(request: &Incoming, query: &str, signed: &str, body_hash: &str) -> String {
        let headers: String = signed
            .split(';')
            .map(|name| {
                let values: Vec<String> = request
                    .headers
                    .get_all(name)
                    .iter()
                    .map(|value| String::from_utf8_lossy(value.as_bytes()).trim().to_string())
                    .collect();
                format!("{name}:{}\n", values.join(","))
            })
            .collect();
        format!(
            "{}\n{}\n{query}\n{headers}\n{signed}\n{body_hash}",
            request.method, request.path
        )
    }

    fn check_header(&self, request: &Incoming, authorization: &str) -> Result<(), Response> {
        let malformed = || {
            error(
                400,
                "AuthorizationHeaderMalformed",
                "the Authorization header",
            )
        };
        let fields: BTreeMap<&str, &str> = authorization
            .strip_prefix("AWS4-HMAC-SHA256 ")
            .ok_or_else(malformed)?
            .split(',')
            .filter_map(|field| field.trim().split_once('='))
            .collect();
        let credential = fields.get("Credential").ok_or_else(malformed)?;
        let signed = fields.get("SignedHeaders").ok_or_else(malformed)?;
        let given = fields.get("Signature").ok_or_else(malformed)?;
        let amz_date = header_text(request.headers, "x-amz-date")
            .ok_or_else(|| error(403, "AccessDenied", "x-amz-date is missing"))?;
        let body_hash = header_text(request.headers, "x-amz-content-sha256").ok_or_else(|| {
            error(
                400,
                "InvalidRequest",
                "x-amz-content-sha256 must be specified",
            )
        })?;
        for name in ["host", "x-amz-date", "x-amz-content-sha256"] {
            if !signed.split(';').any(|signed| signed == name) {
                return Err(error(
                    403,
                    "SignatureDoesNotMatch",
                    &format!("{name} is not among the signed headers"),
                ));
            }
        }
        let scope = self.check_scope(credential, &amz_date)?;
        let canonical =
            Self::canonical_request(request, &request.query.canonical(None), signed, &body_hash);
        if self.signature(&scope, &amz_date, &canonical) != *given {
            return Err(error(
                403,
                "SignatureDoesNotMatch",
                "the request signature does not match",
            ));
        }
        if body_hash == "UNSIGNED-PAYLOAD" {
            return Ok(());
        }
        if body_hash.len() == 64 && body_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            if body_hash.to_ascii_lowercase() != sha256_hex(request.body) {
                return Err(error(
                    400,
                    "XAmzContentSHA256Mismatch",
                    "the provided x-amz-content-sha256 does not match what was computed",
                ));
            }
            return Ok(());
        }
        Err(error(
            400,
            "InvalidArgument",
            "x-amz-content-sha256 must be a SHA-256 or UNSIGNED-PAYLOAD",
        ))
    }

    fn check_query(&self, request: &Incoming) -> Result<(), Response> {
        let param = |name: &str| {
            request.query.get(name).ok_or_else(|| {
                error(
                    400,
                    "AuthorizationQueryParametersError",
                    &format!("{name} is missing"),
                )
            })
        };
        if param("X-Amz-Algorithm")? != "AWS4-HMAC-SHA256" {
            return Err(error(
                400,
                "AuthorizationQueryParametersError",
                "unsupported X-Amz-Algorithm",
            ));
        }
        let credential = param("X-Amz-Credential")?;
        let amz_date = param("X-Amz-Date")?;
        let expires: i64 = param("X-Amz-Expires")?.parse().map_err(|_| {
            error(
                400,
                "AuthorizationQueryParametersError",
                "X-Amz-Expires is not a number",
            )
        })?;
        let signed = param("X-Amz-SignedHeaders")?;
        let given = param("X-Amz-Signature")?;
        if !signed.split(';').any(|name| name == "host") {
            return Err(error(
                403,
                "SignatureDoesNotMatch",
                "host is not among the signed headers",
            ));
        }
        let scope = self.check_scope(&credential, &amz_date)?;
        let canonical = Self::canonical_request(
            request,
            &request.query.canonical(Some("X-Amz-Signature")),
            &signed,
            "UNSIGNED-PAYLOAD",
        );
        if self.signature(&scope, &amz_date, &canonical) != given {
            return Err(error(
                403,
                "SignatureDoesNotMatch",
                "the request signature does not match",
            ));
        }
        let signed_at = NaiveDateTime::parse_from_str(&amz_date, "%Y%m%dT%H%M%SZ")
            .map_err(|_| {
                error(
                    400,
                    "AuthorizationQueryParametersError",
                    "X-Amz-Date is not valid",
                )
            })?
            .and_utc();
        if signed_at + chrono::Duration::seconds(expires) < Utc::now() {
            return Err(error(403, "AccessDenied", "Request has expired"));
        }
        Ok(())
    }

    fn route(&self, request: &Incoming) -> Response {
        let Some(rest) = request.path.strip_prefix('/') else {
            return error(400, "InvalidURI", "the path");
        };
        let (bucket, key) = rest.split_once('/').unwrap_or((rest, ""));
        if bucket != self.bucket {
            return error(404, "NoSuchBucket", "The specified bucket does not exist");
        }
        let query = request.query;
        let mut state = self.state();
        if key.is_empty() {
            return match request.method {
                "HEAD" => empty(200),
                "GET" if query.has("uploads") => list_uploads(&state, &self.bucket, query),
                "GET" if query.get("list-type").as_deref() == Some("2") => {
                    list_objects(&state, &self.bucket, query)
                }
                _ => error(501, "NotImplemented", "not an operation of the stub"),
            };
        }
        let upload_id = query.get("uploadId");
        match (request.method, upload_id) {
            ("PUT", None) => put_object(&mut state, key, request),
            ("PUT", Some(id)) => upload_part(&mut state, key, &id, request),
            ("POST", None) if query.has("uploads") => {
                create_upload(&mut state, &self.bucket, key, request)
            }
            ("POST", Some(id)) => complete_upload(&mut state, &self.bucket, key, &id, request),
            ("DELETE", Some(id)) => abort_upload(&mut state, key, &id),
            ("DELETE", None) => {
                state.objects.remove(key);
                empty(204)
            }
            ("GET", None) => get_object(&state, key, request, false),
            ("HEAD", None) => get_object(&state, key, request, true),
            _ => error(501, "NotImplemented", "not an operation of the stub"),
        }
    }
}

fn put_object(state: &mut State, key: &str, request: &Incoming) -> Response {
    if header_text(request.headers, "if-none-match").as_deref() == Some("*")
        && state.objects.contains_key(key)
    {
        return precondition_failed();
    }
    let object = new_object(
        request.body.to_vec(),
        &header_text(request.headers, "content-type")
            .unwrap_or_else(|| "binary/octet-stream".to_string()),
        header_text(request.headers, "content-disposition"),
    );
    let etag = object.etag.clone();
    state.objects.insert(key.to_string(), object);
    Response::builder()
        .status(200)
        .header(header::ETAG, format!("\"{etag}\""))
        .body(Body::empty())
        .expect("a response")
}

fn precondition_failed() -> Response {
    error(
        412,
        "PreconditionFailed",
        "At least one of the pre-conditions you specified did not hold",
    )
}

fn no_such_upload() -> Response {
    error(404, "NoSuchUpload", "The specified upload does not exist")
}

fn create_upload(state: &mut State, bucket: &str, key: &str, request: &Incoming) -> Response {
    let id = uuid::Uuid::now_v7().simple().to_string();
    state.uploads.push(Upload {
        id: id.clone(),
        key: key.to_string(),
        content_type: header_text(request.headers, "content-type")
            .unwrap_or_else(|| "binary/octet-stream".to_string()),
        content_disposition: header_text(request.headers, "content-disposition"),
        parts: BTreeMap::new(),
    });
    xml_response(
        200,
        success_xml(
            "InitiateMultipartUploadResult",
            &format!(
                "<Bucket>{}</Bucket><Key>{}</Key><UploadId>{id}</UploadId>",
                escape(bucket),
                escape(key)
            ),
        ),
    )
}

fn upload_part(state: &mut State, key: &str, id: &str, request: &Incoming) -> Response {
    let number = request
        .query
        .get("partNumber")
        .and_then(|number| number.parse::<u32>().ok())
        .filter(|number| (1..=10_000).contains(number));
    let Some(number) = number else {
        return error(
            400,
            "InvalidArgument",
            "partNumber must be between 1 and 10000",
        );
    };
    let Some(upload) = state
        .uploads
        .iter_mut()
        .find(|upload| upload.id == id && upload.key == key)
    else {
        return no_such_upload();
    };
    let etag = etag(request.body);
    upload
        .parts
        .insert(number, (request.body.to_vec(), etag.clone()));
    Response::builder()
        .status(200)
        .header(header::ETAG, format!("\"{etag}\""))
        .body(Body::empty())
        .expect("a response")
}

fn abort_upload(state: &mut State, key: &str, id: &str) -> Response {
    match state
        .uploads
        .iter()
        .position(|upload| upload.id == id && upload.key == key)
    {
        Some(index) => {
            state.uploads.remove(index);
            empty(204)
        }
        None => no_such_upload(),
    }
}

fn complete_upload(
    state: &mut State,
    bucket: &str,
    key: &str,
    id: &str,
    request: &Incoming,
) -> Response {
    let fault = state.complete.pop_front();
    if let Some(CompleteFault::ErrorBody) = fault {
        return error(
            200,
            "InternalError",
            "We encountered an internal error. Please try again.",
        );
    }
    let Some(index) = state
        .uploads
        .iter()
        .position(|upload| upload.id == id && upload.key == key)
    else {
        return no_such_upload();
    };
    if header_text(request.headers, "if-none-match").as_deref() == Some("*")
        && state.objects.contains_key(key)
    {
        return precondition_failed();
    }
    let Some(listed) = parse_parts(&String::from_utf8_lossy(request.body)) else {
        return error(400, "MalformedXML", "the Complete body has no valid <Part>");
    };
    let upload = &state.uploads[index];
    let mut joined = Vec::new();
    let mut etags = String::new();
    let mut first_size = None;
    let mut last_number = 0;
    for (position, (number, given)) in listed.iter().enumerate() {
        if *number <= last_number {
            return error(
                400,
                "InvalidPartOrder",
                "The list of parts was not in ascending order",
            );
        }
        last_number = *number;
        let Some((bytes, stored)) = upload.parts.get(number) else {
            return error(
                400,
                "InvalidPart",
                &format!("part {number} was not uploaded"),
            );
        };
        if stored != given {
            return error(
                400,
                "InvalidPart",
                &format!("the ETag of part {number} does not match"),
            );
        }
        if position + 1 < listed.len() {
            if bytes.len() < MIN_PART {
                return error(
                    400,
                    "EntityTooSmall",
                    "Your proposed upload is smaller than the minimum allowed size",
                );
            }
            if *first_size.get_or_insert(bytes.len()) != bytes.len() {
                return error(
                    400,
                    "InvalidPart",
                    "all parts but the last must have the same size",
                );
            }
        }
        etags.push_str(stored);
        joined.extend_from_slice(bytes);
    }
    let upload = state.uploads.remove(index);
    let mut object = new_object(joined, &upload.content_type, upload.content_disposition);
    object.etag = format!("{}-{}", &sha256_hex(etags.as_bytes())[..32], listed.len());
    let etag = object.etag.clone();
    state.objects.insert(key.to_string(), object);
    if let Some(CompleteFault::Lost) = fault {
        return error(
            500,
            "InternalError",
            "We encountered an internal error. Please try again.",
        );
    }
    let mut body = success_xml(
        "CompleteMultipartUploadResult",
        &format!(
            "<Location>http://stub/{0}/{1}</Location><Bucket>{0}</Bucket><Key>{1}</Key>\
             <ETag>&quot;{etag}&quot;</ETag>",
            escape(bucket),
            escape(key)
        ),
    );
    if let Some(CompleteFault::Whitespace) = fault {
        body.insert_str(0, "\n \n  ");
    }
    xml_response(200, body)
}

fn list_uploads(state: &State, bucket: &str, query: &Query) -> Response {
    let prefix = query.get("prefix").unwrap_or_default();
    let mut matching: Vec<&Upload> = state
        .uploads
        .iter()
        .filter(|upload| upload.key.starts_with(&prefix))
        .collect();
    matching.sort_by(|a, b| a.key.cmp(&b.key));
    let uploads: String = matching
        .iter()
        .map(|upload| {
            format!(
                "<Upload><Key>{}</Key><UploadId>{}</UploadId></Upload>",
                escape(&upload.key),
                upload.id
            )
        })
        .collect();
    xml_response(
        200,
        success_xml(
            "ListMultipartUploadsResult",
            &format!(
                "<Bucket>{}</Bucket><Prefix>{}</Prefix><MaxUploads>1000</MaxUploads>\
                 <IsTruncated>false</IsTruncated>{uploads}",
                escape(bucket),
                escape(&prefix)
            ),
        ),
    )
}

fn list_objects(state: &State, bucket: &str, query: &Query) -> Response {
    let prefix = query.get("prefix").unwrap_or_default();
    let token = query.get("continuation-token");
    let after = token.clone().or_else(|| query.get("start-after"));
    let max: usize = match query.get("max-keys") {
        None => 1000,
        Some(max) => match max.parse() {
            Ok(max) => max,
            Err(_) => return error(400, "InvalidArgument", "max-keys is not a number"),
        },
    };
    let mut found: Vec<(&String, &StubObject)> = state
        .objects
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .filter(|(key, _)| after.as_ref().is_none_or(|after| *key > after))
        .take(max.saturating_add(1))
        .collect();
    let truncated = found.len() > max;
    found.truncate(max);
    let contents: String = found
        .iter()
        .map(|(key, object)| {
            format!(
                "<Contents><Key>{}</Key><LastModified>{}</LastModified><ETag>&quot;{}&quot;</ETag>\
                 <Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
                escape(key),
                object.modified.format("%Y-%m-%dT%H:%M:%S%.3fZ"),
                object.etag,
                object.bytes.len()
            )
        })
        .collect();
    let mut inner = format!(
        "<Name>{}</Name><Prefix>{}</Prefix><KeyCount>{}</KeyCount><MaxKeys>{max}</MaxKeys>\
         <IsTruncated>{truncated}</IsTruncated>",
        escape(bucket),
        escape(&prefix),
        found.len()
    );
    if let Some(token) = &token {
        inner.push_str(&format!(
            "<ContinuationToken>{}</ContinuationToken>",
            escape(token)
        ));
    }
    if truncated && let Some((last, _)) = found.last() {
        inner.push_str(&format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            escape(last)
        ));
    }
    inner.push_str(&contents);
    xml_response(200, success_xml("ListBucketResult", &inner))
}

/// `Range: bytes=a-b | a- | -n` against a length: the inclusive bounds, `Err` when unsatisfiable,
/// `Ok(None)` when the header is not one this stub reads (then the whole object goes out).
fn parse_range(value: &str, len: usize) -> Result<Option<(usize, usize)>, ()> {
    let Some(spec) = value.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    let Some((from, to)) = spec.split_once('-') else {
        return Ok(None);
    };
    if from.is_empty() {
        let Ok(count) = to.parse::<usize>() else {
            return Ok(None);
        };
        if count == 0 || len == 0 {
            return Err(());
        }
        return Ok(Some((len.saturating_sub(count), len - 1)));
    }
    let Ok(from) = from.parse::<usize>() else {
        return Ok(None);
    };
    let to = if to.is_empty() {
        usize::MAX
    } else {
        match to.parse::<usize>() {
            Ok(to) => to,
            Err(_) => return Ok(None),
        }
    };
    if to < from {
        return Ok(None);
    }
    if from >= len {
        return Err(());
    }
    Ok(Some((from, to.min(len - 1))))
}

fn get_object(state: &State, key: &str, request: &Incoming, head: bool) -> Response {
    // A signed request may ask for other headers in the answer (`response-*`), as S3 does.
    let content_type = request.query.get("response-content-type");
    let disposition = request.query.get("response-content-disposition");
    let Some(object) = state.objects.get(key) else {
        return error(404, "NoSuchKey", "The specified key does not exist.");
    };
    let len = object.bytes.len();
    let range = match header_text(request.headers, "range") {
        None => None,
        Some(value) => match parse_range(&value, len) {
            Ok(range) => range,
            Err(()) => {
                return error(
                    416,
                    "InvalidRange",
                    "The requested range is not satisfiable",
                );
            }
        },
    };
    let mut builder = Response::builder()
        .header(
            header::CONTENT_TYPE,
            content_type.as_deref().unwrap_or(&object.content_type),
        )
        .header(header::ETAG, format!("\"{}\"", object.etag))
        .header(header::ACCEPT_RANGES, "bytes")
        .header(
            header::LAST_MODIFIED,
            object
                .modified
                .format("%a, %d %b %Y %H:%M:%S GMT")
                .to_string(),
        );
    if let Some(disposition) = disposition.as_ref().or(object.content_disposition.as_ref()) {
        builder = builder.header(header::CONTENT_DISPOSITION, disposition);
    }
    let (status, slice) = match range {
        Some((from, to)) => {
            builder = builder.header(header::CONTENT_RANGE, format!("bytes {from}-{to}/{len}"));
            (206, &object.bytes[from..=to])
        }
        None => (200, &object.bytes[..]),
    };
    let builder = builder
        .status(status)
        .header(header::CONTENT_LENGTH, slice.len());
    if head {
        builder.body(Body::empty())
    } else {
        builder.body(Body::from(slice.to_vec()))
    }
    .expect("a response")
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use aws_credential_types::Credentials;
    use aws_sigv4::http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SignatureLocation,
        SigningSettings, UriPathNormalizationMode, sign,
    };
    use aws_sigv4::sign::v4;

    use super::*;

    /// Cases of the AWS signing test suite (aws-c-auth, as `aws-sigv4` 1.7.1 ships it in
    /// `aws-signing-test-suite/v4/`), copied from its files: the request's first line, the first
    /// line of the presigned request, and the canonical request and signature of each mode. The
    /// stub checks every signature the driver makes; this checks the stub against AWS.
    struct SuiteCase {
        name: &'static str,
        request_line: &'static str,
        query_request_line: &'static str,
        header_canonical: &'static str,
        header_signature: &'static str,
        query_canonical: &'static str,
        query_signature: &'static str,
    }

    const SUITE_SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const SUITE_SCOPE: &str = "20150830/us-east-1/service/aws4_request";
    const SUITE_DATE: &str = "20150830T123600Z";

    const SUITE: &[SuiteCase] = &[
        SuiteCase {
            name: r#"get-space-unnormalized"#,
            request_line: r#"GET /example space/ HTTP/1.1"#,
            query_request_line: r#"GET /example space/?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-SignedHeaders=host&X-Amz-Expires=3600&X-Amz-Signature=7a1f416954786484c9824d93c1f26ef64acb9b1b6c9154d08c9f07d0e394abf6 HTTP/1.1"#,
            header_canonical: r#"GET
/example%20space/

host:example.amazonaws.com
x-amz-date:20150830T123600Z

host;x-amz-date
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            header_signature: r#"652487583200325589f1fba4c7e578f72c47cb61beeca81406b39ddec1366741"#,
            query_canonical: r#"GET
/example%20space/
X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host
host:example.amazonaws.com

host
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            query_signature: r#"7a1f416954786484c9824d93c1f26ef64acb9b1b6c9154d08c9f07d0e394abf6"#,
        },
        SuiteCase {
            name: r#"get-utf8"#,
            request_line: r#"GET /ሴ HTTP/1.1"#,
            query_request_line: r#"GET /ሴ?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-SignedHeaders=host&X-Amz-Expires=3600&X-Amz-Signature=10eae3f14a260bd3911cc6d008d3c576d143b05b62f09782a7a4b37f52178e44 HTTP/1.1"#,
            header_canonical: r#"GET
/%E1%88%B4

host:example.amazonaws.com
x-amz-date:20150830T123600Z

host;x-amz-date
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            header_signature: r#"8318018e0b0f223aa2bbf98705b62bb787dc9c0e678f255a891fd03141be5d85"#,
            query_canonical: r#"GET
/%E1%88%B4
X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host
host:example.amazonaws.com

host
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            query_signature: r#"10eae3f14a260bd3911cc6d008d3c576d143b05b62f09782a7a4b37f52178e44"#,
        },
        SuiteCase {
            name: r#"get-vanilla-utf8-query"#,
            request_line: r#"GET /?ሴ=bar HTTP/1.1"#,
            query_request_line: r#"GET /?ሴ=bar&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-SignedHeaders=host&X-Amz-Expires=3600&X-Amz-Signature=0bdd809b1519ac4f0c1dc3540e2cc46bd0c7f778eda408b2ebf3b913d21ff600 HTTP/1.1"#,
            header_canonical: r#"GET
/
%E1%88%B4=bar
host:example.amazonaws.com
x-amz-date:20150830T123600Z

host;x-amz-date
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            header_signature: r#"2cdec8eed098649ff3a119c94853b13c643bcf08f8b0a1d91e12c9027818dd04"#,
            query_canonical: r#"GET
/
%E1%88%B4=bar&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host
host:example.amazonaws.com

host
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            query_signature: r#"0bdd809b1519ac4f0c1dc3540e2cc46bd0c7f778eda408b2ebf3b913d21ff600"#,
        },
        SuiteCase {
            name: r#"get-vanilla-query-order-encoded"#,
            request_line: r#"GET /?Param-3=Value3&Param=Value2&%E1%88%B4=Value1 HTTP/1.1"#,
            query_request_line: r#"GET /?Param-3=Value3&Param=Value2&%E1%88%B4=Value1&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-SignedHeaders=host&X-Amz-Expires=3600&X-Amz-Signature=c5f1848ceec943ac2ca68ee720460c23aaae30a2300586597ada94c4a65e4787 HTTP/1.1"#,
            header_canonical: r#"GET
/
%E1%88%B4=Value1&Param=Value2&Param-3=Value3
host:example.amazonaws.com
x-amz-date:20150830T123600Z

host;x-amz-date
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            header_signature: r#"371d3713e185cc334048618a97f809c9ffe339c62934c032af5a0e595648fcac"#,
            query_canonical: r#"GET
/
%E1%88%B4=Value1&Param=Value2&Param-3=Value3&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host
host:example.amazonaws.com

host
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            query_signature: r#"c5f1848ceec943ac2ca68ee720460c23aaae30a2300586597ada94c4a65e4787"#,
        },
        SuiteCase {
            name: r#"get-vanilla-query-unreserved"#,
            request_line: r#"GET /?-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz=-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz HTTP/1.1"#,
            query_request_line: r#"GET /?-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz=-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-SignedHeaders=host&X-Amz-Expires=3600&X-Amz-Signature=8e76a88a7433637b12778d5592799b29ad21ecd6cf6325051c21d86f0acda2bf HTTP/1.1"#,
            header_canonical: r#"GET
/
-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz=-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz
host:example.amazonaws.com
x-amz-date:20150830T123600Z

host;x-amz-date
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            header_signature: r#"9c3e54bfcdf0b19771a7f523ee5669cdf59bc7cc0884027167c21bb143a40197"#,
            query_canonical: r#"GET
/
-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz=-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fservice%2Faws4_request&X-Amz-Date=20150830T123600Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host
host:example.amazonaws.com

host
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"#,
            query_signature: r#"8e76a88a7433637b12778d5592799b29ad21ecd6cf6325051c21d86f0acda2bf"#,
        },
    ];

    /// The raw query of an HTTP request line (`GET /path?query HTTP/1.1`).
    fn query_of(line: &str) -> &str {
        let target = line
            .strip_prefix("GET ")
            .and_then(|rest| rest.strip_suffix(" HTTP/1.1"))
            .expect("a GET request line");
        target.split_once('?').map_or("", |(_, query)| query)
    }

    #[test]
    fn the_stubs_signing_matches_the_aws_suite() {
        for case in SUITE {
            let line =
                |text: &str, n: usize| text.split('\n').nth(n).unwrap_or_default().to_string();
            // The canonical query, of the plain request and of the presigned one.
            assert_eq!(
                Query::parse(query_of(case.request_line)).canonical(None),
                line(case.header_canonical, 2),
                "{}: header-mode query",
                case.name
            );
            assert_eq!(
                Query::parse(query_of(case.query_request_line)).canonical(Some("X-Amz-Signature")),
                line(case.query_canonical, 2),
                "{}: query-mode query",
                case.name
            );
            // The key, the string to sign and the HMAC.
            assert_eq!(
                sigv4_signature(SUITE_SECRET, SUITE_SCOPE, SUITE_DATE, case.header_canonical),
                case.header_signature,
                "{}: header-mode signature",
                case.name
            );
            assert_eq!(
                sigv4_signature(SUITE_SECRET, SUITE_SCOPE, SUITE_DATE, case.query_canonical),
                case.query_signature,
                "{}: query-mode signature",
                case.name
            );
        }
    }

    const KEY_ID: &str = "AKIDEXAMPLE";
    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const REGION: &str = "us-east-1";
    const BUCKET: &str = "files";

    struct Reply {
        status: u16,
        headers: HeaderMap,
        body: Vec<u8>,
    }

    impl Reply {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.body).into_owned()
        }

        fn header(&self, name: &str) -> &str {
            self.headers
                .get(name)
                .unwrap_or_else(|| panic!("no header {name}: {:?}", self.headers))
                .to_str()
                .unwrap()
        }
    }

    fn settings() -> SigningSettings {
        let mut settings = SigningSettings::default();
        settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
        settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
        settings.percent_encoding_mode = PercentEncodingMode::Single;
        settings
    }

    fn params<'a>(
        identity: &'a aws_smithy_runtime_api::client::identity::Identity,
        key_region: &'a str,
        time: SystemTime,
        settings: SigningSettings,
    ) -> aws_sigv4::http_request::SigningParams<'a> {
        v4::SigningParams::builder()
            .identity(identity)
            .region(key_region)
            .name("s3")
            .time(time)
            .settings(settings)
            .build()
            .expect("signing params")
            .into()
    }

    /// The headers that sign `method url`: `authorization`, `x-amz-date`, `x-amz-content-sha256`.
    /// `hash` is the SHA-256 of the body (`Precomputed`), or `None` for `UNSIGNED-PAYLOAD`.
    fn sign_headers(
        key_id: &str,
        method: &str,
        url: &str,
        extra: &[(&str, &str)],
        hash: Option<&str>,
    ) -> Vec<(String, String)> {
        let identity = Credentials::new(key_id, SECRET, None, None, "test").into();
        let params = params(&identity, REGION, SystemTime::now(), settings());
        let body = match hash {
            Some(hash) => SignableBody::Precomputed(hash.to_string()),
            None => SignableBody::UnsignedPayload,
        };
        let request =
            SignableRequest::new(method, url, extra.iter().map(|(k, v)| (*k, *v)), body).unwrap();
        let (instructions, _) = sign(request, &params).unwrap().into_parts();
        let mut signed = http::Request::builder()
            .method(method)
            .uri(url)
            .body(())
            .unwrap();
        instructions.apply_to_request_http1x(&mut signed);
        let mut headers: Vec<(String, String)> = signed
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
            .collect();
        headers.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        headers
    }

    /// The pre-signed URL: the signature in the query, `UNSIGNED-PAYLOAD`, `host` signed.
    fn presign(method: &str, url: &str, at: SystemTime, expires: Duration) -> String {
        let identity = Credentials::new(KEY_ID, SECRET, None, None, "test").into();
        let mut settings = settings();
        settings.signature_location = SignatureLocation::QueryParams;
        settings.expires_in = Some(expires);
        let params = params(&identity, REGION, at, settings);
        let request = SignableRequest::new(
            method,
            url,
            std::iter::empty::<(&str, &str)>(),
            SignableBody::UnsignedPayload,
        )
        .unwrap();
        let (instructions, _) = sign(request, &params).unwrap().into_parts();
        let mut signed = http::Request::builder()
            .method(method)
            .uri(url)
            .body(())
            .unwrap();
        instructions.apply_to_request_http1x(&mut signed);
        signed.uri().to_string()
    }

    struct Rig {
        stub: Stub,
        http: reqwest::Client,
    }

    impl Rig {
        async fn new() -> Rig {
            Rig {
                stub: Stub::start(BUCKET, KEY_ID, SECRET, REGION).await,
                http: reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(10))
                    .build()
                    .unwrap(),
            }
        }

        fn url(&self, path_and_query: &str) -> String {
            format!("{}{path_and_query}", self.stub.endpoint())
        }

        async fn raw(
            &self,
            method: &str,
            url: &str,
            headers: Vec<(String, String)>,
            body: Vec<u8>,
        ) -> Reply {
            let mut request = self.http.request(method.parse().unwrap(), url).body(body);
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let response = request.send().await.expect("the stub answered");
            Reply {
                status: response.status().as_u16(),
                headers: response.headers().clone(),
                body: response.bytes().await.expect("a body").to_vec(),
            }
        }

        /// A request signed in the header, the way the driver will send it.
        async fn call(
            &self,
            method: &str,
            path_and_query: &str,
            extra: &[(&str, &str)],
            body: &[u8],
        ) -> Reply {
            let url = self.url(path_and_query);
            let hash =
                (!body.is_empty() || method == "PUT" || method == "POST").then(|| sha256_hex(body));
            let headers = sign_headers(KEY_ID, method, &url, extra, hash.as_deref());
            self.raw(method, &url, headers, body.to_vec()).await
        }
    }

    fn code(reply: &Reply) -> String {
        tag(&reply.text(), "Code").unwrap_or("").to_string()
    }

    #[tokio::test]
    async fn put_get_head_and_range() {
        let rig = Rig::new().await;
        let put = rig
            .call(
                "PUT",
                "/files/docs/a.txt",
                &[
                    ("content-type", "text/plain"),
                    ("content-disposition", "attachment; filename=\"a.txt\""),
                ],
                b"0123456789",
            )
            .await;
        assert_eq!(put.status, 200, "{}", put.text());
        assert!(put.header("etag").starts_with('"'));
        let object = rig.stub.object("docs/a.txt").expect("stored");
        assert_eq!(object.bytes, b"0123456789");
        assert_eq!(object.content_type, "text/plain");
        assert_eq!(
            object.content_disposition.as_deref(),
            Some("attachment; filename=\"a.txt\"")
        );

        let get = rig.call("GET", "/files/docs/a.txt", &[], b"").await;
        assert_eq!(get.status, 200);
        assert_eq!(get.body, b"0123456789");
        assert_eq!(get.header("content-length"), "10");
        assert_eq!(get.header("content-type"), "text/plain");
        assert_eq!(
            get.header("content-disposition"),
            "attachment; filename=\"a.txt\""
        );
        assert!(get.headers.contains_key("last-modified"));
        assert_eq!(get.header("etag"), put.header("etag"));

        for (range, expected, content_range) in [
            ("bytes=2-4", &b"234"[..], "bytes 2-4/10"),
            ("bytes=7-", b"789", "bytes 7-9/10"),
            ("bytes=-3", b"789", "bytes 7-9/10"),
            ("bytes=8-100", b"89", "bytes 8-9/10"),
        ] {
            let part = rig
                .call("GET", "/files/docs/a.txt", &[("range", range)], b"")
                .await;
            assert_eq!(part.status, 206, "{range}");
            assert_eq!(part.body, expected, "{range}");
            assert_eq!(part.header("content-range"), content_range);
        }
        let past = rig
            .call("GET", "/files/docs/a.txt", &[("range", "bytes=10-")], b"")
            .await;
        assert_eq!(past.status, 416);

        let head = rig.call("HEAD", "/files/docs/a.txt", &[], b"").await;
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
        assert_eq!(head.header("content-length"), "10");
        assert_eq!(head.header("content-type"), "text/plain");
        assert_eq!(
            head.header("content-disposition"),
            "attachment; filename=\"a.txt\""
        );

        let missing_head = rig.call("HEAD", "/files/nope", &[], b"").await;
        assert_eq!(missing_head.status, 404);
        assert!(missing_head.body.is_empty());
        let missing = rig.call("GET", "/files/nope", &[], b"").await;
        assert_eq!(missing.status, 404);
        assert_eq!(code(&missing), "NoSuchKey");
        assert!(
            missing
                .text()
                .starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>NoSuchKey")
        );

        assert_eq!(rig.call("HEAD", "/files", &[], b"").await.status, 200);
        let other = rig.call("GET", "/elsewhere/key", &[], b"").await;
        assert_eq!((other.status, code(&other).as_str()), (404, "NoSuchBucket"));

        assert_eq!(
            rig.call("DELETE", "/files/docs/a.txt", &[], b"")
                .await
                .status,
            204
        );
        assert_eq!(
            rig.call("DELETE", "/files/docs/a.txt", &[], b"")
                .await
                .status,
            204
        );
        assert!(rig.stub.keys().is_empty());
    }

    #[tokio::test]
    async fn the_whole_multipart_with_two_full_parts_and_a_small_one() {
        let rig = Rig::new().await;
        let create = rig
            .call(
                "POST",
                "/files/big.bin?uploads",
                &[
                    ("content-type", "application/zip"),
                    ("content-disposition", "attachment; filename=\"big.bin\""),
                ],
                b"",
            )
            .await;
        assert_eq!(create.status, 200, "{}", create.text());
        assert!(create.text().contains(&format!("xmlns=\"{XMLNS}\"")));
        let id = tag(&create.text(), "UploadId").expect("an id").to_string();
        assert_eq!(
            rig.stub.uploads(),
            vec![("big.bin".to_string(), id.clone())]
        );

        let size = 5 * 1024 * 1024;
        let first = vec![1u8; size];
        let second = vec![2u8; size];
        let third = vec![3u8; 100];
        let mut etags = Vec::new();
        for (number, bytes) in [(1, &first), (2, &second), (3, &third)] {
            let part = rig
                .call(
                    "PUT",
                    &format!("/files/big.bin?partNumber={number}&uploadId={id}"),
                    &[],
                    bytes,
                )
                .await;
            assert_eq!(part.status, 200, "{}", part.text());
            etags.push(part.header("etag").to_string());
        }
        let complete_body = |order: &[usize], etags: &[String]| {
            let parts: String = order
                .iter()
                .map(|n| {
                    format!(
                        "<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>",
                        etags
                            .get(n - 1)
                            .map_or("\"x\"".to_string(), |etag| etag.replace('"', "&quot;"))
                    )
                })
                .collect();
            format!("<CompleteMultipartUpload>{parts}</CompleteMultipartUpload>")
        };
        let url = format!("/files/big.bin?uploadId={id}");

        let swapped = rig
            .call(
                "POST",
                &url,
                &[],
                complete_body(&[2, 1, 3], &etags).as_bytes(),
            )
            .await;
        assert_eq!(
            (swapped.status, code(&swapped).as_str()),
            (400, "InvalidPartOrder")
        );
        let mut wrong = etags.clone();
        wrong[1] = "\"deadbeef\"".to_string();
        let bad = rig
            .call(
                "POST",
                &url,
                &[],
                complete_body(&[1, 2, 3], &wrong).as_bytes(),
            )
            .await;
        assert_eq!((bad.status, code(&bad).as_str()), (400, "InvalidPart"));
        let small_inside = rig
            .call("POST", &url, &[], complete_body(&[3, 3], &etags).as_bytes())
            .await;
        assert_eq!(small_inside.status, 400);
        let unknown = rig
            .call("POST", &url, &[], complete_body(&[1, 4], &etags).as_bytes())
            .await;
        assert_eq!(
            (unknown.status, code(&unknown).as_str()),
            (400, "InvalidPart")
        );
        assert!(rig.stub.keys().is_empty(), "nothing was done");

        let done = rig
            .call(
                "POST",
                &url,
                &[],
                complete_body(&[1, 2, 3], &etags).as_bytes(),
            )
            .await;
        assert_eq!(done.status, 200, "{}", done.text());
        assert!(done.text().contains("<CompleteMultipartUploadResult"));
        let object = rig.stub.object("big.bin").expect("joined");
        assert_eq!(object.bytes.len(), 2 * size + 100);
        assert_eq!(&object.bytes[..2], &[1, 1]);
        assert_eq!(object.bytes[size], 2);
        assert_eq!(object.bytes[2 * size], 3);
        assert_eq!(object.content_type, "application/zip");
        assert_eq!(
            object.content_disposition.as_deref(),
            Some("attachment; filename=\"big.bin\"")
        );
        assert!(rig.stub.uploads().is_empty());
        let head = rig.call("HEAD", "/files/big.bin", &[], b"").await;
        assert_eq!(head.header("content-type"), "application/zip");

        let again = rig
            .call(
                "POST",
                &url,
                &[],
                complete_body(&[1, 2, 3], &etags).as_bytes(),
            )
            .await;
        assert_eq!((again.status, code(&again).as_str()), (404, "NoSuchUpload"));
    }

    #[tokio::test]
    async fn parts_of_different_sizes_and_the_abort() {
        let rig = Rig::new().await;
        let create = rig.call("POST", "/files/k?uploads", &[], b"").await;
        let id = tag(&create.text(), "UploadId").unwrap().to_string();
        let a = vec![0u8; 5 * 1024 * 1024];
        let b = vec![0u8; 5 * 1024 * 1024 + 1];
        let mut etags = Vec::new();
        for (n, bytes) in [(1, &a), (2, &b), (3, &a)] {
            let part = rig
                .call(
                    "PUT",
                    &format!("/files/k?partNumber={n}&uploadId={id}"),
                    &[],
                    bytes,
                )
                .await;
            etags.push(part.header("etag").to_string());
        }
        let body: String = (1..=3)
            .map(|n| {
                format!(
                    "<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>",
                    etags[n - 1]
                )
            })
            .collect();
        let reply = rig
            .call(
                "POST",
                &format!("/files/k?uploadId={id}"),
                &[],
                body.as_bytes(),
            )
            .await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "InvalidPart"));
        let short = vec![0u8; 10];
        let part = rig
            .call(
                "PUT",
                &format!("/files/k?partNumber=1&uploadId={id}"),
                &[],
                &short,
            )
            .await;
        let body = format!(
            "<Part><PartNumber>1</PartNumber><ETag>{}</ETag></Part><Part><PartNumber>2</PartNumber>\
             <ETag>{}</ETag></Part>",
            part.header("etag"),
            etags[1]
        );
        let reply = rig
            .call(
                "POST",
                &format!("/files/k?uploadId={id}"),
                &[],
                body.as_bytes(),
            )
            .await;
        assert_eq!(
            (reply.status, code(&reply).as_str()),
            (400, "EntityTooSmall")
        );

        let abort = rig
            .call("DELETE", &format!("/files/k?uploadId={id}"), &[], b"")
            .await;
        assert_eq!(abort.status, 204);
        assert!(rig.stub.uploads().is_empty());
        let again = rig
            .call("DELETE", &format!("/files/k?uploadId={id}"), &[], b"")
            .await;
        assert_eq!((again.status, code(&again).as_str()), (404, "NoSuchUpload"));
        let part = rig
            .call(
                "PUT",
                &format!("/files/k?partNumber=1&uploadId={id}"),
                &[],
                b"x",
            )
            .await;
        assert_eq!(code(&part), "NoSuchUpload");
    }

    #[tokio::test]
    async fn if_none_match_gives_412_and_keeps_the_upload_open() {
        let rig = Rig::new().await;
        let first = rig
            .call("PUT", "/files/once", &[("if-none-match", "*")], b"one")
            .await;
        assert_eq!(first.status, 200);
        let second = rig
            .call("PUT", "/files/once", &[("if-none-match", "*")], b"two")
            .await;
        assert_eq!(
            (second.status, code(&second).as_str()),
            (412, "PreconditionFailed")
        );
        assert_eq!(rig.stub.object("once").unwrap().bytes, b"one");
        let plain = rig.call("PUT", "/files/once", &[], b"three").await;
        assert_eq!(plain.status, 200);

        let create = rig.call("POST", "/files/once?uploads", &[], b"").await;
        let id = tag(&create.text(), "UploadId").unwrap().to_string();
        let part = rig
            .call(
                "PUT",
                &format!("/files/once?partNumber=1&uploadId={id}"),
                &[],
                b"tail",
            )
            .await;
        let body = format!(
            "<Part><PartNumber>1</PartNumber><ETag>{}</ETag></Part>",
            part.header("etag")
        );
        let url = format!("/files/once?uploadId={id}");
        let refused = rig
            .call("POST", &url, &[("if-none-match", "*")], body.as_bytes())
            .await;
        assert_eq!(
            (refused.status, code(&refused).as_str()),
            (412, "PreconditionFailed")
        );
        assert_eq!(rig.stub.uploads().len(), 1, "the upload stays open");
        assert_eq!(rig.stub.object("once").unwrap().bytes, b"three");
        let done = rig.call("POST", &url, &[], body.as_bytes()).await;
        assert_eq!(done.status, 200);
        assert_eq!(rig.stub.object("once").unwrap().bytes, b"tail");
    }

    #[tokio::test]
    async fn a_wrong_signature_key_or_none_is_refused_and_still_seen() {
        let rig = Rig::new().await;
        let url = rig.url("/files/x");
        let hash = sha256_hex(b"data");

        let mut headers = sign_headers(KEY_ID, "PUT", &url, &[], Some(&hash));
        for (name, value) in &mut headers {
            if name == "authorization" {
                let at = value.rfind("Signature=").unwrap() + "Signature=".len();
                let flipped = if value.as_bytes()[at] == b'0' {
                    "1"
                } else {
                    "0"
                };
                value.replace_range(at..at + 1, flipped);
            }
        }
        let wrong = rig.raw("PUT", &url, headers, b"data".to_vec()).await;
        assert_eq!(
            (wrong.status, code(&wrong).as_str()),
            (403, "SignatureDoesNotMatch")
        );

        let other_key = sign_headers("AKIDOTHER", "PUT", &url, &[], Some(&hash));
        let reply = rig.raw("PUT", &url, other_key, b"data".to_vec()).await;
        assert_eq!(reply.status, 403);

        // The path is part of what was signed.
        let headers = sign_headers(KEY_ID, "PUT", &url, &[], Some(&hash));
        let moved = rig
            .raw("PUT", &rig.url("/files/y"), headers, b"data".to_vec())
            .await;
        assert_eq!(
            (moved.status, code(&moved).as_str()),
            (403, "SignatureDoesNotMatch")
        );

        let none = rig.raw("PUT", &url, Vec::new(), b"data".to_vec()).await;
        assert_eq!((none.status, code(&none).as_str()), (403, "AccessDenied"));

        assert!(rig.stub.keys().is_empty());
        let seen = rig.stub.requests();
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[3].method, "PUT");
        assert_eq!(seen[3].path, "/files/x");
        assert_eq!(seen[3].body_len, 4);
    }

    #[tokio::test]
    async fn a_body_that_does_not_match_its_hash_is_400() {
        let rig = Rig::new().await;
        let url = rig.url("/files/x");
        let headers = sign_headers(KEY_ID, "PUT", &url, &[], Some(&sha256_hex(b"promised")));
        let reply = rig.raw("PUT", &url, headers, b"delivered".to_vec()).await;
        assert_eq!(
            (reply.status, code(&reply).as_str()),
            (400, "XAmzContentSHA256Mismatch")
        );
        assert!(rig.stub.keys().is_empty());
    }

    #[tokio::test]
    async fn checksum_headers_are_refused() {
        let rig = Rig::new().await;
        for header in [
            "x-amz-checksum-crc32",
            "x-amz-checksum-crc32c",
            "x-amz-sdk-checksum-algorithm",
            "content-md5",
        ] {
            let reply = rig
                .call("PUT", "/files/x", &[(header, "AAAAAA==")], b"data")
                .await;
            assert_eq!(
                (reply.status, code(&reply).as_str()),
                (400, "InvalidRequest"),
                "{header}"
            );
            assert!(reply.text().contains("no checksum header"));
        }
        assert!(rig.stub.keys().is_empty());
    }

    #[tokio::test]
    async fn presigned_urls_the_right_one_the_expired_and_the_other_host() {
        let rig = Rig::new().await;
        rig.stub.seed("pic.png", b"png-bytes", "image/png");
        let now = SystemTime::now();
        let ok = presign(
            "GET",
            &rig.url("/files/pic.png"),
            now,
            Duration::from_secs(60),
        );
        assert!(ok.contains("X-Amz-Signature="), "{ok}");
        let reply = rig.raw("GET", &ok, Vec::new(), Vec::new()).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(reply.body, b"png-bytes");
        assert_eq!(reply.header("content-type"), "image/png");

        // A query that was changed after the signature.
        let tampered = ok.replace("X-Amz-Expires=60", "X-Amz-Expires=6000");
        let reply = rig.raw("GET", &tampered, Vec::new(), Vec::new()).await;
        assert_eq!(
            (reply.status, code(&reply).as_str()),
            (403, "SignatureDoesNotMatch")
        );

        let long_ago = now - Duration::from_secs(600);
        let expired = presign(
            "GET",
            &rig.url("/files/pic.png"),
            long_ago,
            Duration::from_secs(60),
        );
        let reply = rig.raw("GET", &expired, Vec::new(), Vec::new()).await;
        assert_eq!((reply.status, code(&reply).as_str()), (403, "AccessDenied"));
        assert!(reply.text().contains("Request has expired"));

        // Signed for `localhost`, sent to `127.0.0.1`: the host is part of the signature.
        let for_localhost = presign(
            "GET",
            &format!("http://localhost:{}/files/pic.png", rig.stub.port()),
            now,
            Duration::from_secs(60),
        );
        let to_loopback = for_localhost.replace("localhost", "127.0.0.1");
        let reply = rig.raw("GET", &to_loopback, Vec::new(), Vec::new()).await;
        assert_eq!(
            (reply.status, code(&reply).as_str()),
            (403, "SignatureDoesNotMatch")
        );

        let put = presign(
            "PUT",
            &rig.url("/files/up.txt"),
            now,
            Duration::from_secs(60),
        );
        let reply = rig.raw("PUT", &put, Vec::new(), b"direct".to_vec()).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(rig.stub.object("up.txt").unwrap().bytes, b"direct");
    }

    #[tokio::test]
    async fn list_objects_pages_by_prefix_and_start_after() {
        let rig = Rig::new().await;
        for key in ["a/1", "a/2", "a/3", "a/4", "a/5", "b/1", "a b/1"] {
            rig.stub.seed(key, key.as_bytes(), "text/plain");
        }
        let mut seen = Vec::new();
        let mut token: Option<String> = None;
        let mut pages = 0;
        loop {
            let mut url = "/files?list-type=2&max-keys=2&prefix=a%2F".to_string();
            if let Some(token) = &token {
                url.push_str(&format!(
                    "&continuation-token={}",
                    percent_encode(token.as_bytes(), ENCODE)
                ));
            }
            let reply = rig.call("GET", &url, &[], b"").await;
            assert_eq!(reply.status, 200, "{}", reply.text());
            let text = reply.text();
            assert!(text.contains(&format!("<ListBucketResult xmlns=\"{XMLNS}\">")));
            pages += 1;
            let mut rest = text.as_str();
            while let Some(key) = tag(rest, "Key") {
                seen.push(key.to_string());
                rest = &rest[rest.find("</Contents>").unwrap() + 11..];
            }
            if tag(&text, "IsTruncated") == Some("true") {
                token = Some(unescape(tag(&text, "NextContinuationToken").unwrap()));
            } else {
                assert!(!text.contains("NextContinuationToken"));
                break;
            }
        }
        assert_eq!(seen, ["a/1", "a/2", "a/3", "a/4", "a/5"]);
        assert_eq!(pages, 3);

        let after = rig
            .call(
                "GET",
                "/files?list-type=2&prefix=a%2F&start-after=a%2F3",
                &[],
                b"",
            )
            .await;
        assert!(
            after.text().contains("<Key>a/4</Key>") && !after.text().contains("<Key>a/3</Key>")
        );
        assert_eq!(tag(&after.text(), "IsTruncated"), Some("false"));

        // A space in the prefix goes out as `%20`, and is signed that way.
        let spaced = rig
            .call("GET", "/files?list-type=2&prefix=a%20b%2F", &[], b"")
            .await;
        assert_eq!(spaced.status, 200, "{}", spaced.text());
        assert!(spaced.text().contains("<Key>a b/1</Key>"));
        assert_eq!(tag(&spaced.text(), "KeyCount"), Some("1"));

        let all = rig.call("GET", "/files?list-type=2", &[], b"").await;
        assert_eq!(tag(&all.text(), "KeyCount"), Some("7"));
    }

    #[tokio::test]
    async fn list_multipart_uploads_by_prefix() {
        let rig = Rig::new().await;
        for key in ["tmp/b", "tmp/a", "keep/c"] {
            let reply = rig
                .call("POST", &format!("/files/{key}?uploads"), &[], b"")
                .await;
            assert_eq!(reply.status, 200);
        }
        let reply = rig
            .call("GET", "/files?uploads&prefix=tmp%2F", &[], b"")
            .await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        let text = reply.text();
        assert!(text.contains(&format!("<ListMultipartUploadsResult xmlns=\"{XMLNS}\">")));
        assert!(text.contains("<Key>tmp/a</Key>") && text.contains("<Key>tmp/b</Key>"));
        assert!(!text.contains("keep/c"));
        assert!(text.find("tmp/a").unwrap() < text.find("tmp/b").unwrap());
        let all = rig.call("GET", "/files?uploads", &[], b"").await;
        assert!(all.text().contains("keep/c"));
    }

    #[tokio::test]
    async fn fail_next_answers_before_the_signature_and_counts_down() {
        let rig = Rig::new().await;
        rig.stub.fail_next(2, 500);
        rig.stub.fail_next(1, 503);
        // Not even signed: the injected failure comes first.
        let url = rig.url("/files/x");
        let first = rig.raw("GET", &url, Vec::new(), Vec::new()).await;
        assert_eq!(
            (first.status, code(&first).as_str()),
            (500, "InternalError")
        );
        let second = rig.call("GET", "/files/x", &[], b"").await;
        assert_eq!(second.status, 500);
        let third = rig.call("GET", "/files/x", &[], b"").await;
        assert_eq!((third.status, code(&third).as_str()), (503, "SlowDown"));
        let fourth = rig.call("GET", "/files/x", &[], b"").await;
        assert_eq!(code(&fourth), "NoSuchKey");
        assert_eq!(rig.stub.requests().len(), 4);
    }

    /// An upload with one part, ready to complete: the URL and the body.
    async fn ready(rig: &Rig, key: &str) -> (String, String) {
        let create = rig
            .call("POST", &format!("/files/{key}?uploads"), &[], b"")
            .await;
        let id = tag(&create.text(), "UploadId").unwrap().to_string();
        let part = rig
            .call(
                "PUT",
                &format!("/files/{key}?partNumber=1&uploadId={id}"),
                &[],
                b"only",
            )
            .await;
        let body = format!(
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{}</ETag></Part>\
             </CompleteMultipartUpload>",
            part.header("etag")
        );
        (format!("/files/{key}?uploadId={id}"), body)
    }

    #[tokio::test]
    async fn complete_with_an_error_body_does_nothing() {
        let rig = Rig::new().await;
        let (url, body) = ready(&rig, "k").await;
        rig.stub.complete_error_once();
        let reply = rig.call("POST", &url, &[], body.as_bytes()).await;
        assert_eq!(reply.status, 200);
        assert!(reply.text().contains("<Error><Code>InternalError</Code>"));
        assert!(rig.stub.object("k").is_none());
        assert_eq!(rig.stub.uploads().len(), 1);
        let again = rig.call("POST", &url, &[], body.as_bytes()).await;
        assert!(again.text().contains("<CompleteMultipartUploadResult"));
        assert_eq!(rig.stub.object("k").unwrap().bytes, b"only");
    }

    #[tokio::test]
    async fn complete_with_white_space_before_the_xml_is_done() {
        let rig = Rig::new().await;
        let (url, body) = ready(&rig, "k").await;
        rig.stub.complete_whitespace_once();
        let reply = rig.call("POST", &url, &[], body.as_bytes()).await;
        assert_eq!(reply.status, 200);
        assert!(
            reply.text().starts_with("\n \n  <?xml"),
            "{:?}",
            reply.text()
        );
        assert!(reply.text().contains("<CompleteMultipartUploadResult"));
        assert_eq!(rig.stub.object("k").unwrap().bytes, b"only");
        assert!(rig.stub.uploads().is_empty());
    }

    #[tokio::test]
    async fn a_lost_complete_is_done_and_the_retry_finds_no_upload() {
        let rig = Rig::new().await;
        let (url, body) = ready(&rig, "k").await;
        rig.stub.complete_lost_once();
        let lost = rig.call("POST", &url, &[], body.as_bytes()).await;
        assert_eq!((lost.status, code(&lost).as_str()), (500, "InternalError"));
        assert_eq!(rig.stub.object("k").unwrap().bytes, b"only");
        let retry = rig.call("POST", &url, &[], body.as_bytes()).await;
        assert_eq!((retry.status, code(&retry).as_str()), (404, "NoSuchUpload"));
    }

    #[tokio::test]
    async fn a_request_can_hang_and_the_next_one_answers() {
        let rig = Rig::new().await;
        rig.stub.hang_next();
        let short = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(300))
            .build()
            .unwrap();
        let url = rig.url("/files/x");
        let headers = sign_headers(KEY_ID, "GET", &url, &[], None);
        let mut request = short.get(&url);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let error = request.send().await.expect_err("never answered");
        assert!(error.is_timeout(), "{error}");
        assert_eq!(rig.stub.requests().len(), 1, "it was read and recorded");
        let reply = rig.call("GET", "/files/x", &[], b"").await;
        assert_eq!(code(&reply), "NoSuchKey");
    }

    #[tokio::test]
    async fn the_server_dies_with_the_stub() {
        let rig = Rig::new().await;
        let url = rig.url("/files");
        drop(rig.stub);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(client.head(&url).send().await.is_err());
    }
}
