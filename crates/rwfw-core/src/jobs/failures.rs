//! What failed and what died, and how a job goes back to its queue: `state.jobs.failures(..)`,
//! `details` and `retry`. The panel (`panel.rs`) and the `jobs:retry` command use them, and so
//! does a page of the app's own.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, TransactionTrait};

use super::driver::{self, INFO_COLUMNS, dispatch, info_from};
use super::steps::{self, JobStep};
use super::{JobId, JobInfo, JobState, Jobs, QueueError};
use crate::sql::{get_time, sql};

/// Which jobs [`Jobs::failures`] gives: `Failures::dead().queue("mail").limit(20)`.
#[derive(Debug, Clone)]
#[must_use]
pub struct Failures {
    dead: bool,
    queue: Option<String>,
    name: Option<String>,
    limit: u32,
    offset: u32,
}

impl Failures {
    fn new(dead: bool) -> Self {
        Self {
            dead,
            queue: None,
            name: None,
            limit: 50,
            offset: 0,
        }
    }

    /// The jobs that died: nothing tries them again. The last to die first.
    pub fn dead() -> Self {
        Self::new(true)
    }

    /// The jobs that failed and wait for another attempt. The next to run first.
    pub fn retrying() -> Self {
        Self::new(false)
    }

    /// Only the ones of `queue`.
    pub fn queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    /// Only the jobs `name`.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// How many at most: 50 without it.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = limit;
        self
    }

    /// How many to skip, for the next page.
    pub fn offset(mut self, offset: u32) -> Self {
        self.offset = offset;
        self
    }
}

/// A job with what its page shows ([`Jobs::details`]).
#[derive(Debug, Clone)]
pub struct JobDetails {
    info: JobInfo,
    args: Option<serde_json::Value>,
    sensitive: bool,
    attempted_at: Option<DateTime<Utc>>,
    steps: Vec<JobStep>,
}

impl JobDetails {
    pub fn info(&self) -> &JobInfo {
        &self.info
    }
    /// The args it was enqueued with. `None` once they left the row, and always for a `sensitive`
    /// job.
    pub fn args(&self) -> Option<&serde_json::Value> {
        self.args.as_ref()
    }
    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }
    /// When its last attempt started.
    pub fn attempted_at(&self) -> Option<DateTime<Utc>> {
        self.attempted_at
    }
    /// The steps it recorded (`ctx.step`, `ctx.sleep_until`), in order, without their values: a
    /// retry goes on after them.
    pub fn steps(&self) -> &[JobStep] {
        &self.steps
    }
}

/// Why [`Jobs::retry`] did not put a job back. The text goes after the job's id: "job #7 is
/// running; ..".
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RetryError {
    #[error("does not exist")]
    NotFound,
    /// It waits, runs or completed.
    #[error("is {0}; only dead and cancelled jobs are retried")]
    NotOver(JobState),
    #[error("has its on_dead pending; retry it after the hook runs")]
    HookPending,
    /// The args of a `sensitive` job leave its row when it ends.
    #[error("is sensitive and its args are gone")]
    ArgsGone,
    #[error("has no args to run with")]
    NoArgs,
    /// Another job with the same key, and which, when it is still there.
    #[error("cannot be retried: {} with the same key is waiting or running", holder(.0))]
    KeyHeld(Option<JobId>),
    /// Someone else retried it, or the retention took it.
    #[error("changed meanwhile; look at it again")]
    Changed,
    #[error(transparent)]
    Queue(QueueError),
}

fn holder(id: &Option<JobId>) -> String {
    match id {
        Some(id) => format!("job #{id}"),
        None => "another job".to_string(),
    }
}

impl From<DbErr> for RetryError {
    fn from(error: DbErr) -> Self {
        RetryError::Queue(error.into())
    }
}

fn table(db: &impl ConnectionTrait) -> &'static str {
    match db.get_database_backend() {
        DatabaseBackend::Postgres => "public.rwfw_jobs",
        _ => "rwfw_jobs",
    }
}

impl Jobs {
    /// The jobs that died, or that failed and will run again, of every tenant. They carry the
    /// error, and not the args.
    pub async fn failures(&self, which: Failures) -> Result<Vec<JobInfo>, QueueError> {
        let db = self.db();
        let table = table(db);
        let mut query = sql!("SELECT {INFO_COLUMNS:raw} FROM {table:raw} WHERE");
        query.push(match which.dead {
            true => sql!(" state = 'dead'"),
            false => sql!(
                " state IN ('scheduled', 'available') AND attempt > 0 AND last_error IS NOT NULL"
            ),
        });
        if let Some(queue) = which.queue {
            query.push(sql!(" AND queue = {queue}"));
        }
        if let Some(name) = which.name {
            query.push(sql!(" AND name = {name}"));
        }
        query.push(match which.dead {
            true => sql!(" ORDER BY finished_at DESC, id DESC"),
            false => sql!(" ORDER BY run_at, id"),
        });
        let (limit, offset) = (i64::from(which.limit), i64::from(which.offset));
        query.push(sql!(" LIMIT {limit} OFFSET {offset}"));
        let rows = query.all(db).await?;
        Ok(rows.iter().map(info_from).collect::<Result<_, _>>()?)
    }

    /// The job `id`, of any tenant and in any state, with its args. `None` when there is none, or
    /// the retention took it.
    pub async fn details(&self, id: JobId) -> Result<Option<JobDetails>, QueueError> {
        let db = self.db();
        let (id, table) = (id.get(), table(db));
        let row = sql!(
            "SELECT {INFO_COLUMNS:raw}, args, sensitive, attempted_at, steps \
             FROM {table:raw} WHERE id = {id}"
        )
        .optional(db)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let sensitive = driver::get_bool(&row, "sensitive")?;
        let args = match sensitive {
            true => None,
            false => driver::get_json(&row, "args")?,
        };
        Ok(Some(JobDetails {
            info: info_from(&row)?,
            args,
            sensitive,
            attempted_at: get_time(&row, "attempted_at")?,
            steps: steps::told(driver::get_json(&row, "steps")?.as_ref()),
        }))
    }

    /// Put a dead or cancelled job back in its queue, now, with its attempts at 0: what `rwfw jobs
    /// retry <id>` does. Two at once put it back once: the second gets
    /// [`Changed`](RetryError::Changed) or [`NotOver`](RetryError::NotOver).
    pub async fn retry(&self, id: JobId) -> Result<(), RetryError> {
        let queue = self.retry_quietly(id, false).await?;
        self.wake(self.db(), [queue.as_str()])
            .await
            .map_err(RetryError::Queue)
    }

    /// [`retry`](Self::retry) without waking the workers of its queue, which it gives.
    pub(crate) async fn retry_quietly(
        &self,
        id: JobId,
        no_expire: bool,
    ) -> Result<String, RetryError> {
        let (db, id) = (self.db(), id.get());
        let target = dispatch!(db, retry_target(db, id))?.ok_or(RetryError::NotFound)?;
        match JobState::parse(&target.state) {
            Some(JobState::Dead | JobState::Cancelled) => {}
            Some(state) => return Err(RetryError::NotOver(state)),
            None => {
                let error = DbErr::Custom(format!("rwfw_jobs.state `{}`", target.state));
                return Err(error.into());
            }
        }
        if target.hook_pending {
            return Err(RetryError::HookPending);
        }
        if !target.has_args {
            return Err(match target.sensitive {
                true => RetryError::ArgsGone,
                false => RetryError::NoArgs,
            });
        }
        let now = self.now();
        // A mail's row goes back to `queued` with its job, in one transaction: a worker that
        // ran the job before would find the row final and send nothing.
        let mail = target.name.starts_with(super::registry::MAIL_PREFIX);
        let tx = db.begin().await?;
        super::group::count_before_retry(self, &tx, id).await?;
        let retried = dispatch!(&tx, retry(&tx, id, no_expire, now));
        if mail && matches!(retried, Ok(true)) {
            let at = self.clock().now();
            if let Some(row) = crate::mail::ledger::by_job(&tx, id).await? {
                crate::mail::ledger::requeue(&tx, row.id, at).await?;
            }
        }
        match retried {
            Ok(true) => {
                tx.commit().await?;
                Ok(target.queue)
            }
            Ok(false) => {
                tx.rollback().await?;
                Err(RetryError::Changed)
            }
            Err(error) => {
                tx.rollback().await?;
                if !driver::is_unique_violation(&error) {
                    return Err(error.into());
                }
                let holder = dispatch!(db, key_holder(db, id))?;
                Err(RetryError::KeyHeld(holder.map(JobId)))
            }
        }
    }
}
