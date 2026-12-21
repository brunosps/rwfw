//! The demo's events (docs/EVENTS.md). `demo.export` ends with [`ExportFinished`], dispatched in
//! the job's transaction: a listener of the transaction marks the export finished, a queued one
//! sends the mail, and the export's page refreshes.

use rwfw_core::error::AppError;
use rwfw_core::events::{Event, EventContext};
use rwfw_core::jobs::{JobContext, JobError};
use rwfw_core::listener;
use rwfw_core::mail::Address;
use rwfw_core::sql::{Sql, sql};
use serde::{Deserialize, Serialize};

use crate::mail::ExportReady;

/// The export `id` of `rows` rows is built. It is the args of its queued listener's job, so it
/// only gains fields, each with `#[serde(default)]`.
#[derive(Debug, Event, Serialize, Deserialize)]
#[event(broadcast = "demo.exports.{id}", id = id)]
pub struct ExportFinished {
    pub id: i64,
    pub rows: u32,
    /// Who gets `demo.export_ready`.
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

/// After the commit, in the worker: the mail, enqueued in this job's transaction, so on Postgres
/// a retry does not enqueue it twice. `sensitive`: the address leaves the job's row once it is
/// done.
#[listener(queued, name = "demo.export_ready_mail", sensitive)]
async fn export_ready_mail(event: ExportFinished, ctx: JobContext) -> Result<(), JobError> {
    let Some(to) = event.notify else {
        return Ok(());
    };
    let ready = ExportReady {
        to,
        export_id: event.id,
        rows: event.rows,
    };
    ctx.state().mail.send_in(ctx.db(), ready).await?;
    Ok(())
}
