//! The addresses of a bucket and the SigV4 signature of S3 (section 14 of the spec): the server's
//! requests signed in the headers, and the presigned URLs signed in the query.

use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SignatureLocation,
    SigningSettings, UriPathNormalizationMode, sign,
};
use aws_sigv4::sign::v4;
use aws_smithy_runtime_api::client::identity::Identity;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use crate::storage::StorageError;

/// What stays as it is in a query value: the unreserved characters of RFC 3986. A space is
/// `%20`, never `+`: the signer reads the query as a form, where `+` is a space, and S3 does not.
const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// `value` percent-encoded for a query, with `%20` for a space.
pub(crate) fn query_value(value: &str) -> String {
    utf8_percent_encode(value, QUERY).to_string()
}

/// Where a bucket's objects live: `<base>/<bucket>/<key>` (path-style) or
/// `<scheme>://<bucket>.<host>/<key>` (virtual-host).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    /// The scheme and the authority, with the bucket in front for virtual-host, and the path of
    /// the endpoint and the bucket for path-style: what goes before `/<key>`.
    root: String,
}

impl Address {
    /// The address of `bucket` at `endpoint` (`None`: AWS, `https://s3.<region>.amazonaws.com`).
    pub(crate) fn new(
        endpoint: Option<&str>,
        bucket: &str,
        region: &str,
        path_style: bool,
    ) -> Result<Self, StorageError> {
        let endpoint = match endpoint {
            Some(endpoint) => endpoint.trim_end_matches('/').to_string(),
            None => format!("https://s3.{region}.amazonaws.com"),
        };
        let url = reqwest::Url::parse(&endpoint).map_err(|error| config_error(&error))?;
        let root = if path_style {
            format!("{endpoint}/{bucket}")
        } else {
            let host = url
                .host_str()
                .ok_or_else(|| config_error(&"the endpoint has no host"))?;
            let port = url
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            let path = url.path().trim_end_matches('/');
            format!("{}://{bucket}.{host}{port}{path}", url.scheme())
        };
        Ok(Self { root })
    }

    /// The bucket's own URL, for `HEAD` and the listings.
    pub(crate) fn bucket(&self) -> String {
        format!("{}/", self.root)
    }

    /// The object's URL. A checked key needs no encoding: its bytes are letters, digits, `.`, `_`,
    /// `-` and `/`.
    pub(crate) fn object(&self, key: &str) -> String {
        format!("{}/{key}", self.root)
    }
}

fn config_error(error: &dyn std::fmt::Display) -> StorageError {
    StorageError::Provider {
        status: 0,
        code: "InvalidEndpoint".to_string(),
        message: error.to_string(),
    }
}

/// How the body of a signed request is vouched for.
#[derive(Clone, Debug)]
pub(crate) enum Payload {
    /// The SHA-256 of the body, in lower-case hex: S3 checks the bytes against it.
    Sha256(String),
    /// `UNSIGNED-PAYLOAD`: a `GET`, a `HEAD`, a `DELETE`.
    Unsigned,
}

/// The credentials and the region of a disk.
#[derive(Clone)]
pub(crate) struct Signer {
    identity: Identity,
    region: String,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signer")
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl Signer {
    pub(crate) fn new(key_id: &str, secret: &str, region: &str) -> Self {
        Self {
            identity: Credentials::new(key_id, secret, None, None, "rwfw").into(),
            region: region.to_string(),
        }
    }

    fn settings(location: SignatureLocation, expires_in: Option<Duration>) -> SigningSettings {
        let mut settings = SigningSettings::default();
        settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
        settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
        settings.percent_encoding_mode = PercentEncodingMode::Single;
        settings.signature_location = location;
        settings.expires_in = expires_in;
        settings
    }

    /// The headers to add to a request of the server: `authorization`, `x-amz-date` and
    /// `x-amz-content-sha256`. `headers` are the request's own, which the signature covers;
    /// `url` has its query already encoded with [`query_value`].
    pub(crate) fn headers(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        payload: &Payload,
        at: SystemTime,
    ) -> Result<Vec<(String, String)>, StorageError> {
        let settings = Self::settings(SignatureLocation::Headers, None);
        let body = match payload {
            Payload::Sha256(hash) => SignableBody::Precomputed(hash.clone()),
            Payload::Unsigned => SignableBody::UnsignedPayload,
        };
        let (instructions, _) = self.sign(method, url, headers, body, settings, at)?;
        Ok(instructions
            .headers()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect())
    }

    /// The presigned URL of `method` on `url`, good for `expires_in` from `at`: the signature
    /// in the query, the body `UNSIGNED-PAYLOAD`, `headers` signed with the `host`.
    pub(crate) fn presign(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        expires_in: Duration,
        at: SystemTime,
    ) -> Result<String, StorageError> {
        let settings = Self::settings(SignatureLocation::QueryParams, Some(expires_in));
        let (instructions, _) = self.sign(
            method,
            url,
            headers,
            SignableBody::UnsignedPayload,
            settings,
            at,
        )?;
        let mut url = url.to_string();
        for (name, value) in instructions.params() {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&query_value(name));
            url.push('=');
            url.push_str(&query_value(value));
        }
        Ok(url)
    }

    fn sign(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: SignableBody<'_>,
        settings: SigningSettings,
        at: SystemTime,
    ) -> Result<(aws_sigv4::http_request::SigningInstructions, String), StorageError> {
        let params = v4::SigningParams::builder()
            .identity(&self.identity)
            .region(&self.region)
            .name("s3")
            .time(at)
            .settings(settings)
            .build()
            .map_err(|error| signing_error(&error))?
            .into();
        let request = SignableRequest::new(method, url, headers.iter().copied(), body)
            .map_err(|error| signing_error(&error))?;
        Ok(sign(request, &params)
            .map_err(|error| signing_error(&error))?
            .into_parts())
    }
}

fn signing_error(error: &dyn std::fmt::Display) -> StorageError {
    StorageError::Provider {
        status: 0,
        code: "SigningFailed".to_string(),
        message: error.to_string(),
    }
}
