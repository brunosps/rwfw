//! E-mail: the [`Mailable`] a module declares with `#[mailable]`, sent through the queue by the
//! worker, over the transports of `mail.transports` with failover, and written down in the
//! ledger `rwfw_mails`. The guide is `docs/MAIL.md` (`rwfw docs mail`).

mod address;
pub(crate) mod admin;
pub(crate) mod boot;
pub(crate) mod classify;
pub(crate) mod config;
pub(crate) mod dev;
mod envelope;
mod hook;
pub(crate) mod job;
pub(crate) mod ledger;
mod mailable;
pub(crate) mod maintain;
pub(crate) mod preview;
pub(crate) mod render;
pub(crate) mod run;
pub(crate) mod scrub;
pub(crate) mod send;
pub(crate) mod transport;

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub use address::{Address, AddressError};
pub use config::{MailConfig, SesConfig, SmtpConfig, Tls, TransportConfig};
pub use envelope::Envelope;
pub use job::{MailJob, MailableRegistration};
pub use ledger::{MailRecord, MailState};
pub use mailable::{
    Attachment, FailReason, MailContext, MailError, MailFailure, MailOptions, Mailable,
    OnUncertain, template_of,
};
/// The template context's value and the macro that builds one, as the views use them: a
/// module's crate needs no `minijinja` of its own.
pub use minijinja::{Value, context};
pub use send::{Delivery, Mail, MailSendError};
pub use transport::memory::{MailFault, SentMail};
pub use transport::{Accepted, OutgoingMessage, Transport, TransportError};
/// The names of the Mailables that are on in the app of `config` (their `when`): what
/// `rwfw_tauri::desktop::attach_app` refuses.
#[doc(hidden)]
pub fn __registered_mailables(config: &crate::config::AppConfig) -> Vec<&'static str> {
    job::registered(config)
        .into_iter()
        .map(|registration| registration.name)
        .collect()
}

/// `#[mailable(name = "..")]` on `impl Mailable for T`: see [`Mailable`].
pub use rwfw_macros::mailable;

/// The id of one mail: the ledger row's id, in the job's args and in the `Message-ID`. A UUIDv7,
/// so ids sort by when the mail was sent.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MailId(uuid::Uuid);

impl MailId {
    /// A new id, with the time of the app's clock (`travel` in the tests moves it).
    pub(crate) fn new() -> Self {
        let now = crate::clock::now();
        let timestamp = uuid::Timestamp::from_unix(
            uuid::NoContext,
            now.timestamp().max(0) as u64,
            now.timestamp_subsec_nanos(),
        );
        Self(uuid::Uuid::new_v7(timestamp))
    }

    pub fn as_uuid(&self) -> uuid::Uuid {
        self.0
    }
}

impl fmt::Display for MailId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), f)
    }
}

impl fmt::Debug for MailId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MailId({self})")
    }
}

impl FromStr for MailId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        uuid::Uuid::parse_str(text).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mail_id_is_a_v7_uuid_that_round_trips() {
        let id = MailId::new();
        assert_eq!(id.as_uuid().get_version_num(), 7);
        let text = id.to_string();
        assert_eq!(text.parse::<MailId>().unwrap(), id);
        assert_eq!(serde_json::to_value(id).unwrap(), serde_json::json!(text));
    }
}
