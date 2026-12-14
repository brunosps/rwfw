//! `driver: ses`: SES's API v2 with the raw message, signed with SigV4 over the reqwest rwfw
//! already has (`docs/specs/r22-email.md`, section 5). Behind the feature `ses`.

use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
use aws_sigv4::sign::v4;
use base64::Engine;

use super::{Delivered, Gate, OutgoingMessage, Refusal};
use crate::mail::classify;
use crate::mail::config::SesConfig;

/// The largest message SES takes.
pub(crate) const MAX_BYTES: usize = 40 * 1024 * 1024;
const PATH: &str = "/v2/email/outbound-emails";

pub(crate) struct Ses {
    name: String,
    config: SesConfig,
    endpoint: String,
    /// From the variables, read once: a temporary credential is not taken.
    credentials: Option<(String, String)>,
    client: reqwest::Client,
}

impl Ses {
    pub(crate) fn new(name: &str, config: SesConfig) -> anyhow::Result<Self> {
        let endpoint = config.endpoint();
        let credentials = match (
            std::env::var(&config.access_key_id_env),
            std::env::var(&config.secret_access_key_env),
        ) {
            (Ok(id), Ok(secret)) if !id.trim().is_empty() && !secret.trim().is_empty() => {
                Some((id.trim().to_string(), secret.trim().to_string()))
            }
            _ => None,
        };
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(config.timeout_secs))
            .build()?;
        Ok(Self {
            name: name.to_string(),
            config,
            endpoint,
            credentials,
            client,
        })
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.config.timeout_secs)
    }

    /// The connection, the request and the answer.
    pub(crate) fn worst_case(&self) -> Duration {
        self.timeout() * 2
    }

    pub(crate) async fn deliver(
        &self,
        message: &OutgoingMessage,
        gate: &dyn Gate,
    ) -> Result<Delivered, Refusal> {
        if message.raw.len() > MAX_BYTES {
            return Err(Refusal::MessageRefused {
                error: format!(
                    "the message has {} bytes; SES takes at most 40 MB",
                    message.raw.len()
                ),
                too_large: true,
            });
        }
        let Some((key_id, secret)) = &self.credentials else {
            return Err(Refusal::not_taken(
                format!(
                    "the credentials of mail transport `{}` are not set ({} and {})",
                    self.name, self.config.access_key_id_env, self.config.secret_access_key_env
                ),
                true,
            ));
        };
        let mut body = serde_json::json!({
            "FromEmailAddress": message.sender,
            "Destination": { "ToAddresses": message.recipients },
            "Content": { "Raw": {
                "Data": base64::engine::general_purpose::STANDARD.encode(message.raw.as_slice())
            } },
        });
        if let Some(set) = &self.config.configuration_set {
            body["ConfigurationSetName"] = serde_json::Value::String(set.clone());
        }
        let body = body.to_string().into_bytes();
        let url = format!("{}{PATH}", self.endpoint);
        let headers = self
            .sign(&url, &body, key_id, secret)
            .map_err(|error| Refusal::not_taken(format!("SES signature: {error}"), true))?;

        if !gate.open().await {
            return Err(Refusal::Fenced);
        }
        let megabytes = (message.raw.len() as u64).div_ceil(1 << 20);
        let mut request = self
            .client
            .post(&url)
            .timeout(self.timeout() * 2 + Duration::from_secs(megabytes))
            .header("content-type", "application/json")
            .body(body);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) if error.is_connect() => {
                return Err(Refusal::not_taken(format!("SES: {error}"), true));
            }
            // reqwest does not say whether the request went out whole: past the connection, a
            // timeout or a network error may come after SES took it.
            Err(error) => {
                return Err(Refusal::Uncertain {
                    error: format!("SES: no answer: {error}"),
                });
            }
        };
        let status = response.status().as_u16();
        let header_type = response
            .headers()
            .get("x-amzn-ErrorType")
            .and_then(|value| value.to_str().ok())
            .map(|value| value.split(':').next().unwrap_or(value).trim().to_string());
        let retry_after = crate::budget::retry_after(response.headers());
        let text = match response.text().await {
            Ok(text) => text,
            Err(error) if status == 200 => {
                tracing::warn!(target: super::log::TARGET, "SES took the mail; its answer did not read: {error}");
                String::new()
            }
            // The status and the header's type still say what SES did: a 429 asked to wait,
            // a 403 did not take it. Only the message, which some rows read, is lost.
            Err(error) => {
                return Err(classify::ses(
                    status,
                    header_type.as_deref(),
                    &format!("the answer did not read: {error}"),
                    retry_after,
                ));
            }
        };
        let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        if status == 200 {
            return Ok(Delivered {
                provider_id: json
                    .get("MessageId")
                    .and_then(|id| id.as_str())
                    .map(str::to_string),
                refused: Vec::new(),
            });
        }
        let body_type = json
            .get("__type")
            .or_else(|| json.get("code"))
            .and_then(|kind| kind.as_str())
            .map(|kind| kind.rsplit('#').next().unwrap_or(kind).to_string());
        let error_type = header_type.or(body_type);
        let message_text = json
            .get("message")
            .or_else(|| json.get("Message"))
            .and_then(|message| message.as_str())
            .unwrap_or(text.as_str());
        Err(classify::ses(
            status,
            error_type.as_deref(),
            message_text,
            retry_after,
        ))
    }

    /// The headers of the signature: `authorization` and `x-amz-date`, with the system's time,
    /// never the app's clock (a test's `travel` would make it invalid).
    fn sign(
        &self,
        url: &str,
        body: &[u8],
        key_id: &str,
        secret: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let identity = Credentials::new(key_id, secret, None, None, "rwfw").into();
        let params = v4::SigningParams::builder()
            .identity(&identity)
            .region(&self.config.region)
            .name("ses")
            .time(SystemTime::now())
            .settings(SigningSettings::default())
            .build()?
            .into();
        let request = SignableRequest::new(
            "POST",
            url,
            std::iter::once(("content-type", "application/json")),
            SignableBody::Bytes(body),
        )?;
        let (instructions, _signature) = sign(request, &params)?.into_parts();
        let mut signed = http::Request::builder()
            .method("POST")
            .uri(url)
            .body(())?;
        instructions.apply_to_request_http1x(&mut signed);
        Ok(signed
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
            })
            .collect())
    }
}

#[cfg(test)]
#[path = "ses_tests.rs"]
mod tests;
