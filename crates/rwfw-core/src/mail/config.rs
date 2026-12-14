//! The `mail:` section (`docs/MAIL.md`, "Configuration").
//!
//! Each transport is read in two passes: its `driver` first, then its keys into the driver's own
//! struct, which denies unknown keys. One pass through a tagged enum would buffer the values and
//! lose the config crate's conversion of text to numbers, and a port from the environment
//! (`RWFW__MAIL__TRANSPORTS__RELAY__PORT=2525`) arrives as text.

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::Deserialize;

use super::Address;
use crate::config::names_list;

/// The name of the transport the tests use when the config has none.
pub(crate) const IMPLICIT_MEMORY: &str = "memory";
/// The name of the transport of the declared development when the config has none.
pub(crate) const IMPLICIT_LOG: &str = "log";

/// The `mail:` section, read and checked: the addresses parsed, the domains of `allow_domains`
/// in ASCII, and `send_by` naming transports that exist.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct MailConfig {
    /// The sender when the envelope has none.
    pub from: Option<Address>,
    pub reply_to: Option<Address>,
    pub transports: BTreeMap<String, TransportConfig>,
    /// The order of the failover.
    pub send_by: Vec<String>,
    /// How long a finished row stays in `rwfw_mails`, from its last change.
    pub keep_days: u32,
    pub max_attachments_mb: u32,
    pub redirect_to: Option<Address>,
    pub redirect_header: bool,
    /// `example.com` or `*.example.org`, lower case, the domain in ASCII.
    pub allow_domains: Vec<String>,
    pub deliver: bool,
    /// The transports came from the framework (`log` in development, `memory` in the tests),
    /// not from the config: they have no budget.
    pub(crate) implicit: bool,
}

impl Default for MailConfig {
    fn default() -> Self {
        Self {
            from: None,
            reply_to: None,
            transports: BTreeMap::new(),
            send_by: Vec::new(),
            keep_days: 30,
            max_attachments_mb: 10,
            redirect_to: None,
            redirect_header: false,
            allow_domains: Vec::new(),
            deliver: false,
            implicit: false,
        }
    }
}

/// One entry of `mail.transports`, by its `driver`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum TransportConfig {
    Smtp(SmtpConfig),
    Ses(SesConfig),
    Log,
    Memory,
    /// A transport the app gives with `RwfwApp::mail_transport`.
    App,
}

impl TransportConfig {
    pub fn driver(&self) -> &'static str {
        match self {
            TransportConfig::Smtp(_) => "smtp",
            TransportConfig::Ses(_) => "ses",
            TransportConfig::Log => "log",
            TransportConfig::Memory => "memory",
            TransportConfig::App => "app",
        }
    }

    /// Whether the mail reaches a real mailbox: `smtp` outside the loopback, `ses` and `app`.
    pub(crate) fn delivers(&self) -> bool {
        match self {
            TransportConfig::Smtp(smtp) => !is_loopback(&smtp.host),
            TransportConfig::Ses(_) | TransportConfig::App => true,
            TransportConfig::Log | TransportConfig::Memory => false,
        }
    }
}

/// How the SMTP connection is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tls {
    /// The server must offer STARTTLS; never falls back to plain text.
    Starttls,
    /// Implicit TLS, the port 465.
    Tls,
    /// No TLS: only for the loopback when there is a password.
    None,
}

/// `driver: smtp`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct SmtpConfig {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default = "starttls")]
    pub tls: Tls,
    #[serde(default)]
    pub username: Option<String>,
    /// The name of the environment variable with the password.
    #[serde(default)]
    pub password_env: Option<String>,
    #[serde(default = "fifteen")]
    pub timeout_secs: u64,
    #[serde(default = "one_twenty")]
    pub final_timeout_secs: u64,
    /// The name in the EHLO; the domain of the sender when absent.
    #[serde(default)]
    pub hello_name: Option<String>,
}

impl SmtpConfig {
    /// The port, or the default of the `tls`.
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(match self.tls {
            Tls::Starttls => 587,
            Tls::Tls => 465,
            Tls::None => 25,
        })
    }
}

/// `driver: ses`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct SesConfig {
    pub region: String,
    #[serde(default = "aws_access_key_id")]
    pub access_key_id_env: String,
    #[serde(default = "aws_secret_access_key")]
    pub secret_access_key_env: String,
    #[serde(default)]
    pub configuration_set: Option<String>,
    /// `https://email.{region}.amazonaws.com` when absent.
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default = "fifteen")]
    pub timeout_secs: u64,
}

impl SesConfig {
    pub fn endpoint(&self) -> String {
        match &self.endpoint {
            Some(endpoint) => endpoint.trim_end_matches('/').to_string(),
            None => format!("https://email.{}.amazonaws.com", self.region),
        }
    }
}

fn starttls() -> Tls {
    Tls::Starttls
}

fn fifteen() -> u64 {
    15
}

fn one_twenty() -> u64 {
    120
}

fn aws_access_key_id() -> String {
    "AWS_ACCESS_KEY_ID".to_string()
}

fn aws_secret_access_key() -> String {
    "AWS_SECRET_ACCESS_KEY".to_string()
}

/// The drivers without keys: an entry with any key but `driver` does not read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoKeys {}

/// The keys of `mail:` but `transports`.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Base {
    from: Option<String>,
    reply_to: Option<String>,
    #[serde(deserialize_with = "names_list")]
    send_by: Vec<String>,
    keep_days: u32,
    max_attachments_mb: u32,
    redirect_to: Option<String>,
    redirect_header: bool,
    #[serde(deserialize_with = "names_list")]
    allow_domains: Vec<String>,
    deliver: bool,
}

impl Default for Base {
    fn default() -> Self {
        let defaults = MailConfig::default();
        Self {
            from: None,
            reply_to: None,
            send_by: Vec::new(),
            keep_days: defaults.keep_days,
            max_attachments_mb: defaults.max_attachments_mb,
            redirect_to: None,
            redirect_header: false,
            allow_domains: Vec::new(),
            deliver: false,
        }
    }
}

/// Deserialize `value` into `T`, with the path of the key that does not read.
fn read_at<T: serde::de::DeserializeOwned>(value: config::Value, at: &str) -> anyhow::Result<T> {
    serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error.path().to_string();
        if path == "." {
            anyhow::anyhow!("config `{at}` is invalid: {}", error.inner())
        } else {
            anyhow::anyhow!("config `{at}` is invalid: `{path}`: {}", error.inner())
        }
    })
}

fn table(value: config::Value, at: &str) -> anyhow::Result<config::Map<String, config::Value>> {
    if matches!(value.kind, config::ValueKind::Nil) {
        return Ok(config::Map::new());
    }
    value
        .into_table()
        .map_err(|error| anyhow::anyhow!("config `{at}` is invalid: {error}"))
}

/// Read the `mail:` section, as the config crate gives it.
pub(crate) fn read(value: config::Value) -> anyhow::Result<MailConfig> {
    let mut entries = table(value, "mail")?;
    let transports = entries.remove("transports");
    let base: Base = read_at(
        config::Value::new(None, config::ValueKind::Table(entries)),
        "mail",
    )?;

    let mut config = MailConfig {
        keep_days: base.keep_days,
        max_attachments_mb: base.max_attachments_mb,
        redirect_header: base.redirect_header,
        deliver: base.deliver,
        ..MailConfig::default()
    };
    if config.keep_days < 1 {
        anyhow::bail!("mail.keep_days must be at least 1");
    }
    if !(1..=1024).contains(&config.max_attachments_mb) {
        anyhow::bail!("mail.max_attachments_mb must be from 1 to 1024");
    }
    let address = |text: Option<String>, key: &str| -> anyhow::Result<Option<Address>> {
        match text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            None => Ok(None),
            Some(text) => Address::parse(text)
                .map(Some)
                .map_err(|error| anyhow::anyhow!("config `mail.{key}` is invalid: {error}")),
        }
    };
    config.from = address(base.from, "from")?;
    config.reply_to = address(base.reply_to, "reply_to")?;
    config.redirect_to = address(base.redirect_to, "redirect_to")?;
    config.allow_domains = base
        .allow_domains
        .iter()
        .map(|rule| domain_rule(rule))
        .collect::<anyhow::Result<_>>()?;

    if let Some(transports) = transports {
        for (name, value) in table(transports, "mail.transports")? {
            check_transport_name(&name)?;
            let at = format!("mail.transports.{name}");
            let transport = read_transport(value, &at)?;
            config.transports.insert(name, transport);
        }
    }

    let mut send_by = Vec::new();
    for name in base.send_by {
        if !config.transports.contains_key(&name) {
            anyhow::bail!("mail.send_by names `{name}`, which is not in mail.transports");
        }
        if send_by.contains(&name) {
            anyhow::bail!("mail.send_by names `{name}` twice");
        }
        send_by.push(name);
    }
    if send_by.is_empty() {
        match config.transports.len() {
            0 => {}
            1 => send_by.extend(config.transports.keys().cloned()),
            _ => anyhow::bail!(
                "mail.send_by is required with more than one transport: it is the order of the \
                 failover"
            ),
        }
    }
    config.send_by = send_by;
    Ok(config)
}

fn read_transport(value: config::Value, at: &str) -> anyhow::Result<TransportConfig> {
    let mut entries = table(value, at)?;
    let Some(driver) = entries.remove("driver") else {
        anyhow::bail!(
            "config `{at}` is invalid: it has no `driver` (smtp, ses, log, memory or app)"
        );
    };
    let driver = driver
        .into_string()
        .map_err(|error| anyhow::anyhow!("config `{at}.driver` is invalid: {error}"))?;
    let rest = config::Value::new(None, config::ValueKind::Table(entries));
    Ok(match driver.trim() {
        "smtp" => {
            let smtp: SmtpConfig = read_at(rest, at)?;
            if smtp.host.trim().is_empty() {
                anyhow::bail!("config `{at}.host` is empty");
            }
            if smtp.timeout_secs < 1 || smtp.final_timeout_secs < 1 {
                anyhow::bail!("{at}: timeout_secs and final_timeout_secs must be at least 1");
            }
            if smtp.password_env.is_some() && smtp.username.is_none() {
                anyhow::bail!("{at} has password_env without username");
            }
            TransportConfig::Smtp(smtp)
        }
        "ses" => {
            let ses: SesConfig = read_at(rest, at)?;
            if ses.region.trim().is_empty() {
                anyhow::bail!("config `{at}.region` is empty");
            }
            if ses.timeout_secs < 1 {
                anyhow::bail!("{at}: timeout_secs must be at least 1");
            }
            TransportConfig::Ses(ses)
        }
        "log" => {
            read_at::<NoKeys>(rest, at)?;
            TransportConfig::Log
        }
        "memory" => {
            read_at::<NoKeys>(rest, at)?;
            TransportConfig::Memory
        }
        "app" => {
            read_at::<NoKeys>(rest, at)?;
            TransportConfig::App
        }
        other => anyhow::bail!(
            "config `{at}.driver` is `{other}`, which is not one of smtp, ses, log, memory, app"
        ),
    })
}

/// A transport's name is one segment of `[a-z0-9_]`: the config crate would cut a name at a
/// dot, and the budget `rwfw.mail.<name>` takes no segment that is a budget's field.
fn check_transport_name(name: &str) -> anyhow::Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !valid {
        anyhow::bail!(
            "mail transport `{name}` has an invalid name: lower-case letters, digits and `_`, 1 \
             to 64 bytes"
        );
    }
    if crate::limits::config::is_field(name) {
        anyhow::bail!(
            "mail transport `{name}` has a name its budget cannot take (`{name}` is a field of \
             limits.budgets): choose another"
        );
    }
    Ok(())
}

/// `Example.COM` → `example.com`, `*.Açaí.br` → `*.xn--aa-4iaz.br`.
fn domain_rule(rule: &str) -> anyhow::Result<String> {
    let rule = rule.trim();
    let (wildcard, domain) = match rule.strip_prefix("*.") {
        Some(domain) => (true, domain),
        None => (false, rule),
    };
    let ascii = idna::domain_to_ascii(domain)
        .ok()
        .filter(|ascii| ascii.contains('.') && !ascii.contains('*'))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "mail.allow_domains has `{rule}`, which is not a domain (example.com or \
                 *.example.com)"
            )
        })?;
    Ok(if wildcard {
        format!("*.{ascii}")
    } else {
        ascii
    })
}

/// Whether `domain` (lower case, ASCII) passes one of the `allow_domains`: the whole domain,
/// or a subdomain of a `*.` rule.
pub(crate) fn domain_allowed(rules: &[String], domain: &str) -> bool {
    rules.iter().any(|rule| match rule.strip_prefix("*.") {
        Some(parent) => domain
            .strip_suffix(parent)
            .is_some_and(|head| head.len() > 1 && head.ends_with('.')),
        None => domain == rule,
    })
}

/// `localhost`, `127.0.0.0/8` and `::1`, with or without brackets.
pub(crate) fn is_loopback(host: &str) -> bool {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_yaml(yaml: &str) -> anyhow::Result<MailConfig> {
        let config = config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .build()?;
        read(config.get::<config::Value>("mail")?)
    }

    #[test]
    fn reads_the_transports_by_driver() {
        let config = from_yaml(
            "mail:\n  from: \"Example <noreply@example.com>\"\n  transports:\n    relay:\n      \
             driver: smtp\n      host: smtp.example.com\n      username: apikey\n      \
             password_env: SMTP_PASSWORD\n    ses:\n      driver: ses\n      region: us-east-1\n  \
             send_by: [relay, ses]\n",
        )
        .unwrap();
        assert_eq!(config.send_by, ["relay", "ses"]);
        let TransportConfig::Smtp(smtp) = &config.transports["relay"] else {
            panic!("{:?}", config.transports["relay"]);
        };
        assert_eq!(smtp.port(), 587);
        assert_eq!(smtp.tls, Tls::Starttls);
        assert_eq!(smtp.timeout_secs, 15);
        assert_eq!(smtp.final_timeout_secs, 120);
        let TransportConfig::Ses(ses) = &config.transports["ses"] else {
            panic!();
        };
        assert_eq!(ses.endpoint(), "https://email.us-east-1.amazonaws.com");
        assert_eq!(ses.access_key_id_env, "AWS_ACCESS_KEY_ID");
        assert_eq!(config.from.unwrap().email(), "noreply@example.com");
        assert_eq!(config.keep_days, 30);
    }

    #[test]
    fn a_port_from_the_environment_reads_as_text() {
        let config = config::Config::builder()
            .add_source(config::File::from_str(
                "mail:\n  transports:\n    relay: { driver: smtp, host: localhost, tls: none }\n",
                config::FileFormat::Yaml,
            ))
            .set_override("mail.transports.relay.port", "2525")
            .unwrap()
            .set_override("mail.send_by", "relay")
            .unwrap()
            .build()
            .unwrap();
        let mail = read(config.get::<config::Value>("mail").unwrap()).unwrap();
        let TransportConfig::Smtp(smtp) = &mail.transports["relay"] else {
            panic!();
        };
        assert_eq!(smtp.port(), 2525);
        assert_eq!(mail.send_by, ["relay"]);
    }

    #[test]
    fn one_transport_is_the_send_by() {
        let config = from_yaml("mail:\n  transports:\n    out: { driver: log }\n").unwrap();
        assert_eq!(config.send_by, ["out"]);
    }

    #[test]
    fn refuses_what_does_not_read() {
        for (yaml, expected) in [
            (
                "mail:\n  transports:\n    relay: { driver: smtp, host: h, prot: 25 }\n",
                "`mail.transports.relay` is invalid: `prot`",
            ),
            (
                "mail:\n  transports:\n    relay: { driver: carrier }\n",
                "not one of smtp, ses, log, memory, app",
            ),
            (
                "mail:\n  transports:\n    relay: { host: h }\n",
                "has no `driver`",
            ),
            (
                "mail:\n  form: x@example.com\n",
                "`mail` is invalid: `form`: unknown field",
            ),
            (
                "mail:\n  transports:\n    a: { driver: log }\n    b: { driver: log }\n",
                "mail.send_by is required",
            ),
            (
                "mail:\n  transports:\n    a: { driver: log }\n  send_by: [a, backup]\n",
                "mail.send_by names `backup`, which is not in mail.transports",
            ),
            (
                "mail:\n  transports:\n    rate: { driver: log }\n",
                "a name its budget cannot take",
            ),
            (
                "mail:\n  transports:\n    re-lay: { driver: log }\n",
                "has an invalid name",
            ),
            (
                "mail:\n  from: joão@example.com\n",
                "`mail.from` is invalid",
            ),
            (
                "mail:\n  allow_domains: [localhost]\n",
                "which is not a domain",
            ),
            (
                "mail:\n  transports:\n    out: { driver: log, host: h }\n",
                "unknown field `host`",
            ),
        ] {
            let error = from_yaml(yaml).unwrap_err().to_string();
            assert!(error.contains(expected), "{yaml}: {error}");
        }
    }

    #[test]
    fn the_allowed_domains_match_the_whole_domain() {
        let config =
            from_yaml("mail:\n  allow_domains: \"Example.com, *.example.org, *.Açaí.br\"\n")
                .unwrap();
        assert_eq!(
            config.allow_domains,
            ["example.com", "*.example.org", "*.xn--aa-4iaz.br"]
        );
        let rules = &config.allow_domains;
        assert!(domain_allowed(rules, "example.com"));
        assert!(!domain_allowed(rules, "evilexample.com"));
        assert!(!domain_allowed(rules, "mail.example.com"));
        assert!(domain_allowed(rules, "mail.example.org"));
        assert!(domain_allowed(rules, "a.b.example.org"));
        assert!(!domain_allowed(rules, "example.org"));
        assert!(!domain_allowed(rules, "evilexample.org"));
    }

    #[test]
    fn the_loopback_hosts() {
        for host in [
            "localhost",
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "[::1]",
            "LocalHost",
        ] {
            assert!(is_loopback(host), "{host}");
        }
        for host in ["smtp.example.com", "10.0.0.1", "localhost.example.com"] {
            assert!(!is_loopback(host), "{host}");
        }
    }
}
