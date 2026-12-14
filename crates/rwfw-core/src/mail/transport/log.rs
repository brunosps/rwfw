//! `driver: log`: writes the mail to the log instead of sending it. The addresses, the subject
//! and the text only reach the log in the declared development.

use super::{Delivered, OutgoingMessage};

pub(crate) const TARGET: &str = "rwfw::mail";

pub(crate) struct Log {
    name: String,
    /// The environment was declared `development`: the log may show who and what.
    verbose: bool,
}

impl Log {
    pub(crate) fn new(name: &str, declared_development: bool) -> Self {
        Self {
            name: name.to_string(),
            verbose: declared_development,
        }
    }

    pub(crate) fn deliver(&self, message: &OutgoingMessage) -> Delivered {
        tracing::info!(
            target: TARGET,
            mail = message.mailable,
            mail_id = %message.mail_id,
            transport = %self.name,
            recipients = message.recipients.len(),
            "mail written to the log, not sent"
        );
        if self.verbose {
            let rendered = &message.rendered;
            tracing::debug!(
                target: TARGET,
                mail_id = %message.mail_id,
                "to: {}\nsubject: {}\n\n{}",
                message.recipients.join(", "),
                rendered.subject,
                rendered.text
            );
        }
        Delivered {
            provider_id: None,
            refused: Vec::new(),
        }
    }
}
