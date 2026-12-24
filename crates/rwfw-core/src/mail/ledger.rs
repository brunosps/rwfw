//! The ledger `rwfw_mails`: one row per mail, written at the enqueue in the sender's
//! transaction, and moved by guarded transitions (`docs/specs/r22-email.md`, section 8).
//!
//! Every transition is an `UPDATE .. WHERE id = $1` with its guard: an update that matches no
//! row means another execution owns the mail. The times come from the app's clock, never the
//! database's, for the tests' `travel`.

use std::fmt;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, QueryResult};

use super::MailId;
use crate::jobs::driver::{get_json, get_time, get_time_required};
use crate::sql::{Sql, sql};

/// A mail's state in the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MailState {
    Queued,
    /// Past the point of no return: the mail may have left.
    Sending,
    Sent,
    Failed,
    /// It may have been sent, and was not sent again.
    Uncertain,
    Skipped,
    Cancelled,
}

impl MailState {
    pub fn as_str(&self) -> &'static str {
        match self {
            MailState::Queued => "queued",
            MailState::Sending => "sending",
            MailState::Sent => "sent",
            MailState::Failed => "failed",
            MailState::Uncertain => "uncertain",
            MailState::Skipped => "skipped",
            MailState::Cancelled => "cancelled",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "queued" => MailState::Queued,
            "sending" => MailState::Sending,
            "sent" => MailState::Sent,
            "failed" => MailState::Failed,
            "uncertain" => MailState::Uncertain,
            "skipped" => MailState::Skipped,
            "cancelled" => MailState::Cancelled,
            _ => return None,
        })
    }

    /// No transition leaves it but a retry.
    pub fn is_final(&self) -> bool {
        !matches!(self, MailState::Queued | MailState::Sending)
    }
}

impl fmt::Display for MailState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One row of `rwfw_mails`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct MailRecord {
    pub id: MailId,
    pub mailable: String,
    /// `""` without a tenant.
    pub tenant_id: String,
    pub job_id: Option<i64>,
    pub message_id: String,
    pub sender: String,
    /// `{"to": [..], "cc": [..], "bcc": [..]}`, as enqueued.
    pub recipients: serde_json::Value,
    /// The recipients the transport took, after the routing and the refusals.
    pub sent_to: Option<serde_json::Value>,
    /// The subject, or `<sensitive>`.
    pub subject: String,
    pub state: MailState,
    pub reason: Option<String>,
    pub run: Option<i32>,
    pub transport: Option<String>,
    pub uncertain_on: Option<String>,
    pub provider_id: Option<String>,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub sent_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

impl MailRecord {
    /// Whether `email` is among the recipients, To, Cc or Bcc.
    pub fn has_recipient(&self, email: &str) -> bool {
        ["to", "cc", "bcc"].iter().any(|kind| {
            self.recipients
                .get(kind)
                .and_then(|list| list.as_array())
                .is_some_and(|list| {
                    list.iter().any(|address| {
                        address
                            .get("email")
                            .and_then(|value| value.as_str())
                            .is_some_and(|value| value.eq_ignore_ascii_case(email))
                    })
                })
        })
    }
}

const COLUMNS: &str = "id, mailable, tenant_id, job_id, message_id, sender, recipients, sent_to, \
                       subject, state, reason, run, transport, uncertain_on, provider_id, \
                       attempts, last_error, created_at, sent_at, updated_at";

/// On Postgres the id and the JSON columns read as text.
const PG_COLUMNS: &str = "id::text AS id, mailable, tenant_id, job_id, message_id, sender, \
                          recipients, sent_to, subject, state, reason, run, transport, \
                          uncertain_on, provider_id, attempts, last_error, created_at, sent_at, \
                          updated_at";

fn table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_mails"),
        _ => sql!("public.rwfw_mails"),
    }
}

fn jobs_table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_jobs"),
        _ => sql!("public.rwfw_jobs"),
    }
}

/// The id as the column takes it: `uuid` on Postgres, its text on SQLite.
fn id_sql(backend: DatabaseBackend, id: MailId) -> Sql {
    let text = id.to_string();
    match backend {
        DatabaseBackend::Sqlite => sql!("{text}"),
        _ => sql!("{text}::uuid"),
    }
}

/// JSON as the column takes it: `jsonb` on Postgres, text on SQLite.
fn json_sql(backend: DatabaseBackend, value: &serde_json::Value) -> Sql {
    let text = value.to_string();
    match backend {
        DatabaseBackend::Sqlite => sql!("{text}"),
        _ => sql!("{text}::jsonb"),
    }
}

fn columns(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Sqlite => COLUMNS,
        _ => PG_COLUMNS,
    }
}

fn record(row: &QueryResult) -> Result<MailRecord, DbErr> {
    let id: String = row.try_get("", "id")?;
    let state: String = row.try_get("", "state")?;
    Ok(MailRecord {
        id: id
            .parse()
            .map_err(|error| DbErr::Custom(format!("rwfw_mails.id `{id}`: {error}")))?,
        mailable: row.try_get("", "mailable")?,
        tenant_id: row.try_get("", "tenant_id")?,
        job_id: row.try_get("", "job_id")?,
        message_id: row.try_get("", "message_id")?,
        sender: row.try_get("", "sender")?,
        recipients: get_json(row, "recipients")?.unwrap_or(serde_json::Value::Null),
        sent_to: get_json(row, "sent_to")?,
        subject: row.try_get("", "subject")?,
        state: MailState::parse(&state)
            .ok_or_else(|| DbErr::Custom(format!("rwfw_mails.state `{state}` is unknown")))?,
        reason: row.try_get("", "reason")?,
        run: row.try_get("", "run")?,
        transport: row.try_get("", "transport")?,
        uncertain_on: row.try_get("", "uncertain_on")?,
        provider_id: row.try_get("", "provider_id")?,
        attempts: row.try_get("", "attempts")?,
        last_error: row.try_get("", "last_error")?,
        created_at: get_time_required(row, "created_at")?,
        sent_at: get_time(row, "sent_at")?,
        updated_at: get_time_required(row, "updated_at")?,
    })
}

/// The row the enqueue writes.
pub(crate) struct NewRecord<'a> {
    pub(crate) id: MailId,
    pub(crate) mailable: &'a str,
    pub(crate) tenant: &'a str,
    pub(crate) job_id: Option<i64>,
    pub(crate) message_id: &'a str,
    pub(crate) sender: &'a str,
    pub(crate) recipients: serde_json::Value,
    pub(crate) subject: &'a str,
}

/// Write a new row as `queued`. A row with the id already there stays as it is: the worker's
/// creation of a row the SQLite enqueue did not finish.
pub(crate) async fn insert(
    db: &impl ConnectionTrait,
    new: &NewRecord<'_>,
    now: DateTime<Utc>,
) -> Result<(), DbErr> {
    let backend = db.get_database_backend();
    let table = table(backend);
    let id = id_sql(backend, new.id);
    let recipients = json_sql(backend, &new.recipients);
    let at = Sql::time(now);
    let (mailable, tenant, job_id, message_id, sender, subject) = (
        new.mailable,
        new.tenant,
        new.job_id,
        new.message_id,
        new.sender,
        new.subject,
    );
    sql!(
        "INSERT INTO {table} (id, mailable, tenant_id, job_id, message_id, sender, recipients,
                              subject, state, attempts, created_at, updated_at)
         VALUES ({id}, {mailable}, {tenant}, {job_id}, {message_id}, {sender}, {recipients},
                 {subject}, 'queued', 0, {at}, {at})
         ON CONFLICT (id) DO NOTHING"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn read(
    db: &impl ConnectionTrait,
    id: MailId,
) -> Result<Option<MailRecord>, DbErr> {
    let backend = db.get_database_backend();
    let table = table(backend);
    let columns = columns(backend);
    let id = id_sql(backend, id);
    sql!("SELECT {columns:raw} FROM {table} WHERE id = {id}")
        .optional(db)
        .await?
        .map(|row| record(&row))
        .transpose()
}

/// An update with its guard; `true` when it matched the row.
async fn update(
    db: &impl ConnectionTrait,
    set: Sql,
    id: MailId,
    guard: Sql,
) -> Result<bool, DbErr> {
    let backend = db.get_database_backend();
    let table = table(backend);
    let id = id_sql(backend, id);
    let changed = sql!("UPDATE {table} SET {set} WHERE id = {id} AND {guard}")
        .execute(db)
        .await?;
    Ok(changed > 0)
}

/// `queued` → `sending`, at the point of no return: this run owns the row.
pub(crate) async fn to_sending(
    db: &impl ConnectionTrait,
    id: MailId,
    run: i32,
    transport: &str,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    update(
        db,
        sql!(
            "state = 'sending', run = {run}, transport = {transport}, attempts = attempts + 1,
             updated_at = {at}"
        ),
        id,
        sql!("state = 'queued'"),
    )
    .await
}

/// A `sending` an earlier run left (`on_uncertain = "resend"`): back to `queued`, with its
/// transport as `uncertain_on`, so this attempt starts there.
pub(crate) async fn take_over(
    db: &impl ConnectionTrait,
    id: MailId,
    found_run: Option<i32>,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    let guard = match found_run {
        Some(run) => sql!("state = 'sending' AND run = {run}"),
        None => sql!("state = 'sending' AND run IS NULL"),
    };
    update(
        db,
        sql!(
            "state = 'queued', uncertain_on = COALESCE(transport, uncertain_on),
             updated_at = {at}"
        ),
        id,
        guard,
    )
    .await
}

/// → `sent`: the accept always wins, over any state that is not final, whatever the run.
pub(crate) async fn to_sent(
    db: &impl ConnectionTrait,
    id: MailId,
    transport: &str,
    provider_id: Option<&str>,
    sent_to: &serde_json::Value,
    last_error: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let backend = db.get_database_backend();
    let at = Sql::time(now);
    let sent_to = json_sql(backend, sent_to);
    update(
        db,
        sql!(
            "state = 'sent', transport = {transport}, provider_id = {provider_id},
             sent_to = {sent_to}, sent_at = {at}, updated_at = {at}, reason = NULL,
             uncertain_on = NULL, last_error = COALESCE({last_error}, last_error)"
        ),
        id,
        sql!("state IN ('queued', 'sending')"),
    )
    .await
}

/// `sending` of this run → `queued`: the transport did not take the mail after the point, or
/// it may have (`uncertain_on`, with `on_uncertain = "resend"`).
pub(crate) async fn sending_back(
    db: &impl ConnectionTrait,
    id: MailId,
    run: i32,
    uncertain_on: Option<&str>,
    last_error: &str,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    update(
        db,
        sql!(
            "state = 'queued', uncertain_on = COALESCE({uncertain_on}, uncertain_on),
             last_error = {last_error}, updated_at = {at}"
        ),
        id,
        sql!("state = 'sending' AND run = {run}"),
    )
    .await
}

/// `sending` of this run → `uncertain` (`on_uncertain = "skip"`).
pub(crate) async fn sending_uncertain(
    db: &impl ConnectionTrait,
    id: MailId,
    run: i32,
    last_error: &str,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    update(
        db,
        sql!(
            "state = 'uncertain', reason = 'uncertain', last_error = {last_error},
             updated_at = {at}"
        ),
        id,
        sql!("state = 'sending' AND run = {run}"),
    )
    .await
}

/// A `queued` row keeps the error of an attempt that failed before the point of no return.
pub(crate) async fn note_error(
    db: &impl ConnectionTrait,
    id: MailId,
    transport: Option<&str>,
    last_error: &str,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    update(
        db,
        sql!(
            "last_error = {last_error}, transport = COALESCE({transport}, transport),
             updated_at = {at}"
        ),
        id,
        sql!("state = 'queued'"),
    )
    .await
}

/// `queued` → `skipped`: `MailError::skip`, or no recipient left after `allow_domains`.
pub(crate) async fn to_skipped(
    db: &impl ConnectionTrait,
    id: MailId,
    why: &str,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    update(
        db,
        sql!("state = 'skipped', reason = 'skip', last_error = {why}, updated_at = {at}"),
        id,
        sql!("state = 'queued'"),
    )
    .await
}

/// A `queued` row gets the subject a template rendered, over the envelope's the enqueue kept.
pub(crate) async fn set_subject(
    db: &impl ConnectionTrait,
    id: MailId,
    subject: &str,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    update(
        db,
        sql!("subject = {subject}, updated_at = {at}"),
        id,
        sql!("state = 'queued'"),
    )
    .await
}

/// A `queued` row gets the reason of the death the run is about to return (`rejected`,
/// `too_large`, `fatal`): the hook reads it.
pub(crate) async fn set_reason(
    db: &impl ConnectionTrait,
    id: MailId,
    reason: &str,
    last_error: &str,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    update(
        db,
        sql!("reason = {reason}, last_error = {last_error}, updated_at = {at}"),
        id,
        sql!("state = 'queued'"),
    )
    .await
}

/// The hook: `queued` or `sending` → `failed` or `uncertain`, with the reason.
pub(crate) async fn settle(
    db: &impl ConnectionTrait,
    id: MailId,
    state: MailState,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    let state = state.as_str();
    update(
        db,
        sql!("state = {state}, reason = {reason}, updated_at = {at}"),
        id,
        sql!("state IN ('queued', 'sending')"),
    )
    .await
}

/// `jobs:retry` of a mail's job: `failed`, `uncertain` or `cancelled` → `queued`, clean.
pub(crate) async fn requeue(
    db: &impl ConnectionTrait,
    id: MailId,
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    let at = Sql::time(now);
    update(
        db,
        sql!(
            "state = 'queued', reason = NULL, uncertain_on = NULL, run = NULL,
             updated_at = {at}"
        ),
        id,
        sql!("state IN ('failed', 'uncertain', 'cancelled')"),
    )
    .await
}

/// The rows of a job, by its id: `jobs:retry` finds the mail of a `mail:` job this way.
pub(crate) async fn by_job(
    db: &impl ConnectionTrait,
    job_id: i64,
) -> Result<Option<MailRecord>, DbErr> {
    let backend = db.get_database_backend();
    let table = table(backend);
    let columns = columns(backend);
    sql!("SELECT {columns:raw} FROM {table} WHERE job_id = {job_id}")
        .optional(db)
        .await?
        .map(|row| record(&row))
        .transpose()
}

/// The ledger's half of the worker's maintenance: the rows whose job ended without the run or
/// the hook writing them (a cancel, a death without hook, a purged job). A dead job whose hook
/// is still to run is the hook's. Returns how many rows changed.
pub(crate) async fn reconcile(
    db: &impl ConnectionTrait,
    now: DateTime<Utc>,
    batch: u32,
) -> Result<u64, DbErr> {
    let backend = db.get_database_backend();
    let mails = table(backend);
    let jobs = jobs_table(backend);
    let hook_pending = match backend {
        DatabaseBackend::Sqlite => sql!(
            "EXISTS (SELECT 1 FROM rwfw_jobs h
                      WHERE h.name = 'rwfw.dead_hook'
                        AND h.state IN ('scheduled', 'available', 'running')
                        AND json_extract(h.args, '$.dead_id') = j.id)"
        ),
        _ => sql!(
            "EXISTS (SELECT 1 FROM public.rwfw_jobs h
                      WHERE h.name = 'rwfw.dead_hook'
                        AND h.state IN ('scheduled', 'available', 'running')
                        AND (h.args ->> 'dead_id')::bigint = j.id)"
        ),
    };
    let rows = sql!(
        "SELECT m.id AS id, m.state AS mail_state, m.uncertain_on AS uncertain_on,
                j.state AS job_state
           FROM {mails} m
           LEFT JOIN {jobs} j ON j.id = m.job_id
          WHERE m.state IN ('queued', 'sending')
            AND (j.id IS NULL OR j.state IN ('cancelled', 'dead', 'completed'))
            AND NOT (j.state IS NOT NULL AND j.state = 'dead' AND {hook_pending})
          LIMIT {batch}"
    );
    let rows = match backend {
        DatabaseBackend::Sqlite => rows,
        _ => {
            let mut text =
                sql!("SELECT id::text AS id, mail_state, uncertain_on, job_state FROM (");
            text.push(rows).push(sql!(") AS open"));
            text
        }
    }
    .all(db)
    .await?;
    let mut changed = 0;
    for row in rows {
        let id: String = row.try_get("", "id")?;
        let Ok(id) = id.parse::<MailId>() else {
            continue;
        };
        let mail_state: String = row.try_get("", "mail_state")?;
        let uncertain_on: Option<String> = row.try_get("", "uncertain_on")?;
        let job_state: Option<String> = row.try_get("", "job_state")?;
        let sending = mail_state == "sending";
        let (state, reason, error) = match job_state.as_deref() {
            Some("cancelled") => (MailState::Cancelled, "cancelled", None),
            // Only an accept whose ledger write failed completes a mail's job with the row in
            // `sending`: the completion is what stops the resend.
            Some("completed") if sending => (
                MailState::Sent,
                "",
                Some(
                    "the job completed after the transport took the mail; the ledger did not \
                      record it then",
                ),
            ),
            _ if sending || uncertain_on.is_some() => (MailState::Uncertain, "abandoned", None),
            _ => (MailState::Failed, "abandoned", None),
        };
        let at = Sql::time(now);
        let set = if state == MailState::Sent {
            sql!("state = 'sent', sent_at = {at}, updated_at = {at}, last_error = {error}")
        } else {
            let state = state.as_str();
            sql!("state = {state}, reason = {reason}, updated_at = {at}")
        };
        if update(db, set, id, sql!("state IN ('queued', 'sending')")).await? {
            changed += 1;
        }
    }
    Ok(changed)
}

/// Delete the final rows whose last change is older than `before`, `batch` at a time.
pub(crate) async fn prune(
    db: &impl ConnectionTrait,
    before: DateTime<Utc>,
    batch: u32,
) -> Result<u64, DbErr> {
    let backend = db.get_database_backend();
    let table = table(backend);
    let before = Sql::time(before);
    sql!(
        "DELETE FROM {table} WHERE id IN (
            SELECT id FROM {table}
             WHERE state IN ('sent', 'failed', 'uncertain', 'skipped', 'cancelled')
               AND updated_at < {before}
             LIMIT {batch})"
    )
    .execute(db)
    .await
}

/// The mails due more than 15 minutes ago that have not left: `/health`'s `overdue`.
pub(crate) async fn overdue(db: &impl ConnectionTrait, now: DateTime<Utc>) -> Result<i64, DbErr> {
    let backend = db.get_database_backend();
    let mails = table(backend);
    let jobs = jobs_table(backend);
    let since = Sql::time(now - chrono::Duration::minutes(15));
    let row = sql!(
        "SELECT COUNT(*) AS overdue
           FROM {mails} m
           JOIN {jobs} j ON j.id = m.job_id
          WHERE m.state IN ('queued', 'sending')
            AND j.state IN ('scheduled', 'available', 'running')
            AND m.created_at < {since}
            AND (j.attempt > 0 OR j.waits > 0 OR j.run_at < {since})"
    )
    .one(db)
    .await?;
    row.try_get("", "overdue")
}

/// What `rwfw mail list` filters by.
#[derive(Debug, Clone, Default)]
pub(crate) struct ListFilter {
    pub(crate) state: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) mailable: Option<String>,
    pub(crate) tenant: Option<String>,
    pub(crate) since: Option<DateTime<Utc>>,
    pub(crate) limit: u32,
}

/// The rows, the newest first. The search by recipient reads the JSON of each row in the
/// window: the ledger is small and the search is for support.
pub(crate) async fn list(
    db: &impl ConnectionTrait,
    filter: &ListFilter,
) -> Result<Vec<MailRecord>, DbErr> {
    let backend = db.get_database_backend();
    let table = table(backend);
    let columns = columns(backend);
    let mut conditions = vec![sql!("1 = 1")];
    if let Some(state) = &filter.state {
        conditions.push(sql!("state = {state}"));
    }
    if let Some(mailable) = &filter.mailable {
        conditions.push(sql!("mailable = {mailable}"));
    }
    if let Some(tenant) = &filter.tenant {
        conditions.push(sql!("tenant_id = {tenant}"));
    }
    if let Some(since) = filter.since {
        let since = Sql::time(since);
        conditions.push(sql!("created_at >= {since}"));
    }
    if let Some(to) = &filter.to {
        let pattern = format!("%{}%", to.to_ascii_lowercase().replace(['%', '_'], ""));
        conditions.push(match backend {
            DatabaseBackend::Sqlite => sql!("lower(recipients) LIKE {pattern}"),
            _ => sql!("lower(recipients::text) LIKE {pattern}"),
        });
    }
    let filter_sql = Sql::join(conditions, " AND ");
    let limit = filter.limit.clamp(1, 1000);
    let rows = sql!(
        "SELECT {columns:raw} FROM {table} WHERE {filter_sql}
          ORDER BY created_at DESC, id DESC LIMIT {limit}"
    )
    .all(db)
    .await?;
    let mut records: Vec<MailRecord> = rows.iter().map(record).collect::<Result<_, _>>()?;
    if let Some(to) = &filter.to {
        records.retain(|record| record.has_recipient(to));
    }
    Ok(records)
}

#[cfg(feature = "testing")]
/// The rows of `mailable` in `state`, with the args of their job (`None` once the job lost
/// them): `app.mail().assert_queued`.
pub(crate) async fn with_args(
    db: &impl ConnectionTrait,
    mailable: &str,
    state: Option<MailState>,
) -> Result<Vec<(MailRecord, Option<serde_json::Value>)>, DbErr> {
    let backend = db.get_database_backend();
    let mails = table(backend);
    let jobs = jobs_table(backend);
    let columns = columns(backend);
    let args = match backend {
        DatabaseBackend::Sqlite => sql!("(SELECT j.args FROM {jobs} j WHERE j.id = m.job_id)"),
        _ => sql!("(SELECT j.args::text FROM {jobs} j WHERE j.id = m.job_id)"),
    };
    let state = match state {
        Some(state) => {
            let state = state.as_str();
            sql!("AND m.state = {state}")
        }
        None => sql!(""),
    };
    let rows = sql!(
        "SELECT {columns:raw}, {args} AS job_args FROM {mails} m
          WHERE m.mailable = {mailable} {state}
          ORDER BY m.created_at, m.id"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| {
            let args = crate::jobs::driver::get_json(row, "job_args")?;
            Ok((record(row)?, args))
        })
        .collect()
}

/// Whether the table exists: the boot's check, and the enqueue's until it appears.
pub(crate) async fn table_exists(db: &impl ConnectionTrait) -> Result<bool, DbErr> {
    let backend = db.get_database_backend();
    let row = match backend {
        DatabaseBackend::Sqlite => {
            sql!("SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = 'rwfw_mails'")
                .one(db)
                .await?
        }
        _ => sql!("SELECT COUNT(*) AS n FROM pg_catalog.pg_tables WHERE schemaname = 'public' AND tablename = 'rwfw_mails'")
            .one(db)
            .await?,
    };
    let count: i64 = row.try_get("", "n")?;
    Ok(count > 0)
}
