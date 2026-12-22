//! The demo's events (docs/EVENTS.md). `demo.export` ends with [`ExportFinished`], dispatched in
//! the job's transaction: its listeners, in that transaction, mark the export finished and send
//! the notification `demo.export_ready` (docs/NOTIFICATIONS.md), and the export's page refreshes.

use rwfw_core::error::AppError;
use rwfw_core::events::{Event, EventContext};
use rwfw_core::listener;
use rwfw_core::mail::Address;
use rwfw_core::notifications::Recipient;
use rwfw_core::sql::{Sql, sql};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::notifications::ExportReadyNotice;

/// The export `id` of `rows` rows is built. It is the args of its queued listener's job, so it
/// only gains fields, each with `#[serde(default)]`.
#[derive(Debug, Event, Serialize, Deserialize)]
#[event(broadcast = "demo.exports.{id}", id = id)]
pub struct ExportFinished {
    pub id: i64,
    pub rows: u32,
    /// The user who asked for it: `demo.export_ready` in the bell and by mail.
    #[serde(default)]
    pub user: Option<Uuid>,
    /// An address without an account: `demo.export_ready` by mail alone.
    #[serde(default)]
    pub notify: Option<Address>,
}

/// In the job's transaction: the export is finished when its job is, or not at all.
#[listener(name = "demo.mark_finished")]
async fn mark_finished(event: &ExportFinished, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let id = event.id;
    let now = Sql::now();
    sql!("UPDATE demo_exports SET finished_at = {now} WHERE id = {id}")
        .execute(ctx.db())
        .await?;
    Ok(())
}

/// In the job's transaction too: the bell's row and the mail's job go with the export, or not at
/// all, so on Postgres a retry does not send it twice.
#[listener(name = "demo.export_ready")]
async fn export_ready(event: &ExportFinished, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let mut to = Vec::new();
    if let Some(user) = event.user {
        to.push(Recipient::user(user));
    }
    if let Some(address) = &event.notify {
        to.push(Recipient::email(address.clone()));
    }
    let ready = ExportReadyNotice {
        export_id: event.id,
        rows: event.rows,
    };
    ctx.state().notify.send_in(ctx.db(), to, ready).await?;
    Ok(())
}
