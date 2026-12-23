//! The S3 driver, behind the `s3` feature (section 14 of the spec): AWS, R2, MinIO and the
//! others that speak the protocol. The requests are signed with SigV4; the `put` sends one
//! `PutObject` below a part, and a multipart upload above it, one part at a time.

mod client;
mod sign;
mod xml;

#[cfg(test)]
mod contract;
#[cfg(test)]
pub(crate) mod stub;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use reqwest::{Method, Response, StatusCode};
use tokio::sync::Semaphore;

use self::client::{Body, Call, Client, Deadline, EMPTY_SHA256, error_from, error_of, read_body};
pub(crate) use self::sign::Address;
use self::sign::{Signer, query_value};
use super::StorageError;
use super::config::S3Config;
use super::driver::{Driver, Write};
use super::read::{ByteRange, ByteStream, Entry, Listing, Metadata, Object};
use super::types;

pub(crate) use super::put::hex;

/// S3's most parts of an upload.
pub(crate) const MAX_PARTS: u64 = 10_000;
const MIB: u64 = 1024 * 1024;
/// The most of an XML answer read.
const XML_BODY: usize = 1024 * 1024;
/// The longest a `CompleteMultipartUpload` may take.
const COMPLETE_MAX: Duration = Duration::from_secs(15 * 60);

/// A disk on S3.
#[derive(Debug)]
pub(crate) struct S3 {
    address: Address,
    /// The address of the presigned URLs: the `public_endpoint`'s, or the server's.
    public: Address,
    client: Client,
    /// The size of a part, in bytes.
    part: u64,
    /// The memory of the parts in flight, in MiB, for the whole process (`upload_memory_mb`).
    memory: Arc<Semaphore>,
    /// The semaphore's permits: a put never asks for more.
    memory_mb: u32,
}

impl S3 {
    /// The driver of `config`, with the credentials already read from the environment, and
    /// the process's semaphore of `memory_mb` permits.
    pub(crate) fn new(
        config: &S3Config,
        key_id: &str,
        secret: &str,
        memory: Arc<Semaphore>,
        memory_mb: u64,
    ) -> Result<Self, StorageError> {
        let address = Address::new(
            config.endpoint.as_deref(),
            &config.bucket,
            &config.region,
            config.path_style,
        )?;
        let public = match &config.public_endpoint {
            Some(endpoint) => Address::new(
                Some(endpoint),
                &config.bucket,
                &config.region,
                config.path_style,
            )?,
            None => address.clone(),
        };
        let signer = Signer::new(key_id, secret, &config.region);
        Ok(Self {
            address,
            public,
            client: Client::new(signer, Duration::from_secs(config.timeout_secs))?,
            part: config.part_mb.saturating_mul(MIB),
            memory,
            memory_mb: u32::try_from(memory_mb).unwrap_or(u32::MAX).max(1),
        })
    }

    /// The presigned `GET` of `key`, signed at `at` and good for `expires_in`, with the served
    /// type and, when there is one, the disposition in the `response-*` parameters.
    pub(crate) fn presigned_get(
        &self,
        key: &str,
        content_type: &str,
        disposition: Option<&str>,
        at: SystemTime,
        expires_in: Duration,
    ) -> Result<String, StorageError> {
        let mut url = self.public.object(key);
        if let Some(disposition) = disposition {
            url.push_str("?response-content-disposition=");
            url.push_str(&query_value(disposition));
            url.push('&');
        } else {
            url.push('?');
        }
        url.push_str("response-content-type=");
        url.push_str(&query_value(content_type));
        self.client
            .signer()
            .presign("GET", &url, &[], expires_in, at)
    }

    /// The presigned `PUT` of a ticket: `headers` (the ticket's, which the browser sends) and
    /// the `content-length` are signed, so the browser sends that type, that size, and only
    /// once (`if-none-match: *`).
    pub(crate) fn presigned_put(
        &self,
        key: &str,
        headers: &BTreeMap<String, String>,
        size: u64,
        at: SystemTime,
        expires_in: Duration,
    ) -> Result<String, StorageError> {
        let url = self.public.object(key);
        let length = size.to_string();
        let mut signed: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        signed.push(("content-length", &length));
        self.client
            .signer()
            .presign("PUT", &url, &signed, expires_in, at)
    }

    /// `HEAD` of the bucket, for `storage:check`.
    pub(crate) async fn head_bucket(&self) -> Result<(), StorageError> {
        let response = self
            .client
            .send(&self.call(Method::HEAD, self.address.bucket(), true))
            .await?;
        match response.status() {
            status if status.is_success() => Ok(()),
            // A `HEAD` has no body to say which: on a bucket, a 404 is the bucket.
            StatusCode::NOT_FOUND => Err(StorageError::Provider {
                status: 404,
                code: "NoSuchBucket".to_string(),
                message: "the bucket does not exist".to_string(),
            }),
            status => Err(error_from(status, &[], "")),
        }
    }

    /// Whether the bucket's CORS lets the browser at `origin` send the `PUT` of a ticket, at
    /// the address the browser uses (the `public_endpoint`'s, when there is one).
    pub(crate) async fn preflight(&self, origin: &str) -> Result<(), StorageError> {
        let probe = format!("rwfw-check/{}.txt", uuid::Uuid::new_v4().simple());
        let response = self
            .client
            .preflight(&self.public.object(&probe), origin)
            .await?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        let allowed_origin = header("access-control-allow-origin");
        let methods = header("access-control-allow-methods");
        let lets_put = methods
            .split(',')
            .any(|method| method.trim().eq_ignore_ascii_case("PUT"));
        if response.status().is_success()
            && (allowed_origin == origin || allowed_origin == "*")
            && lets_put
        {
            return Ok(());
        }
        Err(StorageError::Provider {
            status: response.status().as_u16(),
            code: "CorsRefused".to_string(),
            message: format!(
                "the bucket's CORS does not let {origin} PUT (allow-origin: `{allowed_origin}`, \
                 allow-methods: `{methods}`)"
            ),
        })
    }

    /// A call with an empty body, signed with the empty body's hash.
    fn call(&self, method: Method, url: String, retry: bool) -> Call {
        Call {
            method,
            url,
            headers: Vec::new(),
            body: Body::Bytes(Bytes::new(), Some(EMPTY_SHA256.to_string())),
            retry,
            deadline: self.client.deadline_for(0),
        }
    }

    /// The headers an object is written with: the served type and, out of the inline types,
    /// `attachment` (section 8).
    fn write_headers(write: &Write) -> Vec<(&'static str, String)> {
        let mut headers = vec![("content-type", write.content_type.clone())];
        if write.attachment {
            headers.push(("content-disposition", "attachment".to_string()));
        }
        headers
    }

    async fn put_object(&self, key: &str, bytes: Bytes, write: &Write) -> Result<(), StorageError> {
        let mut headers = Self::write_headers(write);
        if write.exclusive {
            headers.push(("if-none-match", "*".to_string()));
        }
        let deadline = self.client.deadline_for(bytes.len() as u64);
        let call = Call {
            method: Method::PUT,
            url: self.address.object(key),
            headers,
            body: Body::Bytes(bytes, None),
            retry: true,
            deadline,
        };
        let response = self.client.send(&call).await?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(error_of(response, key).await)
        }
    }

    async fn create_upload(&self, key: &str, write: &Write) -> Result<String, StorageError> {
        let mut call = self.call(
            Method::POST,
            format!("{}?uploads", self.address.object(key)),
            false,
        );
        call.headers = Self::write_headers(write);
        let response = self.client.send(&call).await?;
        if !response.status().is_success() {
            return Err(error_of(response, key).await);
        }
        let body = read_body(response, XML_BODY).await?;
        xml::upload_id(&body).map_err(|error| xml_error(&error))
    }

    async fn upload_part(
        &self,
        key: &str,
        upload_id: &str,
        number: u64,
        bytes: Bytes,
    ) -> Result<String, StorageError> {
        let url = format!(
            "{}?partNumber={number}&uploadId={}",
            self.address.object(key),
            query_value(upload_id)
        );
        let deadline = self.client.deadline_for(bytes.len() as u64);
        let call = Call {
            method: Method::PUT,
            url,
            headers: Vec::new(),
            body: Body::Bytes(bytes, None),
            retry: true,
            deadline,
        };
        let response = self.client.send(&call).await?;
        if !response.status().is_success() {
            return Err(error_of(response, key).await);
        }
        response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|etag| etag.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| StorageError::Provider {
                status: response.status().as_u16(),
                code: "NoETag".to_string(),
                message: "the part's answer has no ETag".to_string(),
            })
    }

    async fn complete(
        &self,
        key: &str,
        upload_id: &str,
        parts: &[(u32, String)],
        size: u64,
        exclusive: bool,
    ) -> Result<(), StorageError> {
        let url = format!(
            "{}?uploadId={}",
            self.address.object(key),
            query_value(upload_id)
        );
        let mut headers = Vec::new();
        if exclusive {
            headers.push(("if-none-match", "*".to_string()));
        }
        let deadline = self.client.timeout() * 2 + Duration::from_secs(size.div_ceil(100 * MIB));
        let call = Call {
            method: Method::POST,
            url,
            headers,
            body: Body::Bytes(Bytes::from(xml::complete_body(parts)), None),
            retry: true,
            deadline: Deadline::Total(deadline.min(COMPLETE_MAX)),
        };
        let response = self.client.send(&call).await?;
        let status = response.status();
        if status.is_success() {
            // The answer may come as spaces while S3 joins the parts, then the XML; an
            // `<Error>` in a 200 is a failure.
            let body = read_body(response, XML_BODY).await?;
            return match xml::completed(&body).map_err(|error| xml_error(&error))? {
                xml::Completed::Done => Ok(()),
                xml::Completed::Failed(error) => Err(StorageError::Provider {
                    status: status.as_u16(),
                    code: error.code,
                    message: error.message,
                }),
            };
        }
        let body = client::read_capped(response, 64 * 1024).await;
        let error = error_from(status, &body, key);
        // A `Complete` tried again after one that S3 did, but whose answer was lost, finds the
        // upload gone: the object of the right size says it was done.
        if matches!(&error, StorageError::Provider { code, .. } if code == "NoSuchUpload")
            && self
                .head(key)
                .await?
                .is_some_and(|metadata| metadata.size == size)
        {
            return Ok(());
        }
        Err(error)
    }

    async fn abort(&self, key: &str, upload_id: &str) -> Result<(), StorageError> {
        let url = format!(
            "{}?uploadId={}",
            self.address.object(key),
            query_value(upload_id)
        );
        let response = self
            .client
            .send(&self.call(Method::DELETE, url, false))
            .await?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        match error_of(response, key).await {
            StorageError::Provider { code, .. } if code == "NoSuchUpload" => Ok(()),
            error => Err(error),
        }
    }

    /// The multipart upload of a body larger than a part, `first` being its first part.
    async fn multipart(
        &self,
        key: &str,
        first: Bytes,
        parts: &mut Parts,
        write: &Write,
    ) -> Result<(), StorageError> {
        let upload_id = self.create_upload(key, write).await?;
        let uploaded = async {
            // The id goes to the pending row at once: the maintenance aborts the upload of a
            // process that died.
            if let Some(note) = &write.note {
                note.table.set_upload_id(note.id, &upload_id).await?;
            }
            let mut done = Vec::new();
            let mut size = 0u64;
            let mut next = Some(first);
            while let Some(bytes) = next {
                let number = done.len() as u64 + 1;
                if number > MAX_PARTS {
                    return Err(StorageError::TooLarge {
                        max: self.part.saturating_mul(MAX_PARTS),
                    });
                }
                size += bytes.len() as u64;
                let etag = self.upload_part(key, &upload_id, number, bytes).await?;
                done.push((number as u32, etag));
                next = parts.next().await?;
            }
            self.complete(key, &upload_id, &done, size, write.exclusive)
                .await
        }
        .await;
        if uploaded.is_err() {
            // Best effort: the row keeps the id, and the maintenance aborts what this leaves.
            let _ = self.abort(key, &upload_id).await;
        }
        uploaded
    }

    fn metadata(key: &str, response: &Response) -> Metadata {
        let headers = response.headers();
        let text = |name: reqwest::header::HeaderName| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        let size = text(reqwest::header::CONTENT_RANGE)
            .and_then(|range| range.rsplit_once('/')?.1.parse().ok())
            .or_else(|| text(reqwest::header::CONTENT_LENGTH)?.parse().ok())
            .unwrap_or(0);
        Metadata {
            size,
            content_type: text(reqwest::header::CONTENT_TYPE)
                .unwrap_or_else(|| types::served_type(&types::type_of_key(key)).to_string()),
            etag: text(reqwest::header::ETAG)
                .map(|etag| etag.trim_start_matches("W/").trim_matches('"').to_string())
                .unwrap_or_default(),
            last_modified: text(reqwest::header::LAST_MODIFIED)
                .and_then(|date| DateTime::parse_from_rfc2822(&date).ok())
                .map(|date| date.with_timezone(&Utc))
                .unwrap_or_default(),
        }
    }

    async fn get_once(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> Result<Response, StorageError> {
        let mut headers = Vec::new();
        if let Some(range) = range {
            let value = match range {
                ByteRange::FromTo(start, end) => format!("bytes={start}-{end}"),
                ByteRange::From(start) => format!("bytes={start}-"),
                ByteRange::Last(count) => format!("bytes=-{count}"),
            };
            headers.push(("range", value));
        }
        let call = Call {
            method: Method::GET,
            url: self.address.object(key),
            headers,
            body: Body::None,
            retry: true,
            deadline: Deadline::Stream,
        };
        self.client.send(&call).await
    }
}

fn xml_error(error: &xml::XmlError) -> StorageError {
    StorageError::Provider {
        status: 200,
        code: "MalformedAnswer".to_string(),
        message: error.to_string(),
    }
}

/// A body cut in parts of the same size, but the last.
struct Parts {
    stream: ByteStream,
    /// What the stream gave and no part took yet.
    leftover: Bytes,
    part: usize,
    ended: bool,
}

impl Parts {
    fn new(stream: ByteStream, part: u64) -> Self {
        Self {
            stream,
            leftover: Bytes::new(),
            part: usize::try_from(part).unwrap_or(usize::MAX),
            ended: false,
        }
    }

    /// The next part; `None` at the end of the body. A chunk of the stream larger than a part
    /// is cut without a copy.
    async fn next(&mut self) -> Result<Option<Bytes>, StorageError> {
        let mut buffer: Vec<u8> = Vec::new();
        loop {
            if !self.leftover.is_empty() {
                if buffer.is_empty() && self.leftover.len() >= self.part {
                    return Ok(Some(self.leftover.split_to(self.part)));
                }
                let take = (self.part - buffer.len()).min(self.leftover.len());
                buffer.extend_from_slice(&self.leftover.split_to(take));
                if buffer.len() == self.part {
                    return Ok(Some(Bytes::from(buffer)));
                }
            }
            if self.ended {
                break;
            }
            match self.stream.next().await {
                Some(Ok(bytes)) => self.leftover = bytes,
                Some(Err(error)) => return Err(error),
                None => self.ended = true,
            }
        }
        Ok((!buffer.is_empty()).then(|| Bytes::from(buffer)))
    }

    /// Whether the body ended with what was taken.
    fn is_done(&self) -> bool {
        self.ended && self.leftover.is_empty()
    }
}

#[async_trait::async_trait]
impl Driver for S3 {
    async fn create(&self, key: &str, body: ByteStream, write: &Write) -> Result<(), StorageError> {
        // The memory of a part comes from the process's budget: without room, the `put` waits
        // and stops reading its client.
        let megabytes = (self.part / MIB).clamp(1, u64::from(u32::MAX)) as u32;
        let _memory = self
            .memory
            .acquire_many(megabytes.min(self.memory_mb))
            .await
            .expect("the semaphore is never closed");
        let mut parts = Parts::new(body, self.part);
        let first = parts.next().await?.unwrap_or_default();
        if parts.is_done() {
            self.put_object(key, first, write).await
        } else {
            self.multipart(key, first, &mut parts, write).await
        }
    }

    async fn head(&self, key: &str) -> Result<Option<Metadata>, StorageError> {
        let response = self
            .client
            .send(&self.call(Method::HEAD, self.address.object(key), true))
            .await?;
        match response.status() {
            status if status.is_success() => Ok(Some(Self::metadata(key, &response))),
            StatusCode::NOT_FOUND => Ok(None),
            status => Err(error_from(status, &[], key)),
        }
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Object, StorageError> {
        let mut response = self.get_once(key, range).await?;
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            // A range that covers no byte reads the whole object.
            response = self.get_once(key, None).await?;
        }
        let status = response.status();
        if !status.is_success() {
            return Err(error_of(response, key).await);
        }
        let metadata = Self::metadata(key, &response);
        let served = if status == StatusCode::PARTIAL_CONTENT {
            response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(content_range)
        } else {
            None
        };
        let stream = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(client::connection_error))
            .boxed();
        Ok(Object::new(metadata, served, stream))
    }

    async fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Listing, StorageError> {
        let mut url = format!(
            "{}?list-type=2&max-keys={limit}&prefix={}",
            self.address.bucket(),
            query_value(prefix)
        );
        if let Some(after) = after {
            url.push_str("&start-after=");
            url.push_str(&query_value(after));
        }
        let response = self.client.send(&self.call(Method::GET, url, true)).await?;
        if !response.status().is_success() {
            return Err(error_of(response, prefix).await);
        }
        let body = read_body(response, XML_BODY * 4).await?;
        let listed = xml::listed(&body).map_err(|error| xml_error(&error))?;
        let entries: Vec<Entry> = listed
            .objects
            .into_iter()
            .map(|object| Entry {
                key: object.key,
                size: object.size,
                last_modified: object.last_modified,
            })
            .collect();
        let next = if listed.truncated {
            entries.last().map(|entry| entry.key.clone())
        } else {
            None
        };
        Ok(Listing { entries, next })
    }

    async fn delete(&self, key: &str) -> Result<bool, StorageError> {
        let response = self
            .client
            .send(&self.call(Method::DELETE, self.address.object(key), true))
            .await?;
        match response.status() {
            status if status.is_success() => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(error_of(response, key).await),
        }
    }

    async fn abort_uploads(&self, key: &str, upload_id: Option<&str>) -> Result<(), StorageError> {
        if let Some(upload_id) = upload_id {
            return self.abort(key, upload_id).await;
        }
        // A process that died between the `Create` and noting its id: every upload of the key.
        let mut markers: Option<(String, String)> = None;
        loop {
            let mut url = format!(
                "{}?uploads&prefix={}",
                self.address.bucket(),
                query_value(key)
            );
            if let Some((key_marker, id_marker)) = &markers {
                url.push_str(&format!(
                    "&key-marker={}&upload-id-marker={}",
                    query_value(key_marker),
                    query_value(id_marker)
                ));
            }
            let response = self.client.send(&self.call(Method::GET, url, true)).await?;
            if !response.status().is_success() {
                return Err(error_of(response, key).await);
            }
            let body = read_body(response, XML_BODY * 4).await?;
            let uploads = xml::uploads(&body).map_err(|error| xml_error(&error))?;
            for (upload_key, upload_id) in &uploads.uploads {
                if upload_key == key {
                    self.abort(key, upload_id).await?;
                }
            }
            match (
                uploads.truncated,
                uploads.next_key_marker,
                uploads.next_upload_id_marker,
            ) {
                (true, Some(key_marker), Some(id_marker)) => {
                    markers = Some((key_marker, id_marker))
                }
                _ => return Ok(()),
            }
        }
    }

    fn max_object(&self) -> Option<u64> {
        Some(self.part.saturating_mul(MAX_PARTS))
    }

    fn as_s3(&self) -> Option<&S3> {
        Some(self)
    }
}

/// `bytes a-b/size` to `a..b+1`.
fn content_range(value: &str) -> Option<std::ops::Range<u64>> {
    let (range, _) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let (start, end): (u64, u64) = (start.parse().ok()?, end.parse().ok()?);
    (start <= end).then_some(start..end + 1)
}
