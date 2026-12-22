//! The requests of the S3 driver: signed with the system's time, the retries, the deadlines and
//! the errors (section 14 of the spec).

use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use reqwest::{Method, Response, StatusCode};
use sha2::{Digest, Sha256};

use super::sign::{Payload, Signer};
use super::xml;
use crate::storage::StorageError;

/// The wait before the second and the third try.
const WAITS: [Duration; 2] = [Duration::from_millis(200), Duration::from_millis(800)];
/// The connection's deadline.
const CONNECT: Duration = Duration::from_secs(5);
/// The most of an error body read.
const ERROR_BODY: usize = 64 * 1024;
/// The most of a provider's message kept in an error.
const MESSAGE: usize = 200;
/// The hash of an empty body.
pub(crate) const EMPTY_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// One request: the method, the URL with its query already encoded, the headers the signature
/// covers, the body.
pub(crate) struct Call {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Body,
    /// Whether a 5xx, a 429 or a failed connection is tried again (up to 3 tries).
    pub retry: bool,
    pub deadline: Deadline,
}

/// The body of a [`Call`].
pub(crate) enum Body {
    /// No body: `UNSIGNED-PAYLOAD`.
    None,
    /// The bytes, with their SHA-256 (computed when `None`).
    Bytes(Bytes, Option<String>),
}

/// How long a [`Call`] may take.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Deadline {
    /// The whole request, the answer's body included.
    Total(Duration),
    /// A read that streams: the connection, and each read without progress.
    Stream,
}

/// The HTTP clients and the signer of a disk.
#[derive(Debug)]
pub(crate) struct Client {
    http: reqwest::Client,
    stream: reqwest::Client,
    signer: Signer,
    timeout: Duration,
}

impl Client {
    pub(crate) fn new(signer: Signer, timeout: Duration) -> Result<Self, StorageError> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT)
            .build()
            .map_err(connection_error)?;
        let stream = reqwest::Client::builder()
            .connect_timeout(CONNECT)
            .read_timeout(timeout)
            .build()
            .map_err(connection_error)?;
        Ok(Self {
            http,
            stream,
            signer,
            timeout,
        })
    }

    pub(crate) fn signer(&self) -> &Signer {
        &self.signer
    }

    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The deadline of a request with `bytes` of body: `timeout_secs` and 1 s per MiB.
    pub(crate) fn deadline_for(&self, bytes: u64) -> Deadline {
        Deadline::Total(self.timeout + Duration::from_secs(bytes.div_ceil(1024 * 1024)))
    }

    /// The browser's CORS preflight of a `PUT` from `origin`: an `OPTIONS`, not signed.
    pub(crate) async fn preflight(
        &self,
        url: &str,
        origin: &str,
    ) -> Result<Response, StorageError> {
        self.http
            .request(Method::OPTIONS, url)
            .header("origin", origin)
            .header("access-control-request-method", "PUT")
            .header("access-control-request-headers", "content-type")
            .timeout(self.timeout)
            .send()
            .await
            .map_err(connection_error)
    }

    /// Send `call`, with the retries it allows. The answer comes back whatever its status, but
    /// for a 5xx or a 429 that tries were left for; a connection that failed every try is
    /// [`StorageError::Provider`] with status 0.
    pub(crate) async fn send(&self, call: &Call) -> Result<Response, StorageError> {
        let payload = match &call.body {
            Body::None => Payload::Unsigned,
            Body::Bytes(_, Some(hash)) => Payload::Sha256(hash.clone()),
            Body::Bytes(bytes, None) => Payload::Sha256(super::hex(&Sha256::digest(bytes))),
        };
        let tries = if call.retry { WAITS.len() + 1 } else { 1 };
        let mut failed = None;
        for attempt in 0..tries {
            if attempt > 0 {
                tokio::time::sleep(WAITS[attempt - 1]).await;
            }
            match self.attempt(call, &payload).await? {
                Ok(response) if attempt + 1 < tries && retryable(response.status()) => {}
                Ok(response) => return Ok(response),
                Err(error) => failed = Some(error),
            }
        }
        Err(connection_error(failed.expect("a failed connection")))
    }

    /// One try: `Err` for a request that could not be signed (no try helps), `Ok(Err)` for a
    /// connection that failed.
    async fn attempt(
        &self,
        call: &Call,
        payload: &Payload,
    ) -> Result<Result<Response, reqwest::Error>, StorageError> {
        let headers: Vec<(&str, &str)> = call
            .headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        // The system's time, never the app's clock: a test's `travel` would make it invalid.
        let signed = self.signer.headers(
            call.method.as_str(),
            &call.url,
            &headers,
            payload,
            SystemTime::now(),
        )?;
        let client = match call.deadline {
            Deadline::Total(_) => &self.http,
            Deadline::Stream => &self.stream,
        };
        let mut request = client.request(call.method.clone(), &call.url);
        for (name, value) in headers.iter().copied() {
            request = request.header(name, value);
        }
        for (name, value) in &signed {
            request = request.header(name.as_str(), value.as_str());
        }
        if let Deadline::Total(deadline) = call.deadline {
            request = request.timeout(deadline);
        }
        if let Body::Bytes(bytes, _) = &call.body {
            request = request.body(bytes.clone());
        }
        Ok(request.send().await)
    }
}

fn retryable(status: StatusCode) -> bool {
    status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS
}

/// A connection that failed, without the URL (a presigned one would carry its signature).
pub(crate) fn connection_error(error: reqwest::Error) -> StorageError {
    let error = error.without_url();
    let code = if error.is_timeout() {
        "Timeout"
    } else {
        "ConnectionFailed"
    };
    StorageError::Provider {
        status: 0,
        code: code.to_string(),
        message: error.to_string(),
    }
}

/// The error of an answer that is not a success: 404 (`NoSuchKey`, or no body) is
/// [`StorageError::NotFound`], 412 is [`StorageError::Exists`], the rest
/// [`StorageError::Provider`] with the code and the message of the XML.
pub(crate) async fn error_of(response: Response, key: &str) -> StorageError {
    let status = response.status();
    let body = read_capped(response, ERROR_BODY).await;
    error_from(status, &body, key)
}

pub(crate) fn error_from(status: StatusCode, body: &[u8], key: &str) -> StorageError {
    let parsed = xml::error(body);
    let code = parsed.as_ref().map(|error| error.code.as_str());
    match (status, code) {
        (StatusCode::PRECONDITION_FAILED, _) => StorageError::Exists(key.to_string()),
        (StatusCode::NOT_FOUND, None | Some("NoSuchKey")) => {
            StorageError::NotFound(key.to_string())
        }
        _ => {
            let (code, message) = match parsed {
                Some(error) => (error.code, error.message),
                None => (
                    status.canonical_reason().unwrap_or("Unknown").to_string(),
                    String::new(),
                ),
            };
            StorageError::Provider {
                status: status.as_u16(),
                code,
                message: message.chars().take(MESSAGE).collect(),
            }
        }
    }
}

/// Up to `cap` bytes of the answer's body; what fails to arrive is left out.
pub(crate) async fn read_capped(mut response: Response, cap: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while body.len() < cap {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk[..chunk.len().min(cap - body.len())]),
            _ => break,
        }
    }
    body
}

/// The whole body of a success, up to `cap` bytes, as a provider error when it fails midway.
pub(crate) async fn read_body(response: Response, cap: usize) -> Result<Vec<u8>, StorageError> {
    let mut response = response;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(connection_error)? {
        if body.len() + chunk.len() > cap {
            return Err(StorageError::Provider {
                status: 0,
                code: "AnswerTooLarge".to_string(),
                message: format!("the S3 answer is over {cap} bytes"),
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
