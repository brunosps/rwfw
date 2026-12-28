//! The `trace:` section (`docs/TRACING.md`).
//!
//! The headers carry the password of the collector: no error and no `Debug` shows their values.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Url;
use serde::Deserialize;

use crate::mail::config::is_loopback;

/// The `trace:` section. Without an `endpoint` nothing leaves the process.
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct TraceConfig {
    /// The collector's URL; the spans go to `<endpoint>/v1/traces`.
    pub endpoint: Option<String>,
    /// The `service.name` of the spans.
    pub service: Option<String>,
    /// The share of the requests that is sent, from 0 to 1.
    pub sample: f64,
    /// Sent with each batch. A `_` in a name is a `-`, so the environment can give them.
    pub headers: BTreeMap<String, String>,
    /// Send the tenant of the request.
    pub tenant: bool,
}

impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            endpoint: None,
            service: None,
            sample: 1.0,
            headers: BTreeMap::new(),
            tenant: false,
        }
    }
}

impl std::fmt::Debug for TraceConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A URL that `check` refuses may carry a password.
        let endpoint = self.endpoint.as_deref().map(|text| match url(text) {
            Ok(_) => text,
            Err(_) => "<hidden>",
        });
        f.debug_struct("TraceConfig")
            .field("endpoint", &endpoint)
            .field("service", &self.service)
            .field("sample", &self.sample)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("tenant", &self.tenant)
            .finish()
    }
}

/// Read and check the `trace:` section, as the config crate gives it. An empty `endpoint` comes
/// out as `None`.
pub(crate) fn read(value: config::Value) -> anyhow::Result<TraceConfig> {
    match value.kind {
        config::ValueKind::Nil => return Ok(TraceConfig::default()),
        config::ValueKind::Table(_) => {}
        // serde's own error would quote the value.
        _ => anyhow::bail!("config `trace` is invalid: it must be a map"),
    }
    let mut config: TraceConfig = serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error.path().to_string();
        if path == "." {
            anyhow::anyhow!("config `trace` is invalid: {}", error.inner())
        } else if path.starts_with("headers") {
            // serde's error would quote the value.
            invalid(&path, "it must be a map of names to texts")
        } else {
            invalid(&path, error.inner())
        }
    })?;
    config.endpoint = config
        .endpoint
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    config.check()?;
    Ok(config)
}

fn invalid(key: &str, why: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("config `trace` is invalid: `{key}`: {why}")
}

/// The collector's URL. The error never quotes it.
fn url(text: &str) -> Result<Url, &'static str> {
    let url = Url::parse(text.trim()).map_err(|_| "it is not a URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("it must start with http:// or https://");
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("it has no host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("it cannot have a user or a password: send them in `headers`");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("it cannot have a query or a fragment");
    }
    Ok(url)
}

impl TraceConfig {
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        if let Some(endpoint) = self.endpoint.as_deref()
            && !endpoint.trim().is_empty()
        {
            url(endpoint).map_err(|why| invalid("endpoint", why))?;
        }
        if !(0.0..=1.0).contains(&self.sample) {
            return Err(invalid("sample", "it must be from 0 to 1"));
        }
        if let Some(service) = &self.service
            && service.trim().is_empty()
        {
            return Err(invalid("service", "it is empty"));
        }
        self.header_map()?;
        Ok(())
    }

    /// The headers as they go out, their values marked as sensitive.
    pub(crate) fn header_map(&self) -> anyhow::Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        for (name, value) in &self.headers {
            let key = format!("headers.{name}");
            let name = HeaderName::from_bytes(name.replace('_', "-").as_bytes())
                .map_err(|_| invalid(&key, "it is not a header name"))?;
            let mut value = HeaderValue::from_str(value)
                .map_err(|_| invalid(&key, "the value cannot go in a header"))?;
            value.set_sensitive(true);
            if headers.insert(name, value).is_some() {
                return Err(invalid(&key, "the same header is there twice"));
            }
        }
        Ok(headers)
    }

    /// Whether the collector is on this machine.
    pub(crate) fn is_local(&self) -> bool {
        self.endpoint
            .as_deref()
            .and_then(|text| url(text).ok())
            .is_some_and(|url| url.host_str().is_some_and(is_loopback))
    }

    /// What the boot warns about: headers that leave the machine in plain text.
    pub(crate) fn warnings(&self) -> Option<String> {
        if self.headers.is_empty() {
            return None;
        }
        let url = url(self.endpoint.as_deref()?).ok()?;
        let plain = url.scheme() == "http" && !self.is_local();
        plain.then(|| {
            "trace.endpoint is http:// to another machine: trace.headers go in plain text"
                .to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(yaml: &str) -> config::Value {
        config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .build()
            .unwrap()
            .get::<config::Value>("trace")
            .unwrap()
    }

    fn refused(yaml: &str) -> String {
        format!("{:#}", read(value(yaml)).unwrap_err())
    }

    #[test]
    fn the_defaults_send_nothing() {
        let config = read(value("trace: {}")).unwrap();
        assert_eq!(config.endpoint, None);
        assert_eq!(config.service, None);
        assert_eq!(config.sample, 1.0);
        assert!(config.headers.is_empty());
        assert!(!config.tenant);
        assert_eq!(
            read(value("trace: { endpoint: '  ' }")).unwrap().endpoint,
            None
        );
    }

    #[test]
    fn a_section_reads_with_numbers_as_text() {
        let config = read(value(
            "trace: { endpoint: 'https://c.example/otlp/', service: s, sample: '0.5', \
             tenant: 'true', headers: { x_api_key: k } }",
        ))
        .unwrap();
        assert_eq!(config.sample, 0.5);
        assert!(config.tenant);
        let headers = config.header_map().unwrap();
        assert_eq!(headers["x-api-key"], "k");
        assert!(headers["x-api-key"].is_sensitive());
    }

    #[test]
    fn each_refusal_names_the_key() {
        for (yaml, key) in [
            ("trace: { endpoint: 'not a url' }", "`endpoint`"),
            ("trace: { endpoint: 'localhost:4318' }", "`endpoint`"),
            ("trace: { endpoint: 'ftp://h' }", "`endpoint`"),
            ("trace: { endpoint: 'http://' }", "`endpoint`"),
            ("trace: { endpoint: 'http://u:s3cret@h' }", "`endpoint`"),
            ("trace: { endpoint: 'http://s3cret@h' }", "`endpoint`"),
            ("trace: { endpoint: 'http://h?key=s3cret' }", "`endpoint`"),
            ("trace: { endpoint: 'http://h#s3cret' }", "`endpoint`"),
            ("trace: { sample: 1.5 }", "`sample`"),
            ("trace: { sample: -0.1 }", "`sample`"),
            ("trace: { sample: 'nan' }", "`sample`"),
            ("trace: { sample: 'many' }", "`sample`"),
            ("trace: { service: ' ' }", "`service`"),
            ("trace: { headers: { 'a b': s3cret } }", "`headers.a b`"),
            ("trace: { headers: { a: \"s3cret\\n\" } }", "`headers.a`"),
            ("trace: { headers: { a_b: s3cret, a-b: s3cret } }", "twice"),
            ("trace: { headers: 'a=s3cret' }", "`headers`"),
            ("trace: { headers: { a: [s3cret] } }", "`headers"),
            ("trace: { sampel: 1 }", "sampel"),
            ("trace: 's3cret'", "must be a map"),
        ] {
            let error = refused(yaml);
            assert!(error.starts_with("config `trace` is invalid"), "{error}");
            assert!(error.contains(key), "{yaml}: {error}");
            assert!(!error.contains("s3cret"), "{yaml}: {error}");
        }
    }

    #[test]
    fn debug_hides_the_secrets() {
        let config = TraceConfig {
            endpoint: Some("http://u:s3cret@h".to_string()),
            headers: BTreeMap::from([("authorization".to_string(), "s3cret".to_string())]),
            ..TraceConfig::default()
        };
        let debug = format!("{config:?}");
        assert!(debug.contains("authorization"), "{debug}");
        assert!(!debug.contains("s3cret"), "{debug}");
    }

    #[test]
    fn headers_in_plain_text_to_another_machine_warn() {
        let mut config = TraceConfig::default();
        config.headers.insert("a".to_string(), "s3cret".to_string());
        for (endpoint, warns) in [
            ("http://collector.example:4318", true),
            ("http://10.0.0.1", true),
            ("https://collector.example", false),
            ("http://localhost:4318", false),
            ("http://127.9.9.9", false),
            ("http://[::1]:4318", false),
        ] {
            config.endpoint = Some(endpoint.to_string());
            assert_eq!(config.warnings().is_some(), warns, "{endpoint}");
        }
        config.endpoint = Some("http://collector.example".to_string());
        config.headers.clear();
        assert_eq!(config.warnings(), None);
    }
}
