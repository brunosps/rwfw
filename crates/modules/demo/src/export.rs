//! `demo.export`, the example of `docs/JOBS.md`: a job that builds an export in steps and
//! publishes its progress on the bus, so a page can follow it. `POST /demo/export` enqueues
//! one in the request's transaction and answers with its id. With `notify`, the end sends the
//! mail `demo.export_ready` (`docs/MAIL.md`) in the job's transaction.

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use rwfw_core::app::AppState;
use rwfw_core::bus::Message;
use rwfw_core::error::AppError;
use rwfw_core::jobs::{Job, JobContext, JobError, job};
use rwfw_core::mail::Address;
use rwfw_core::scope::ScopedDb;
use serde::{Deserialize, Serialize};

use crate::mail::ExportReady;

/// The bus channel of the progress: each message's id is `<job id>-<percent>`.
pub const PROGRESS: &str = "demo.export";

/// Build an export of `rows` rows, a millisecond a row (up to 40,000), in four steps.
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportDemo {
    pub rows: u32,
    /// Who gets `demo.export_ready` at the end.
    #[serde(default)]
    pub notify: Option<Address>,
}

#[job(name = "demo.export", timeout = "1m", attempts = 3)]
impl Job for ExportDemo {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let id = ctx.id().get();
        let step = Duration::from_millis(u64::from(self.rows.min(40_000)) / 4);
        for quarter in 1..=4u32 {
            tokio::select! {
                _ = tokio::time::sleep(step) => {}
                // The shutdown or a jobs:cancel: stop now; the queue runs it again.
                _ = ctx.cancelled() => return Err(JobError::msg("stopped halfway")),
            }
            ctx.state()
                .bus
                .publish(Message::new(PROGRESS, format!("{id}-{}", quarter * 25)))
                .await?;
        }
        if let Some(to) = self.notify {
            let ready = ExportReady {
                to,
                export_id: id,
                rows: self.rows,
            };
            ctx.state().mail.send_in(ctx.db(), ready).await?;
        }
        Ok(())
    }
}

/// `POST /demo/export`: enqueue an export; it goes in when the request's transaction commits.
pub async fn start(
    State(state): State<AppState>,
    db: ScopedDb,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    let export = ExportDemo {
        rows: 100,
        notify: None,
    };
    let enqueued = state.jobs.enqueue_in(&db, export).await?;
    let id = enqueued.id().map(|id| id.get());
    Ok((StatusCode::ACCEPTED, Json(serde_json::json!({ "id": id }))))
}
