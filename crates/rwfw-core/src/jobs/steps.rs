//! The steps of a job (R29): `ctx.step(name, work)` runs the work once and records what it gave,
//! and `ctx.sleep_until(name, at)` gives the slot back until a time. The guide is `docs/JOBS.md`,
//! "Steps".
//!
//! What was recorded is the `steps` column of the job's row, a JSON list in the order it happened.
//! The row's fence guards each record, which goes in the transaction of `ctx.db()` as its last
//! statement: what the step wrote and the record commit together, or neither does.
//!
//! The first thing that ends an attempt from inside (a sleep, a refusal, a request to stop, a lost
//! lease, a step left halfway) is kept here as a [`Mark`], and the runner goes by it whatever `run`
//! returns: an error the job's code swallowed never completes a job that did not do its steps.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseTransaction, DbErr};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::context::{CancelReason, JobContext};
use super::driver::{self, Fence, Owned, dispatch};
use super::{Dedupe, ErrorKind, JobError, JobOptions, TARGET, UniqueMode, human};

/// The longest name of a step: a job's.
const MAX_NAME: usize = 100;

/// One entry of the `steps` column.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    name: String,
    at: DateTime<Utc>,
    /// A sleep: when it ends. A step has a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    value: Value,
}

/// A step a job recorded, as its page and `rwfw jobs show` tell it: never its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStep {
    name: String,
    at: DateTime<Utc>,
    until: Option<DateTime<Utc>>,
}

impl JobStep {
    pub fn name(&self) -> &str {
        &self.name
    }
    /// When it was recorded.
    pub fn at(&self) -> DateTime<Utc> {
        self.at
    }
    /// Of a `ctx.sleep_until`, the time it waits for.
    pub fn until(&self) -> Option<DateTime<Utc>> {
        self.until
    }
}

/// The steps of the `steps` column, without their values.
pub(crate) fn told(column: Option<&Value>) -> Vec<JobStep> {
    let entries: Vec<Entry> = column
        .and_then(|column| Vec::deserialize(column).ok())
        .unwrap_or_default();
    entries
        .into_iter()
        .map(|entry| JobStep {
            name: entry.name,
            at: entry.at,
            until: entry.until,
        })
        .collect()
}

/// How an attempt ends, decided inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mark {
    /// Back at that time, and nothing failed.
    Sleep(DateTime<Utc>),
    /// Dead now: a mistake of the code, which another attempt would repeat.
    Refused(String),
    /// It was asked to stop before it began a step: the runner knows the reason.
    Stopped,
    /// Another attempt owns the row.
    Lost,
    /// A failure as any other, which the code cannot take back: the state of a step is not known.
    Failed(String),
}

impl Mark {
    /// What `step` and `sleep_until` return with it.
    fn error(&self) -> JobError {
        match self {
            Mark::Sleep(until) => JobError {
                kind: ErrorKind::Wait {
                    until: *until,
                    what: None,
                    reason: None,
                },
            },
            Mark::Refused(why) => JobError::fatal(anyhow::Error::msg(why.clone())),
            Mark::Stopped => JobError::msg("the job was asked to stop"),
            Mark::Lost => JobError::msg("another attempt owns this job now"),
            Mark::Failed(why) => JobError::msg(why.clone()),
        }
    }
}

/// The steps of one attempt.
pub(crate) struct Steps {
    /// Why this job takes no steps, if it does not.
    refusal: Option<String>,
    /// `jobs.max_args_bytes`: the most the column holds.
    limit: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    done: Vec<Entry>,
    /// The names this attempt went through already.
    passed: HashSet<String>,
    /// The step that runs now.
    running: Option<String>,
    mark: Option<Mark>,
    /// This attempt recorded something: the counts of the row started again.
    progressed: bool,
    /// A record went out and its answer did not come yet, or never came.
    unsure: bool,
    /// The attempt is over: a step of a task left behind does not begin.
    over: bool,
}

/// What a name means now.
enum Entered {
    Done(Entry),
    New,
}

impl Steps {
    /// The steps of an attempt, with what the row brought. `hook`: the attempt runs an `on_dead`.
    pub(crate) fn new(
        column: Option<&Value>,
        options: &JobOptions,
        hook: bool,
        limit: usize,
    ) -> Self {
        let mut refusal = if hook {
            Some(
                "on_dead takes no steps: it runs as a job of its own, without the dead job's"
                    .into(),
            )
        } else {
            match options.dedupe {
                Dedupe::None | Dedupe::Unique(UniqueMode::Active) => None,
                Dedupe::Unique(UniqueMode::Pending) => Some("unique = \"pending\""),
                Dedupe::Debounce { .. } => Some("debounce"),
                Dedupe::Throttle { .. } => Some("throttle"),
            }
            .map(|rule| {
                format!(
                    "a job with {rule} takes no steps: a newer job of its key would change its args \
                     or cancel it halfway; use unique = \"active\" or no rule"
                )
            })
        };
        let done = match column.map(Vec::deserialize).transpose() {
            Ok(done) => done.unwrap_or_default(),
            Err(_) => {
                refusal = refusal.or(Some(
                    "the steps column of this job does not read: it is not what this rwfw writes"
                        .into(),
                ));
                Vec::new()
            }
        };
        Self {
            refusal,
            limit,
            state: Mutex::new(State {
                done,
                ..State::default()
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// End the attempt with `mark`, unless something already did: the error to return.
    fn end(&self, mark: Mark) -> JobError {
        let mut state = self.lock();
        state.running = None;
        state.mark.get_or_insert(mark).error()
    }

    /// Go into the step or the sleep `name`: what it recorded before, or that it is new and runs
    /// now.
    fn enter(&self, name: &str, stopping: bool) -> Result<Entered, JobError> {
        let mut state = self.lock();
        if let Some(mark) = &state.mark {
            return Err(mark.error());
        }
        if state.over {
            return Err(JobError::msg(format!(
                "step `{name}` began after the job's run returned: await every step"
            )));
        }
        let refused = |state: &mut State, why: String| {
            let mark = Mark::Refused(why);
            let error = mark.error();
            state.mark = Some(mark);
            Err(error)
        };
        if let Some(why) = &self.refusal {
            return refused(&mut state, why.clone());
        }
        if !is_name(name) {
            return refused(
                &mut state,
                format!(
                    "`{name}` is not a step's name: use a-z, 0-9, `_`, `.`, `:` and `-`, 1 to \
                     {MAX_NAME} bytes"
                ),
            );
        }
        if let Some(running) = state.running.take() {
            return refused(
                &mut state,
                format!(
                    "step `{name}` began while step `{running}` runs: steps go one after the other; \
                     a batch runs jobs in parallel"
                ),
            );
        }
        if state.passed.contains(name) {
            return refused(
                &mut state,
                format!(
                    "two steps are named `{name}`: in a loop, put the item in the name \
                     (\"{name}:7\")"
                ),
            );
        }
        if let Some(entry) = state.done.iter().find(|entry| entry.name == name) {
            let entry = entry.clone();
            state.passed.insert(name.to_string());
            return Ok(Entered::Done(entry));
        }
        if stopping {
            state.mark = Some(Mark::Stopped);
            return Err(Mark::Stopped.error());
        }
        state.running = Some(name.to_string());
        Ok(Entered::New)
    }

    /// The step that runs now.
    pub(crate) fn running(&self) -> Option<String> {
        self.lock().running.clone()
    }

    /// Whether this attempt recorded something, so the row's counts started again.
    pub(crate) fn progressed(&self) -> bool {
        self.lock().progressed
    }

    /// Whether a record may be in the row without this attempt knowing: the connection fell, or the
    /// attempt ended, between the commit and its answer.
    pub(crate) fn unsure(&self) -> bool {
        self.lock().unsure
    }

    /// A record goes out. Gives back whether one before it was already without an answer.
    fn sent(&self) -> bool {
        std::mem::replace(&mut self.lock().unsure, true)
    }

    /// The database answered the record: it is there, or a refusal says that this one is not, and
    /// the doubt is the one of `before`. A server that goes down says neither.
    fn answered(&self, before: bool, error: Option<&DbErr>) {
        match error {
            None => self.lock().unsure = false,
            Some(error) if driver::sqlstate(error).is_some() && !may_pass(error) => {
                self.lock().unsure = before;
            }
            Some(_) => {}
        }
    }

    /// The column with `entry` at its end, or its size when that is over the limit.
    fn column_with(&self, entry: &Entry) -> Result<Value, usize> {
        let state = self.lock();
        let entries: Vec<&Entry> = state.done.iter().chain([entry]).collect();
        let column = serde_json::to_value(entries).map_err(|_| usize::MAX)?;
        let size = column.to_string().len();
        if size > self.limit {
            return Err(size);
        }
        Ok(column)
    }

    fn recorded(&self, entry: Entry) {
        let mut state = self.lock();
        state.running = None;
        state.progressed = true;
        state.passed.insert(entry.name.clone());
        state.done.push(entry);
    }

    /// The step failed, and nothing is left of it: its name may be used again.
    fn failed(&self) {
        self.lock().running = None;
    }

    /// The run is over: what decided its end, if anything did. A step still open was left halfway.
    pub(crate) fn finish(&self) -> Option<Mark> {
        let mut state = self.lock();
        state.over = true;
        if let Some(running) = state.running.take()
            && state.mark.is_none()
        {
            state.mark = Some(Mark::Failed(left(&running)));
        }
        state.mark.clone()
    }
}

fn left(name: &str) -> String {
    format!(
        "step `{name}` was left halfway: await it to its end, with no timeout, select! or spawn \
         around it"
    )
}

/// `[a-z0-9_.:-]`, 1 to 100 bytes: a job's name. It shows in the log, the CLI and the panel.
fn is_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b':' | b'-'))
}

/// Marks the attempt when a step's future is dropped before its end.
struct Halfway<'a> {
    ctx: &'a JobContext,
    name: &'a str,
    armed: bool,
}

impl Drop for Halfway<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.ctx.steps().end(Mark::Failed(left(self.name)));
        }
    }
}

/// Whether the same statement may go through a moment later: the connection, a lock, the server
/// going up or down. Not an error of the statement or of its data.
fn may_pass(error: &DbErr) -> bool {
    if driver::is_pool_closed(error) || driver::is_database_gone(error) {
        return false;
    }
    match driver::sqlstate(error) {
        // SQLite's codes are numbers: busy and locked, with their extended forms.
        Some(code) if code.len() != 5 => matches!(code.as_str(), "5" | "6" | "261" | "262" | "517"),
        Some(code) => {
            driver::is_lock_code(&code)
                || ["08", "53", "57"]
                    .iter()
                    .any(|class| code.starts_with(class))
        }
        None => matches!(
            error,
            DbErr::Conn(_) | DbErr::ConnectionAcquire(_) | DbErr::Exec(_) | DbErr::Query(_)
        ),
    }
}

impl JobContext {
    /// Run `work` once in the life of this job, and record what it gave: an attempt after that
    /// skips the work and returns the recorded value.
    ///
    /// ```ignore
    /// let site: String = ctx.step("provision", async {
    ///     let site = hosting.create(self.account, ctx.idempotency_key()).await?;
    ///     keep_site(ctx.db(), self.account, &site).await?;
    ///     Ok(site)
    /// }).await?;
    /// ```
    ///
    /// - On Postgres what the work wrote through [`db`](Self::db) commits with the record, so a
    ///   job enqueued in it goes in once. On SQLite each statement commits on its own.
    /// - A call to another system may happen twice, if the attempt stops between it and the record:
    ///   pass [`idempotency_key`](Self::idempotency_key), asked for **inside** the step.
    /// - An `Err` of the work leaves nothing of it, and returns as it is. Every recorded step makes
    ///   the attempt that runs the first one again, so `attempts` counts by step.
    /// - What `run` does outside a step happens again in every attempt.
    ///
    /// The name is `[a-z0-9_.:-]`, 1 to 100 bytes, once per attempt. The job dies when steps
    /// overlap, when a name repeats, on a dedupe rule other than `unique = "active"`, and when the
    /// record goes over `jobs.max_args_bytes`.
    pub async fn step<T, F>(&self, name: impl Into<String>, work: F) -> Result<T, JobError>
    where
        T: Serialize + DeserializeOwned + Send,
        F: Future<Output = Result<T, JobError>> + Send,
    {
        let name: String = name.into();
        match self.steps().enter(&name, self.is_cancelled())? {
            Entered::Done(entry) => return read(entry),
            Entered::New => {}
        }
        let mut halfway = Halfway {
            ctx: self,
            name: &name,
            armed: true,
        };
        let result = self.new_step(&name, work).await;
        halfway.armed = false;
        result
    }

    async fn new_step<T, F>(&self, name: &str, work: F) -> Result<T, JobError>
    where
        T: Serialize + DeserializeOwned + Send,
        F: Future<Output = Result<T, JobError>> + Send,
    {
        let steps = self.steps();
        self.keep_what_is_open().await?;
        self.db().step_begins();
        let worked = work.await;
        if self.db().step_ends() {
            self.undo().await;
            return Err(steps.end(Mark::Refused(format!(
                "step `{name}` called commit() or rollback() of ctx.db(): what it writes commits \
                 with its record"
            ))));
        }
        // A sleep or another step inside this one ended the attempt, whatever the work made of it.
        if let Err(error) = steps.still(name) {
            self.undo().await;
            return Err(error);
        }
        let value = match worked {
            Ok(value) => value,
            Err(error) => {
                self.undo().await;
                steps.failed();
                return Err(error);
            }
        };
        // What an attempt after this one gets, and so what this one gets.
        let read_back = serde_json::to_value(&value)
            .and_then(|json| Ok((serde_json::from_value::<T>(json.clone())?, json)));
        drop(value);
        let Ok((value, json)) = read_back else {
            self.undo().await;
            return Err(steps.end(Mark::Refused(format!(
                "what step `{name}` gave does not read back from JSON as the same type"
            ))));
        };
        self.record(Entry {
            name: name.to_string(),
            at: self.state().clock.now(),
            until: None,
            value: json,
        })
        .await?;
        Ok(value)
    }

    /// Give the slot back and go on at `at`, on any worker: the attempt ends here, and the next
    /// one starts `run` again and goes past this line. `at` in the past does not wait.
    ///
    /// ```ignore
    /// ctx.sleep_until("trial-end", self.ends_at).await?;
    /// ```
    ///
    /// - The first time given stays: `now + 3 days` does not move when `run` starts again.
    /// - A sleep spends no attempt and is not a failure. `expire_after` no longer holds.
    /// - With `unique = "active"` the job keeps its key while it sleeps.
    ///
    /// The name follows the rules of [`step`](Self::step), and both share the names.
    pub async fn sleep_until(
        &self,
        name: impl Into<String>,
        at: DateTime<Utc>,
    ) -> Result<(), JobError> {
        let name: String = name.into();
        let steps = self.steps();
        let until = match steps.enter(&name, self.is_cancelled())? {
            Entered::Done(entry) => entry.until.ok_or_else(|| unreadable(&name))?,
            Entered::New => {
                let mut halfway = Halfway {
                    ctx: self,
                    name: &name,
                    armed: true,
                };
                let recorded = self
                    .record(Entry {
                        name: name.clone(),
                        at: self.state().clock.now(),
                        until: Some(at),
                        value: Value::Null,
                    })
                    .await;
                halfway.armed = false;
                recorded?;
                at
            }
        };
        if until <= self.state().clock.now() {
            return Ok(());
        }
        Err(steps.end(Mark::Sleep(until)))
    }

    fn fence(&self) -> Fence<'_> {
        Fence {
            id: self.id().get(),
            runs: self.runs(),
            worker: Some(self.worker()),
        }
    }

    /// Commit what the job wrote outside a step, so that a step that fails takes back only its own.
    async fn keep_what_is_open(&self) -> Result<(), JobError> {
        let Some(tx) = self.open().await? else {
            return Ok(());
        };
        let steps = self.steps();
        let failed = |error: DbErr| {
            Mark::Failed(format!(
                "what the job wrote before the step did not commit: {error}"
            ))
        };
        match dispatch!(&tx, owned(&tx, &self.fence())) {
            Ok(Some(row)) if row.nested => Err(self.nested(tx).await),
            Ok(Some(row)) => {
                let committed = tx.commit().await;
                self.db().transaction_ended(committed.is_err());
                if let Err(error) = committed {
                    return Err(steps.end(failed(error)));
                }
                if row.cancel {
                    self.stop().fire(CancelReason::CancelRequested);
                    return Err(steps.end(Mark::Stopped));
                }
                Ok(())
            }
            Ok(None) => {
                self.shut(tx).await;
                Err(self.lost())
            }
            Err(error) => {
                self.shut(tx).await;
                Err(steps.end(failed(error)))
            }
        }
    }

    /// The transaction `ctx.db()` has open. Once the attempt ended (a step in a task of its own,
    /// which nobody waited for) what the step wrote is gone, and nothing records it.
    async fn open(&self) -> Result<Option<DatabaseTransaction>, JobError> {
        self.db().take_open().await.map_err(|_| {
            self.steps().end(Mark::Failed(
                "a step went on after the job's run returned: await every step".into(),
            ))
        })
    }

    /// Roll back what the step wrote.
    async fn undo(&self) {
        if let Ok(Some(tx)) = self.db().take_open().await {
            self.throw_away(tx).await;
        }
    }

    /// Roll `tx` back whole. With a savepoint of the job still open, `tx.rollback()` would only go
    /// back to it, and the job's own `commit` of the savepoint would then commit the rest. The
    /// `BEGIN` is for the drop, which rolls back once more.
    async fn throw_away(&self, tx: DatabaseTransaction) {
        let _ = tx.execute_unprepared("ROLLBACK; BEGIN").await;
        drop(tx);
        self.db().transaction_ended(true);
    }

    /// [`throw_away`](Self::throw_away), for an attempt that ends here: the connection stays in a
    /// transaction that already failed, so that what the job still says through a savepoint of its
    /// own is refused, and its commit is a rollback.
    async fn shut(&self, tx: DatabaseTransaction) {
        let _ = tx
            .execute_unprepared(
                "ROLLBACK; BEGIN; SELECT 'rwfw: the attempt of this job ended'::integer",
            )
            .await;
        drop(tx);
        self.db().transaction_ended(true);
    }

    /// The job holds a `ctx.db().begin()` open around the step: a commit here would only release
    /// the savepoint, and the step would look recorded without being it.
    async fn nested(&self, tx: DatabaseTransaction) -> JobError {
        self.shut(tx).await;
        self.steps().end(Mark::Refused(
            "a step or a sleep began with a ctx.db().begin() still open: commit it or drop it \
             first, or open it inside the step"
                .into(),
        ))
    }

    fn lost(&self) -> JobError {
        self.stop().fire(CancelReason::LeaseLost);
        self.steps().end(Mark::Lost)
    }

    /// Write `entry` in the row, in the transaction the step has open, or on its own.
    async fn record(&self, entry: Entry) -> Result<(), JobError> {
        let steps = self.steps();
        let name = entry.name.clone();
        let column = match steps.column_with(&entry) {
            Ok(column) => column,
            Err(size) => {
                self.undo().await;
                return Err(steps.end(Mark::Refused(format!(
                    "the steps of this job are {} KB with `{name}`; the limit is {} KB \
                     (jobs.max_args_bytes): keep the data in a table and give its id, and use a \
                     batch for a long list",
                    size.div_ceil(1024),
                    steps.limit / 1024
                ))));
            }
        };
        let row = match self.open().await? {
            Some(tx) => match dispatch!(&tx, keep_steps(&tx, &self.fence(), &column)) {
                Ok(Some(row)) if row.nested => return Err(self.nested(tx).await),
                Ok(Some(row)) => {
                    let before = steps.sent();
                    let committed = tx.commit().await;
                    steps.answered(before, committed.as_ref().err());
                    self.db().transaction_ended(committed.is_err());
                    if let Err(error) = committed {
                        // It may have committed: only the row tells, and the next attempt reads it.
                        return Err(steps.end(Mark::Failed(format!(
                            "step `{name}` ran, but its transaction did not commit: {error}"
                        ))));
                    }
                    row
                }
                Ok(None) => {
                    self.shut(tx).await;
                    return Err(self.lost());
                }
                Err(error) => {
                    self.shut(tx).await;
                    return Err(steps.end(not_recorded(&name, &error)));
                }
            },
            None => match self.record_alone(&name, &column).await {
                Ok(Some(row)) => row,
                Ok(None) => return Err(self.lost()),
                Err(error) => return Err(steps.end(not_recorded(&name, &error))),
            },
        };
        tracing::debug!(target: TARGET, step = %name, "step recorded");
        steps.recorded(entry);
        if row.cancel {
            // The next step does not begin; with none left, the job completes, as any other.
            self.stop().fire(CancelReason::CancelRequested);
        }
        Ok(())
    }

    /// The record of a step that wrote nothing through `ctx.db()`. What it did elsewhere is done,
    /// so a connection that fails is tried again until the attempt's timeout, not the step.
    async fn record_alone(&self, name: &str, column: &Value) -> Result<Option<Owned>, DbErr> {
        let control = self.control();
        let mut wait = Duration::from_secs(1);
        let mut busy = 0;
        loop {
            let before = self.steps().sent();
            let result = dispatch!(control, keep_steps(control, &self.fence(), column));
            self.steps().answered(before, result.as_ref().err());
            match result {
                // SQLite has one connection. Kept for this long it is most likely the job's own,
                // in a `begin()` around the step, and the whole app waits for it too.
                Err(error @ DbErr::ConnectionAcquire(_))
                    if control.get_database_backend() == DatabaseBackend::Sqlite && busy > 0 =>
                {
                    return Err(DbErr::Custom(format!(
                        "{error}: SQLite has one connection; is a ctx.db().begin() still open \
                         around the step?"
                    )));
                }
                Err(error) if may_pass(&error) => {
                    busy += i32::from(matches!(error, DbErr::ConnectionAcquire(_)));
                    tracing::warn!(
                        target: TARGET,
                        "step `{name}` is not recorded yet, trying again in {}: {error}",
                        human(wait)
                    );
                }
                result => return result,
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(30));
        }
    }
}

impl Steps {
    /// Whether `name` is still the step that runs: something inside it may have ended the attempt.
    fn still(&self, name: &str) -> Result<(), JobError> {
        let state = self.lock();
        match &state.mark {
            Some(mark) => Err(mark.error()),
            None => {
                debug_assert_eq!(state.running.as_deref(), Some(name));
                Ok(())
            }
        }
    }
}

fn not_recorded(name: &str, error: &DbErr) -> Mark {
    if driver::is_data_error(error) {
        // Another attempt would do the work again, for the same refusal.
        return Mark::Refused(format!(
            "the database does not keep what step `{name}` gave (a \\0 in a text?): {error}"
        ));
    }
    Mark::Failed(format!("step `{name}` ran, but was not recorded: {error}"))
}

/// The recorded value, as the type the code asks for now.
fn read<T: DeserializeOwned>(entry: Entry) -> Result<T, JobError> {
    if entry.until.is_some() {
        return Err(unreadable(&entry.name));
    }
    // serde quotes the value it could not read: only the name goes on.
    serde_json::from_value(entry.value).map_err(|_| unreadable(&entry.name))
}

fn unreadable(name: &str) -> JobError {
    JobError::msg(format!(
        "what step `{name}` recorded does not read as what the code asks for now; the step does not \
         run again"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{RuntimeErr, sqlx};

    fn steps(column: Option<Value>, options: JobOptions) -> Steps {
        Steps::new(column.as_ref(), &options, false, 1024)
    }

    fn entry(name: &str, value: Value) -> Entry {
        Entry {
            name: name.into(),
            at: DateTime::UNIX_EPOCH,
            until: None,
            value,
        }
    }

    fn why(steps: &Steps) -> String {
        match steps.finish() {
            Some(Mark::Refused(why) | Mark::Failed(why)) => why,
            other => panic!("{other:?}"),
        }
    }

    /// What a server answers, by its SQLSTATE.
    #[derive(Debug)]
    struct Answer(&'static str);

    impl std::fmt::Display for Answer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Answer {}

    impl sqlx::error::DatabaseError for Answer {
        fn message(&self) -> &str {
            self.0
        }

        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.0.into())
        }

        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    #[test]
    fn a_record_is_in_doubt_until_the_database_answers_it() {
        let coded = |code| {
            DbErr::Exec(RuntimeErr::SqlxError(sqlx::Error::Database(Box::new(
                Answer(code),
            ))))
        };
        let cut = DbErr::Conn(RuntimeErr::Internal("the connection fell".into()));
        let steps = steps(None, JobOptions::default());
        let send = |error: Option<&DbErr>| {
            let before = steps.sent();
            assert!(steps.unsure());
            steps.answered(before, error);
            steps.unsure()
        };
        assert!(!send(None));
        // `jsonb` refused the value: it is not there.
        assert!(!send(Some(&coded("22P05"))));
        // The server goes down (57P01) or comes up (57P03): the one before may be there.
        assert!(send(Some(&cut)));
        assert!(send(Some(&coded("57P03"))));
        assert!(send(Some(&coded("22P05"))));
        assert!(!send(None));
        assert!(send(Some(&coded("57P01"))));
    }

    #[test]
    fn a_name_is_a_jobs_name() {
        for name in ["a", "mail:7", "trial-end", "x_1.y", &"n".repeat(100)] {
            assert!(is_name(name), "{name}");
        }
        for name in [
            "",
            "Mail",
            "a b",
            "ana@example.com",
            "ação",
            &"n".repeat(101),
        ] {
            assert!(!is_name(name), "{name}");
        }
    }

    #[test]
    fn what_was_recorded_comes_back_in_order_and_without_its_value() {
        let steps = steps(None, JobOptions::default());
        assert!(matches!(steps.enter("one", false), Ok(Entered::New)));
        let first = entry("one", serde_json::json!({"secret": "s3cret"}));
        let column = steps.column_with(&first).unwrap();
        steps.recorded(first);
        assert!(steps.progressed());
        let told = told(Some(&column));
        assert_eq!(told.len(), 1);
        assert_eq!((told[0].name(), told[0].until()), ("one", None));
        assert!(!format!("{told:?}").contains("s3cret"));

        let again = Steps::new(Some(&column), &JobOptions::default(), false, 1024);
        let Ok(Entered::Done(entry)) = again.enter("one", false) else {
            panic!("it was recorded");
        };
        let error = read::<u32>(entry).unwrap_err().to_string();
        assert!(
            error.contains("`one`") && !error.contains("s3cret"),
            "{error}"
        );
        assert!(again.finish().is_none(), "the code may treat it");
    }

    #[test]
    fn the_first_end_stays() {
        let steps = steps(None, JobOptions::default());
        let until = DateTime::UNIX_EPOCH;
        assert!(steps.enter("nap", false).is_ok());
        steps.end(Mark::Sleep(until));
        assert!(steps.enter("Not A Name", false).is_err());
        steps.end(Mark::Lost);
        assert_eq!(steps.finish(), Some(Mark::Sleep(until)));
    }

    #[test]
    fn a_step_inside_another_a_name_twice_and_a_bad_name_are_refused() {
        let inside = steps(None, JobOptions::default());
        assert!(inside.enter("outer", false).is_ok());
        assert!(inside.enter("inner", false).is_err());
        assert!(why(&inside).contains("while step `outer` runs"));

        let twice = steps(None, JobOptions::default());
        assert!(twice.enter("one", false).is_ok());
        twice.recorded(entry("one", Value::Null));
        assert!(twice.enter("one", false).is_err());
        assert!(why(&twice).contains("two steps are named `one`"));

        let bad = steps(None, JobOptions::default());
        assert!(bad.enter("One", false).is_err());
        assert!(why(&bad).contains("not a step's name"));
    }

    #[test]
    fn a_step_that_failed_may_run_again_in_the_same_attempt() {
        let steps = steps(None, JobOptions::default());
        assert!(steps.enter("call", false).is_ok());
        steps.failed();
        assert!(matches!(steps.enter("call", false), Ok(Entered::New)));
        steps.recorded(entry("call", Value::Null));
        assert!(steps.finish().is_none());
    }

    #[test]
    fn a_step_left_halfway_ends_the_attempt_and_none_begins_after_it() {
        let steps = steps(None, JobOptions::default());
        assert!(steps.enter("slow", false).is_ok());
        assert!(why(&steps).contains("step `slow` was left halfway"));
        assert!(steps.enter("next", false).is_err());
    }

    #[test]
    fn a_job_asked_to_stop_goes_past_what_it_did_and_begins_nothing() {
        let done = serde_json::json!([{"name": "one", "at": "2026-12-31T00:00:00Z", "value": 7}]);
        let steps = steps(Some(done), JobOptions::default());
        assert!(matches!(steps.enter("one", true), Ok(Entered::Done(_))));
        assert!(steps.enter("two", true).is_err());
        assert_eq!(steps.finish(), Some(Mark::Stopped));
    }

    #[test]
    fn only_no_rule_and_active_take_steps() {
        let day = Duration::from_secs(86_400);
        let on = [
            JobOptions::default(),
            JobOptions::default().unique(UniqueMode::Active),
        ];
        for options in on {
            assert!(steps(None, options).enter("one", false).is_ok());
        }
        let off = [
            JobOptions::default().unique(UniqueMode::Pending),
            JobOptions::default().debounce(day, None),
            JobOptions::default().throttle(day, true),
        ];
        for options in off {
            let steps = steps(None, options);
            assert!(steps.enter("one", false).is_err());
            assert!(why(&steps).contains("takes no steps"));
        }
        let hook = Steps::new(None, &JobOptions::default(), true, 1024);
        assert!(hook.enter("one", false).is_err());
        assert!(why(&hook).contains("on_dead"));
    }

    #[test]
    fn the_whole_column_counts_for_the_limit() {
        let steps = steps(None, JobOptions::default());
        assert!(
            steps
                .column_with(&entry("big", "x".repeat(900).into()))
                .is_ok()
        );
        steps.recorded(entry("big", "x".repeat(900).into()));
        let size = steps
            .column_with(&entry("small", "x".repeat(100).into()))
            .unwrap_err();
        assert!(size > 1024, "{size}");
    }

    #[test]
    fn a_column_of_something_else_runs_no_step_again() {
        let steps = steps(Some(serde_json::json!({"one": 1})), JobOptions::default());
        assert!(steps.enter("one", false).is_err());
        assert!(why(&steps).contains("does not read"));
    }
}
