//! `driver: memory`: keeps the messages in the process, for the tests. It may fail the next
//! send with a class, for the failover's tests.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The order of the messages across the `memory` transports of the process.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

use super::{Delivered, OutgoingMessage, Refusal};
use crate::mail::{Address, Attachment, MailId};

/// How the next send through a `memory` transport fails: `app.mail().fail_next(..)`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MailFault {
    /// Not taken, the transport at fault: one failure for its circuit.
    Down,
    /// Not taken, about this message.
    NotTaken,
    /// The provider asks to wait this long.
    Throttled(Duration),
    /// Refused for now.
    Deferred,
    /// May have been taken: the message is kept, as a provider that took it would.
    Uncertain,
    /// Every recipient refused.
    RefusedRecipients,
    /// This message refused (its content).
    RefusedMessage,
    /// This message refused for its size.
    TooLarge,
}

/// A message a `memory` transport took.
#[derive(Debug, Clone)]
pub struct SentMail {
    pub(crate) transport: String,
    pub(crate) message: OutgoingMessage,
    /// The order across the transports, for `app.mail().sent()`.
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub(crate) sequence: u64,
}

impl SentMail {
    /// A message rendered without a transport: `app.mail().render(..)`.
    #[cfg(feature = "testing")]
    pub(crate) fn rendered(message: OutgoingMessage) -> Self {
        Self {
            transport: String::new(),
            message,
            sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// The transport that took it.
    pub fn transport(&self) -> &str {
        &self.transport
    }

    pub fn mailable(&self) -> &str {
        self.message.mailable
    }

    pub fn mail_id(&self) -> MailId {
        self.message.mail_id
    }

    pub fn message_id(&self) -> &str {
        &self.message.message_id
    }

    pub fn from(&self) -> &Address {
        &self.message.rendered.from
    }

    pub fn to(&self) -> &[Address] {
        &self.message.rendered.to
    }

    pub fn cc(&self) -> &[Address] {
        &self.message.rendered.cc
    }

    pub fn bcc(&self) -> &[Address] {
        &self.message.rendered.bcc
    }

    pub fn reply_to(&self) -> Option<&Address> {
        self.message.rendered.reply_to.as_ref()
    }

    pub fn subject(&self) -> &str {
        &self.message.rendered.subject
    }

    /// The HTML part, after the CSS was inlined; `None` for a text-only mail.
    pub fn html(&self) -> Option<&str> {
        self.message.rendered.html.as_deref()
    }

    /// The text part, written or made from the HTML.
    pub fn text(&self) -> &str {
        &self.message.rendered.text
    }

    /// A header of the message, by name in any case, as written before the encoding.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.message
            .rendered
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn attachments(&self) -> &[Attachment] {
        &self.message.rendered.attachments
    }

    /// The MIME bytes, as a transport sends them.
    pub fn raw(&self) -> &[u8] {
        &self.message.raw
    }

    /// The envelope's recipients, after `redirect_to` and `allow_domains`.
    pub fn envelope_recipients(&self) -> &[String] {
        &self.message.recipients
    }

    /// Whether `email` is among the envelope's recipients.
    pub fn is_to(&self, email: &str) -> bool {
        self.message
            .recipients
            .iter()
            .any(|recipient| recipient.eq_ignore_ascii_case(email))
    }

    /// The first link of the HTML or of the text that has `fragment`.
    pub fn link_containing(&self, fragment: &str) -> Option<String> {
        let html = self.html().unwrap_or_default();
        links(html, "href=\"")
            .chain(links(self.text(), ""))
            .find(|link| link.contains(fragment))
            .map(|link| link.replace("&amp;", "&"))
    }
}

/// The URLs of `text`: after each `prefix` (`href="`), or each `http` when it is empty.
fn links<'a>(text: &'a str, prefix: &'static str) -> impl Iterator<Item = String> + 'a {
    let marker = if prefix.is_empty() { "http" } else { prefix };
    text.match_indices(marker).filter_map(move |(at, _)| {
        let start = if prefix.is_empty() {
            at
        } else {
            at + prefix.len()
        };
        let rest = &text[start..];
        let end = rest
            .find(|c: char| c == '"' || c.is_whitespace() || c == '<' || c == ']' || c == ')')
            .unwrap_or(rest.len());
        let link = &rest[..end];
        (link.starts_with("http://") || link.starts_with("https://") || link.starts_with('/'))
            .then(|| link.to_string())
    })
}

pub(crate) struct Memory {
    name: String,
    sent: Mutex<Vec<SentMail>>,
    faults: Mutex<VecDeque<MailFault>>,
}

impl Memory {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            sent: Mutex::new(Vec::new()),
            faults: Mutex::new(VecDeque::new()),
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn fail_next(&self, fault: MailFault) {
        self.faults
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(fault);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn sent(&self) -> Vec<SentMail> {
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn clear(&self) {
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub(crate) fn deliver(&self, message: &OutgoingMessage) -> Result<Delivered, Refusal> {
        let fault = self
            .faults
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        let keep = || {
            self.sent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(SentMail {
                    transport: self.name.clone(),
                    message: message.clone(),
                    sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
                });
        };
        let error = |text: &str| format!("{text} (memory transport `{}`)", self.name);
        match fault {
            None => {
                keep();
                Ok(Delivered {
                    provider_id: Some(format!("memory-{}", message.mail_id)),
                    refused: Vec::new(),
                })
            }
            Some(MailFault::Down) => Err(Refusal::not_taken(error("down"), true)),
            Some(MailFault::NotTaken) => Err(Refusal::not_taken(error("not taken"), false)),
            Some(MailFault::Throttled(wait)) => Err(Refusal::Throttled {
                error: error("throttled"),
                retry_after: Some(wait),
                quota: false,
            }),
            Some(MailFault::Deferred) => Err(Refusal::Deferred {
                error: error("deferred"),
            }),
            Some(MailFault::Uncertain) => {
                keep();
                Err(Refusal::Uncertain {
                    error: error("no answer after the end of data"),
                })
            }
            Some(MailFault::RefusedRecipients) => Err(Refusal::RecipientsRefused {
                error: error("every recipient refused: 550 5.1.1 user unknown"),
            }),
            Some(MailFault::RefusedMessage) => Err(Refusal::MessageRefused {
                error: error("554 5.7.1 message refused"),
                too_large: false,
            }),
            Some(MailFault::TooLarge) => Err(Refusal::MessageRefused {
                error: error("552 5.3.4 message too large"),
                too_large: true,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_links() {
        let html = r#"<a href="https://app.example.com/orders/1?a=1&amp;b=2">See</a>"#;
        let found: Vec<String> = links(html, "href=\"").collect();
        assert_eq!(found, ["https://app.example.com/orders/1?a=1&amp;b=2"]);
        let text = "See your order: https://app.example.com/orders/1 (now)";
        let found: Vec<String> = links(text, "").collect();
        assert_eq!(found, ["https://app.example.com/orders/1"]);
    }
}
