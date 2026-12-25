//! `demo.export`, the example of `docs/JOBS.md` and `docs/STREAMS.md`: a job that builds an export
//! in steps. `POST /demo/export` enqueues one and writes its row in the request's transaction, and
//! goes to `GET /demo/exports/{id}`, a live page: each step writes its percent and then publishes
//! on `demo.exports.{id}`, and the page refreshes: a hint, not a fact. The end is a fact, the event
//! `ExportFinished` (`src/events.rs`, docs/EVENTS.md), dispatched in the job's transaction: it marks
//! the export finished, sends the notification `demo.export_ready` (docs/NOTIFICATIONS.md) to the
//! user who asked and to `notify`, and refreshes the page.

use std::time::Duration;

use axum::Extension;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::bus::Message;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::jobs::{Job, JobContext, JobError, JobId, JobState, job};
use rwfw_core::mail::Address;
use rwfw_core::scope::ScopedDb;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::storage::{Put, Serve};
use rwfw_core::view::View;
use rwfw_macros::route;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::events::ExportFinished;

/// Build an export of `rows` rows, a millisecond a row (up to 40,000), in four steps.
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportDemo {
    pub rows: u32,
    /// The user who asked: `demo.export_ready` in the bell and by mail, at the end.
    #[serde(default)]
    pub user: Option<Uuid>,
    /// An address without an account: `demo.export_ready` by mail alone.
    #[serde(default)]
    pub notify: Option<Address>,
    /// The language of who asked, for what the end tells them; `app.locale` without one.
    #[serde(default)]
    pub locale: Option<String>,
}

#[job(name = "demo.export", timeout = "1m", attempts = 3)]
impl Job for ExportDemo {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let id = ctx.id().get();
        let channel = rwfw_core::channel!("demo.exports.{id}", id)?;
        let step = Duration::from_millis(u64::from(self.rows.min(40_000)) / 4);
        for quarter in 1..=4i32 {
            tokio::select! {
                _ = tokio::time::sleep(step) => {}
                // The shutdown or a jobs:cancel: stop now; the queue runs it again.
                _ = ctx.cancelled() => return Err(JobError::msg("stopped halfway")),
            }
            // Write, then publish: the page's GET, on the refresh, reads the new percent. The
            // write goes through `state.db`, which commits at once, so it is there before the
            // message.
            let percent = quarter * 25;
            let now = Sql::now();
            sql!("UPDATE demo_exports SET percent = {percent}, updated_at = {now} WHERE id = {id}")
                .execute(&ctx.state().db)
                .await?;
            ctx.state()
                .bus
                .publish(Message::new(channel.clone(), percent))
                .await?;
        }
        // The CSV, when there is a storage: put before the first statement on `ctx.db()` (on
        // Postgres its transaction opens there), claimed and referenced in that transaction.
        if ctx.state().storage.is_configured() {
            let mut csv = String::from("row,name,value\n");
            for row in 1..=self.rows {
                csv.push_str(&format!("{row},item-{row},{}\n", u64::from(row) * 7 % 1000));
            }
            let pending = ctx
                .state()
                .storage
                .put(Put::new("exports", csv.into_bytes()).content_type("text/csv"))
                .await?;
            let stored = pending.claim_in(ctx.db()).await?;
            let locator = stored.locator();
            sql!("UPDATE demo_exports SET file = {locator} WHERE id = {id}")
                .execute(ctx.db())
                .await?;
        }
        // In the job's transaction on Postgres: `finished_at`, the mail's job and the message go
        // with the job's completion, or not at all, and the page then reads "done". On SQLite
        // the dispatch commits its own transaction.
        let finished = ExportFinished {
            id,
            rows: self.rows,
            user: self.user,
            notify: self.notify,
        };
        // A job has no request: it speaks the language of who asked, and so do the notification
        // its listener sends and the mail of that one.
        let locale = match &self.locale {
            Some(tag) => ctx.state().locale_for(tag),
            None => ctx.state().default_locale(),
        };
        locale
            .scope(ctx.state().dispatch(ctx.db(), finished))
            .await?;
        Ok(())
    }
}

/// `POST /demo/export`: enqueue an export and write its row, both in the request's transaction,
/// and go to its page. The user of the session, if any, is told at the end.
pub async fn start(
    State(state): State<AppState>,
    db: ScopedDb,
    locale: Locale,
    user: Option<Extension<CurrentUser>>,
) -> Result<Redirect, AppError> {
    let rows: u32 = 100;
    let export = ExportDemo {
        rows,
        user: user.map(|Extension(user)| user.id),
        notify: None,
        locale: Some(locale.tag().to_string()),
    };
    let enqueued = state.jobs.enqueue_in(&db, export).await?;
    let id = enqueued
        .id()
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("the export was not enqueued")))?
        .get();
    let now = Sql::now();
    sql!(
        "INSERT INTO demo_exports (id, row_count, percent, updated_at) \
         VALUES ({id}, {rows}, 0, {now})"
    )
    .execute(&db)
    .await?;
    Ok(Redirect::to(&route!("/demo/exports/{id}", id = id)))
}

/// `GET /demo/exports/{id}`: the export's progress and its job's state, a live page on
/// `demo.exports.{id}`.
pub async fn show(
    State(state): State<AppState>,
    v: View,
    locale: Locale,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let Some(row) = sql!(
        "SELECT row_count, percent, file, CAST(updated_at AS TEXT) AS updated FROM demo_exports \
         WHERE id = {id}"
    )
    .optional(&state.db)
    .await?
    else {
        return Err(AppError::NotFound(format!("export {id}")));
    };
    let rows: i64 = row.try_get::<i32>("", "row_count")?.into();
    let percent: i64 = row.try_get::<i32>("", "percent")?.into();
    // The CSV the job wrote, if it did: a signed link named for the day of the last write.
    let file: Option<String> = row.try_get("", "file")?;
    let download = match file {
        Some(file) => {
            let updated: String = row.try_get("", "updated")?;
            let date = updated.chars().take(10).collect::<String>();
            Some(
                state
                    .storage
                    .url(&file, Serve::attachment(&format!("export-{date}.csv")))?,
            )
        }
        None => None,
    };
    let status = match state.jobs.status_in(&state.db, JobId(id)).await? {
        None => i18n::key!("demo.exports.status.gone"),
        Some(job) => match job.state() {
            JobState::Scheduled | JobState::Available => i18n::key!("demo.exports.status.queued"),
            JobState::Running => i18n::key!("demo.exports.status.running"),
            JobState::Completed => i18n::key!("demo.exports.status.done"),
            JobState::Dead => i18n::key!("demo.exports.status.dead"),
            JobState::Cancelled => i18n::key!("demo.exports.status.cancelled"),
            _ => i18n::key!("demo.exports.status.unknown"),
        },
    };
    Ok(v.render(
        "demo/exports/show",
        serde_json::json!({
            "export": { "id": id, "rows": rows, "percent": percent },
            "status": locale.t(status),
            "download": download,
        }),
    )
    .into_response())
}
