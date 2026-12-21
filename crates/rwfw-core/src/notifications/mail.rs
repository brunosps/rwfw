//! The mail of a notification: [`MailOut`], what `to_mail` gives, and [`MailTo`], where it
//! goes.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::mail::Address;

/// Where the mail of a notification goes: found by the worker.
#[derive(Debug, Clone)]
pub struct MailTo {
    pub(crate) address: Address,
    pub(crate) user: Option<Uuid>,
    pub(crate) locale: Option<String>,
}

impl MailTo {
    /// The address, with the user's name when it has one.
    pub fn address(&self) -> &Address {
        &self.address
    }

    /// The name of the address, when it has one.
    pub fn name(&self) -> Option<&str> {
        self.address.name()
    }

    /// The user, when the recipient is one.
    pub fn user_id(&self) -> Option<Uuid> {
        self.user
    }

    /// The language the sender gave the recipient.
    pub fn locale(&self) -> Option<&str> {
        self.locale.as_deref()
    }
}

/// The mail of a notification.
pub struct MailOut {
    pub(crate) kind: MailKind,
}

pub(crate) enum MailKind {
    Message(MailMessage),
}

impl MailOut {
    /// The framework's plain mail (`rwfw.notification`): a subject, lines and a button.
    pub fn message(message: MailMessage) -> Self {
        Self {
            kind: MailKind::Message(message),
        }
    }
}

/// The framework's plain mail: subject, greeting, lines, one button and a closing. The
/// templates `rwfw/mail/notification.{html,txt}.j2` render it; the app may override them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailMessage {
    pub(crate) subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) greeting: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) action: Option<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) closing: Option<String>,
}

impl MailMessage {
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            ..Self::default()
        }
    }

    /// The first line, "Hello Ana,".
    pub fn greeting(mut self, greeting: impl Into<String>) -> Self {
        self.greeting = Some(greeting.into());
        self
    }

    /// A paragraph.
    pub fn line(mut self, line: impl Into<String>) -> Self {
        self.lines.push(line.into());
        self
    }

    /// The button: a path of the app, which the framework makes absolute with `app.url`.
    pub fn action(mut self, label: impl Into<String>, path: impl Into<String>) -> Self {
        self.action = Some((label.into(), path.into()));
        self
    }

    /// The last line, "Thanks, the team".
    pub fn closing(mut self, closing: impl Into<String>) -> Self {
        self.closing = Some(closing.into());
        self
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }
}
