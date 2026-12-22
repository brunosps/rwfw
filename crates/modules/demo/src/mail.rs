//! `demo.export_ready`, the example of `docs/MAIL.md`: the mail of the notification of the same
//! name (`src/notifications.rs`) when `demo.export` ends, with an absolute link back to the page of
//! the export. `sensitive`, by default: it goes to a person's address.

use rwfw_core::mail::{
    Address, Envelope, MailContext, MailError, Mailable, Value, context, mailable,
};
use serde::{Deserialize, Serialize};

/// The export `export_id` of `rows` rows is ready.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReady {
    pub to: Address,
    pub export_id: i64,
    pub rows: u32,
}

#[mailable(name = "demo.export_ready")]
impl Mailable for ExportReady {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject(format!("Export #{} is ready", self.export_id))
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! { export_id => self.export_id, rows => self.rows })
    }

    fn preview() -> Self {
        ExportReady {
            to: Address::parse("ana@example.com").expect("a valid address"),
            export_id: 42,
            rows: 100,
        }
    }
}
