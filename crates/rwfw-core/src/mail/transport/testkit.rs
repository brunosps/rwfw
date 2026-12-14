//! What the tests of the `smtp` and `ses` drivers share: a message, a gate that runs a probe
//! and the name of each class of the tables of `docs/specs/r22-email.md`, section 6.

use std::sync::Arc;
use std::time::SystemTime;

use super::{BoxFuture, Gate, OutgoingMessage, Refusal};
use crate::mail::{Address, Envelope, MailConfig, MailId, render};

/// A text message from `noreply@example.com` to `ana@example.com`.
pub(crate) fn message() -> OutgoingMessage {
    let from = Address::parse("noreply@example.com").expect("the sender");
    let to = Address::parse("ana@example.com").expect("the recipient");
    let id = MailId::new();
    let envelope = Envelope::to(to).subject("Your order shipped");
    render::finish(render::Draft {
        name: "orders.shipped",
        id,
        message_id: render::message_id(id, &from),
        from,
        reply_to: None,
        routed: envelope.route(&MailConfig::default()),
        subject: envelope.subject_line().to_string(),
        headers: Vec::new(),
        locale: None,
        html: None,
        text: Some("Your order is on its way.\n.\nA line with a dot above.\n".to_string()),
        attachments: Vec::new(),
        date: SystemTime::now(),
    })
    .expect("the message renders")
}

/// The same message with a body of `bytes` bytes, in lines of 78.
pub(crate) fn message_of(bytes: usize) -> OutgoingMessage {
    let mut message = message();
    let mut raw = b"Subject: big\r\n\r\n".to_vec();
    let line = [b'a'; 76];
    while raw.len() < bytes {
        raw.extend_from_slice(&line);
        raw.extend_from_slice(b"\r\n");
    }
    raw.truncate(bytes);
    message.raw = Arc::new(raw);
    message
}

/// A gate that answers what `probe` says when the driver opens it.
pub(crate) struct Probe<F>(pub(crate) F);

impl<F: Fn() -> bool + Send + Sync> Gate for Probe<F> {
    fn open(&self) -> BoxFuture<'_, bool> {
        let open = (self.0)();
        Box::pin(async move { open })
    }
}

/// The class of `refusal`, by the names of the spec's tables.
pub(crate) fn class(refusal: &Refusal) -> &'static str {
    match refusal {
        Refusal::NotTaken { alarm: true, .. } => "not taken (alarm)",
        Refusal::NotTaken { sick: true, .. } => "not taken (sick)",
        Refusal::NotTaken { .. } => "not taken",
        Refusal::Throttled { quota: true, .. } => "quota",
        Refusal::Throttled { .. } => "asked to wait",
        Refusal::Deferred { .. } => "deferred",
        Refusal::Uncertain { .. } => "uncertain",
        Refusal::RecipientsRefused { .. } => "recipient refused",
        Refusal::MessageRefused {
            too_large: true, ..
        } => "too large",
        Refusal::MessageRefused { .. } => "message refused",
        Refusal::Fenced => "fenced",
    }
}
