//! `demo.export_ready`, the example of `docs/NOTIFICATIONS.md`: the end of `demo.export` reaches
//! who asked for it, in the bell and by mail, and an address of the tests by mail alone. The mail
//! is the Mailable `demo.export_ready` (`src/mail.rs`), through `MailOut::mailable`.

use rwfw_core::i18n;
use rwfw_core::notification;
use rwfw_core::notifications::{DatabaseMessage, MailOut, MailTo, Notification, Recipient, Via};
use rwfw_macros::route;
use serde::{Deserialize, Serialize};

use crate::mail::ExportReady;

/// The export `export_id` of `rows` rows is ready. `sensitive`, by default: the job's args carry
/// the recipient, an address for one without an account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReadyNotice {
    pub export_id: i64,
    pub rows: u32,
}

#[notification(name = "demo.export_ready")]
impl Notification for ExportReadyNotice {
    /// The bell for a user (an address has none), and the mail for both.
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        // The core calls this in the recipient's language (docs/NOTIFICATIONS.md).
        let locale = i18n::current().expect("a notification has a language");
        let (id, rows) = (self.export_id, self.rows);
        DatabaseMessage::new(locale.t_with(i18n::key!("demo.bell.export_ready"), &[("id", &id)]))
            .body(locale.t_with(i18n::key!("demo.bell.export_rows"), &[("rows", &rows)]))
            .url(route!("/demo/exports/{id}", id = self.export_id))
    }

    fn to_mail(&self, to: &MailTo) -> MailOut {
        MailOut::mailable(ExportReady {
            to: to.address().clone(),
            export_id: self.export_id,
            rows: self.rows,
        })
    }
}
