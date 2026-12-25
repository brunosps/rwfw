//! [`Envelope`]: who gets a mail, from whom, with which subject and headers.

use serde::Serialize;

use super::Address;
use super::config::{MailConfig, domain_allowed};

/// The most recipients of one mail, To, Cc and Bcc together: what SES takes.
pub(crate) const MAX_RECIPIENTS: usize = 50;
/// The longest subject: a header line is 998 bytes.
pub(crate) const MAX_SUBJECT: usize = 998;
const MAX_HEADER_VALUE: usize = 900;

/// The headers rwfw writes, and those of the transport: a Mailable's `.header(..)` cannot set
/// them.
const RESERVED_HEADERS: [&str; 17] = [
    "message-id",
    "date",
    "from",
    "to",
    "cc",
    "bcc",
    "reply-to",
    "subject",
    "mime-version",
    "auto-submitted",
    "sender",
    "return-path",
    "received",
    "dkim-signature",
    "content-language",
    "x-rwfw-original-to",
    "in-reply-to",
];

/// The recipients, subject, sender and headers of one mail.
///
/// ```ignore
/// Envelope::to(address)              // the first recipient
///     .also_to(other)                // more recipients
///     .cc(address).bcc(address)
///     .subject("Your receipt")
///     .from(Address::named("Billing", "billing@example.com")?)   // else mail.from
///     .reply_to(address)             // else mail.reply_to, if any
///     .header("Feedback-ID", "receipt:billing")
/// ```
#[derive(Debug, Clone, Default)]
#[must_use]
pub struct Envelope {
    pub(crate) to: Vec<Address>,
    pub(crate) cc: Vec<Address>,
    pub(crate) bcc: Vec<Address>,
    pub(crate) subject: String,
    pub(crate) from: Option<Address>,
    pub(crate) reply_to: Option<Address>,
    pub(crate) headers: Vec<(String, String)>,
}

impl Envelope {
    /// An envelope to `address`.
    pub fn to(address: Address) -> Self {
        Self {
            to: vec![address],
            ..Self::default()
        }
    }

    /// One more `To` recipient.
    pub fn also_to(mut self, address: Address) -> Self {
        self.to.push(address);
        self
    }

    pub fn cc(mut self, address: Address) -> Self {
        self.cc.push(address);
        self
    }

    /// A recipient only the transport sees: never in the headers.
    pub fn bcc(mut self, address: Address) -> Self {
        self.bcc.push(address);
        self
    }

    /// The subject; a line break becomes a space and a NUL leaves, as a subject often comes
    /// from a user.
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = subject
            .into()
            .chars()
            .filter(|c| *c != '\0')
            .map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c })
            .collect();
        self
    }

    /// The sender, over `mail.from`.
    pub fn from(mut self, address: Address) -> Self {
        self.from = Some(address);
        self
    }

    /// Where replies go, over `mail.reply_to`.
    pub fn reply_to(mut self, address: Address) -> Self {
        self.reply_to = Some(address);
        self
    }

    /// One more header: its name is `[A-Za-z0-9-]` and not one rwfw or the transport writes;
    /// its value has no line break. Checked at the enqueue.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn to_addresses(&self) -> &[Address] {
        &self.to
    }

    pub fn cc_addresses(&self) -> &[Address] {
        &self.cc
    }

    pub fn bcc_addresses(&self) -> &[Address] {
        &self.bcc
    }

    pub fn subject_line(&self) -> &str {
        &self.subject
    }

    pub fn from_address(&self) -> Option<&Address> {
        self.from.as_ref()
    }

    pub fn reply_to_address(&self) -> Option<&Address> {
        self.reply_to.as_ref()
    }

    pub fn extra_headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// Every recipient: To, Cc, then Bcc.
    pub(crate) fn recipients(&self) -> impl Iterator<Item = &Address> {
        self.to.iter().chain(&self.cc).chain(&self.bcc)
    }

    /// What the enqueue checks, before any SQL: the error goes back to whoever sent the mail.
    pub(crate) fn check(&self) -> Result<(), String> {
        let count = self.to.len() + self.cc.len() + self.bcc.len();
        if count == 0 {
            return Err("the envelope has no recipient".to_string());
        }
        if count > MAX_RECIPIENTS {
            return Err(format!(
                "the envelope has {count} recipients; a mail takes at most {MAX_RECIPIENTS} \
                 (To, Cc and Bcc together)"
            ));
        }
        if self.subject.len() > MAX_SUBJECT {
            return Err(format!(
                "the subject has {} bytes; it takes at most {MAX_SUBJECT}",
                self.subject.len()
            ));
        }
        for (name, value) in &self.headers {
            check_header(name, value)?;
        }
        Ok(())
    }

    /// The recipients as the ledger keeps them: `{"to": [..], "cc": [..], "bcc": [..]}`.
    pub(crate) fn recipients_json(&self) -> serde_json::Value {
        #[derive(Serialize)]
        struct Recipients<'a> {
            to: &'a [Address],
            cc: &'a [Address],
            bcc: &'a [Address],
        }
        serde_json::to_value(Recipients {
            to: &self.to,
            cc: &self.cc,
            bcc: &self.bcc,
        })
        .unwrap_or(serde_json::Value::Null)
    }

    /// The envelope the worker sends, after `mail.redirect_to` and `mail.allow_domains`.
    pub(crate) fn route(&self, config: &MailConfig) -> Routed {
        if let Some(redirect) = &config.redirect_to {
            let original = config.redirect_header.then(|| {
                self.to
                    .iter()
                    .chain(&self.cc)
                    .map(|address| address.email().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            });
            return Routed {
                to: vec![redirect.clone()],
                cc: Vec::new(),
                bcc: Vec::new(),
                keep_reply_to: false,
                original_to: original.filter(|text| !text.is_empty()),
                removed: 0,
            };
        }
        if config.allow_domains.is_empty() {
            return Routed {
                to: self.to.clone(),
                cc: self.cc.clone(),
                bcc: self.bcc.clone(),
                keep_reply_to: true,
                original_to: None,
                removed: 0,
            };
        }
        let mut removed = 0;
        let mut keep = |list: &[Address]| -> Vec<Address> {
            list.iter()
                .filter(|address| {
                    let allowed = domain_allowed(&config.allow_domains, address.domain());
                    if !allowed {
                        removed += 1;
                    }
                    allowed
                })
                .cloned()
                .collect()
        };
        let to = keep(&self.to);
        let cc = keep(&self.cc);
        let bcc = keep(&self.bcc);
        Routed {
            to,
            cc,
            bcc,
            keep_reply_to: true,
            original_to: None,
            removed,
        }
    }
}

/// The recipients the worker sends to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Routed {
    pub(crate) to: Vec<Address>,
    pub(crate) cc: Vec<Address>,
    pub(crate) bcc: Vec<Address>,
    /// `false` under `redirect_to`: the QA's "reply all" does not reach the customer.
    pub(crate) keep_reply_to: bool,
    /// `X-Rwfw-Original-To`, with `mail.redirect_header`.
    pub(crate) original_to: Option<String>,
    /// How many `allow_domains` took out.
    pub(crate) removed: usize,
}

impl Routed {
    pub(crate) fn is_empty(&self) -> bool {
        self.to.is_empty() && self.cc.is_empty() && self.bcc.is_empty()
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = &Address> {
        self.to.iter().chain(&self.cc).chain(&self.bcc)
    }
}

fn check_header(name: &str, value: &str) -> Result<(), String> {
    let valid_name = !name.is_empty()
        && name.len() <= 76
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !valid_name {
        return Err(format!(
            "the header `{name}` has an invalid name: letters, digits and `-`"
        ));
    }
    let lower = name.to_ascii_lowercase();
    if RESERVED_HEADERS.contains(&lower.as_str())
        || lower.starts_with("content-")
        || lower.starts_with("resent-")
    {
        return Err(format!(
            "the header `{name}` is written by rwfw or by the transport: set it with the \
             envelope's own methods, or leave it out"
        ));
    }
    if value.contains(['\r', '\n']) {
        return Err(format!("the header `{name}` has a line break in its value"));
    }
    if value.len() > MAX_HEADER_VALUE {
        return Err(format!(
            "the header `{name}` has a value longer than {MAX_HEADER_VALUE} bytes"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> Address {
        Address::parse(text).unwrap()
    }

    #[test]
    fn the_subject_loses_its_line_breaks() {
        let envelope = Envelope::to(address("a@example.com")).subject("Vault\r\nBcc: x");
        assert_eq!(envelope.subject_line(), "Vault  Bcc: x");
        let envelope = Envelope::to(address("a@example.com")).subject("Va\0ult");
        assert_eq!(envelope.subject_line(), "Vault");
    }

    #[test]
    fn the_checks_of_the_enqueue() {
        let base = || Envelope::to(address("a@example.com")).subject("Hi");
        assert!(base().check().is_ok());
        assert!(
            base()
                .header("Feedback-ID", "receipt:billing")
                .check()
                .is_ok()
        );
        let mut many = base();
        for n in 0..MAX_RECIPIENTS {
            many = many.bcc(address(&format!("b{n}@example.com")));
        }
        assert!(many.check().unwrap_err().contains("at most 50"));
        assert!(base().subject("x".repeat(999)).check().is_err());
        for name in ["Bcc", "Content-Type", "Resent-From", "X Bad", "Message-ID"] {
            assert!(base().header(name, "v").check().is_err(), "{name}");
        }
        assert!(
            base()
                .header("Feedback-ID", "a\r\nBcc: x")
                .check()
                .unwrap_err()
                .contains("line break")
        );
        assert!(
            Envelope::default()
                .check()
                .unwrap_err()
                .contains("no recipient")
        );
    }

    #[test]
    fn redirect_to_takes_every_recipient() {
        let envelope = Envelope::to(address("a@client.com"))
            .cc(address("b@client.com"))
            .bcc(address("audit@client.com"));
        let config = MailConfig {
            redirect_to: Some(address("qa@example.com")),
            redirect_header: true,
            ..MailConfig::default()
        };
        let routed = envelope.route(&config);
        assert_eq!(routed.to, [address("qa@example.com")]);
        assert!(routed.cc.is_empty() && routed.bcc.is_empty());
        assert!(!routed.keep_reply_to);
        assert_eq!(
            routed.original_to.as_deref(),
            Some("a@client.com, b@client.com")
        );
        let quiet = MailConfig {
            redirect_header: false,
            ..config
        };
        assert_eq!(envelope.route(&quiet).original_to, None);
    }

    #[test]
    fn allow_domains_takes_the_others_out() {
        let envelope = Envelope::to(address("a@example.com"))
            .also_to(address("b@evilexample.com"))
            .bcc(address("c@mail.example.org"));
        let config = MailConfig {
            allow_domains: vec!["example.com".into(), "*.example.org".into()],
            ..MailConfig::default()
        };
        let routed = envelope.route(&config);
        assert_eq!(routed.to, [address("a@example.com")]);
        assert_eq!(routed.bcc, [address("c@mail.example.org")]);
        assert_eq!(routed.removed, 1);
        let none = Envelope::to(address("b@evilexample.com")).route(&config);
        assert!(none.is_empty());
    }
}
