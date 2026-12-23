//! The table of the pending objects and of the deletes asked for (sections 4 and 6 of the spec):
//! `put` notes each object before writing it, `claim_in` takes it in the app's transaction,
//! `delete_in` notes a delete in the app's transaction, and the maintenance does the rest.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr};
use uuid::Uuid;

use super::StorageError;
use crate::clock::Clock;
use crate::sql::{Sql, sql};

/// The lock wait of the storage's own statements on Postgres: a `Put::at` on a key the request
/// itself claimed, in a transaction still open, fails instead of waiting for ever.
const LOCK_MS: u32 = 2000;
/// On SQLite, the longest a write of the storage waits for the one connection: held by a
/// transaction of the caller, it would wait for ever.
const SQLITE_WAIT: Duration = Duration::from_secs(1);
/// A row the maintenance marked comes back after this, when its work did not end.
pub(crate) const RETRY_AFTER: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

/// What a row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An object `put` wrote, until the app claims it.
    Put,
    /// An object a ticket lets the browser send, until the app claims it.
    Ticket,
    /// A delete the app asked for.
    Delete,
    /// Everything under a prefix, to delete.
    DeletePrefix,
}

impl Kind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Kind::Put => "put",
            Kind::Ticket => "ticket",
            Kind::Delete => "delete",
            Kind::DeletePrefix => "delete_prefix",
        }
    }

    fn parse(text: &str) -> Result<Self, DbErr> {
        match text {
            "put" => Ok(Kind::Put),
            "ticket" => Ok(Kind::Ticket),
            "delete" => Ok(Kind::Delete),
            "delete_prefix" => Ok(Kind::DeletePrefix),
            other => Err(DbErr::Custom(format!(
                "rwfw_storage_pending.kind `{other}` is unknown"
            ))),
        }
    }
}

/// A row to write by [`Table::insert`].
#[derive(Debug)]
pub(crate) struct NewRow<'a> {
    pub disk: &'a str,
    pub key: &'a str,
    pub kind: Kind,
    pub tenant: &'a str,
    pub user: Option<&'a str>,
    pub byte_size: Option<u64>,
    pub content_type: Option<&'a str>,
    pub filename: Option<&'a str>,
    /// From now.
    pub lives: chrono::TimeDelta,
}

/// A row the maintenance marked.
#[derive(Clone, Debug)]
pub(crate) struct Due {
    pub id: Uuid,
    pub disk: String,
    pub key: String,
    pub kind: Kind,
    pub upload_id: Option<String>,
    pub cursor: Option<String>,
}

/// The counts of `/health`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub expired: u64,
    pub oldest_expired: Option<DateTime<Utc>>,
    pub failing: u64,
    pub oldest_failing: Option<DateTime<Utc>>,
    pub disks: Vec<String>,
}

/// The table, through the storage's own pool: the services' pool on Postgres, the app's one
/// connection on SQLite.
#[derive(Clone, Debug)]
pub(crate) struct Table {
    db: DatabaseConnection,
    clock: Clock,
}

pub(crate) fn table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_storage_pending"),
        _ => sql!("public.rwfw_storage_pending"),
    }
}

pub(crate) fn disks_table(backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => sql!("rwfw_storage_disks"),
        _ => sql!("public.rwfw_storage_disks"),
    }
}

/// A UUID as the column takes it: `uuid` on Postgres, its text on SQLite.
pub(crate) fn uuid_sql(backend: DatabaseBackend, id: Uuid) -> Sql {
    let text = id.to_string();
    match backend {
        DatabaseBackend::Sqlite => sql!("{text}"),
        _ => sql!("{text}::uuid"),
    }
}

/// `{now}` of a statement: on Postgres the statement's own time (one clock for the web and the
/// worker), or the test's when the clock is controlled; on SQLite, one file on one machine, the
/// app's clock, as the text of `Sql::time`.
pub(crate) fn now_sql(clock: &Clock, backend: DatabaseBackend) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => Sql::time(clock.now()),
        _ => {
            let at = clock.is_controlled().then(|| clock.now());
            sql!("COALESCE({at}::timestamptz, statement_timestamp())")
        }
    }
}

/// `{now}` moved by `delta`.
pub(crate) fn shifted_sql(
    clock: &Clock,
    backend: DatabaseBackend,
    delta: chrono::TimeDelta,
) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => Sql::time(clock.now() + delta),
        _ => {
            let now = now_sql(clock, backend);
            let micros = delta.num_microseconds().unwrap_or(i64::MAX);
            sql!("({now} + {micros}::bigint * interval '1 microsecond')")
        }
    }
}

fn get_uuid(row: &sea_orm::QueryResult, column: &str) -> Result<Uuid, DbErr> {
    let text: String = row.try_get("", column)?;
    text.parse()
        .map_err(|error| DbErr::Custom(format!("rwfw_storage_pending.{column} `{text}`: {error}")))
}

/// A database error, with the way out when the table is missing.
pub(crate) fn database_error(error: DbErr) -> StorageError {
    let text = error.to_string();
    if text.contains("rwfw_storage_")
        && (text.contains("does not exist") || text.contains("no such table"))
    {
        return StorageError::Database(
            "the rwfw_storage_pending table is missing: run the app's migrate command".to_string(),
        );
    }
    StorageError::Database(text)
}

impl Table {
    pub(crate) fn new(db: DatabaseConnection, clock: Clock) -> Self {
        Self { db, clock }
    }

    pub(crate) fn backend(&self) -> DatabaseBackend {
        self.db.get_database_backend()
    }

    pub(crate) fn clock(&self) -> &Clock {
        &self.clock
    }

    pub(crate) fn db(&self) -> &DatabaseConnection {
        &self.db
    }

    /// Whether the two tables are there.
    pub(crate) async fn present(&self) -> bool {
        let backend = self.backend();
        let (pending, disks) = (table(backend), disks_table(backend));
        sql!("SELECT 1 FROM {pending} WHERE 1 = 0")
            .execute(&self.db)
            .await
            .is_ok()
            && sql!("SELECT 1 FROM {disks} WHERE 1 = 0")
                .execute(&self.db)
                .await
                .is_ok()
    }

    /// Write a row; `Ok(None)` when the key already has one. On Postgres the statement waits at
    /// most 2 s for a lock (a lock timeout is a taken key too); on SQLite, a connection busy for
    /// 1 s is [`StorageError::Busy`].
    pub(crate) async fn insert(&self, row: NewRow<'_>) -> Result<Option<Uuid>, StorageError> {
        let backend = self.backend();
        let id = Uuid::now_v7();
        let (t, id_sql) = (table(backend), uuid_sql(backend, id));
        let now = now_sql(&self.clock, backend);
        let expires = shifted_sql(&self.clock, backend, row.lives);
        let (disk, key, kind, tenant) = (row.disk, row.key, row.kind.as_str(), row.tenant);
        let (user, content_type, filename) = (row.user, row.content_type, row.filename);
        let size = row.byte_size.map(|size| size as i64);
        let values = sql!(
            "{id_sql}, {disk}, {key}, {kind}, {tenant}, {user}, {size}, {content_type}, {filename},
             {now}, {expires}"
        );
        let statement = match backend {
            DatabaseBackend::Sqlite => sql!(
                "INSERT INTO {t} (id, disk, key, kind, tenant_id, user_id, byte_size, content_type,
                                  filename, created_at, expires_at)
                 VALUES ({values})
                 ON CONFLICT (disk, key) DO NOTHING
                 RETURNING id"
            ),
            _ => {
                let lock = format!("{LOCK_MS}ms");
                sql!(
                    "INSERT INTO {t} (id, disk, key, kind, tenant_id, user_id, byte_size,
                                      content_type, filename, created_at, expires_at)
                     SELECT {values}
                     FROM (SELECT set_config('lock_timeout', {lock}, true)) AS rwfw_settings
                     ON CONFLICT (disk, key) DO NOTHING
                     RETURNING id::text AS id"
                )
            }
        };
        let written = match backend {
            DatabaseBackend::Sqlite => {
                match tokio::time::timeout(SQLITE_WAIT, statement.optional(&self.db)).await {
                    Ok(result) => result,
                    Err(_) => return Err(StorageError::Busy),
                }
            }
            _ => statement.optional(&self.db).await,
        };
        match written {
            Ok(Some(_)) => Ok(Some(id)),
            Ok(None) => Ok(None),
            Err(error) if crate::jobs::driver::sqlstate(&error).as_deref() == Some("55P03") => {
                Ok(None)
            }
            Err(error) => Err(database_error(error)),
        }
    }

    /// Remember the S3 multipart upload of a row, for the maintenance to abort it.
    pub(crate) async fn set_upload_id(
        &self,
        id: Uuid,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        let backend = self.backend();
        let (t, id) = (table(backend), uuid_sql(backend, id));
        sql!("UPDATE {t} SET upload_id = {upload_id} WHERE id = {id}")
            .execute(&self.db)
            .await
            .map(drop)
            .map_err(database_error)
    }

    /// Remove a row by its id, outside any transaction: the `put` that failed and cleaned up,
    /// the `discard`.
    pub(crate) async fn remove(&self, id: Uuid) -> Result<(), StorageError> {
        let backend = self.backend();
        let (t, id) = (table(backend), uuid_sql(backend, id));
        sql!("DELETE FROM {t} WHERE id = {id}")
            .execute(&self.db)
            .await
            .map(drop)
            .map_err(database_error)
    }

    /// Take a pending row in the caller's connection: `true` when it was there, not swept and
    /// not expired.
    pub(crate) async fn claim<C: ConnectionTrait>(
        &self,
        conn: &C,
        id: Uuid,
    ) -> Result<bool, StorageError> {
        let backend = conn.get_database_backend();
        let (t, id) = (table(backend), uuid_sql(backend, id));
        let now = now_sql(&self.clock, backend);
        let deleted = sql!(
            "DELETE FROM {t}
             WHERE id = {id} AND kind IN ('put', 'ticket') AND sweeping_at IS NULL
               AND expires_at > {now}"
        )
        .execute(conn)
        .await
        .map_err(database_error)?;
        Ok(deleted == 1)
    }

    /// Note a delete in the caller's connection. A row of the key already there (a delete, an
    /// object not claimed yet) stays as it is: every kind ends with the object deleted, unless
    /// claimed.
    pub(crate) async fn delete_in<C: ConnectionTrait>(
        &self,
        conn: &C,
        disk: &str,
        key: &str,
        tenant: &str,
    ) -> Result<(), StorageError> {
        self.note_in(conn, disk, key, tenant, Kind::Delete).await
    }

    /// Note the delete of everything under `prefix` in the caller's connection. One already
    /// there starts over from the first key: what was written under the prefix since its
    /// cursor passed goes too.
    pub(crate) async fn delete_prefix_in<C: ConnectionTrait>(
        &self,
        conn: &C,
        disk: &str,
        prefix: &str,
        tenant: &str,
    ) -> Result<(), StorageError> {
        self.note_in(conn, disk, prefix, tenant, Kind::DeletePrefix)
            .await
    }

    async fn note_in<C: ConnectionTrait>(
        &self,
        conn: &C,
        disk: &str,
        key: &str,
        tenant: &str,
        kind: Kind,
    ) -> Result<(), StorageError> {
        let backend = conn.get_database_backend();
        let (t, id) = (table(backend), uuid_sql(backend, Uuid::now_v7()));
        let now = now_sql(&self.clock, backend);
        let on_conflict = match kind {
            Kind::DeletePrefix => sql!(
                "DO UPDATE SET expires_at = excluded.expires_at, sweeping_at = NULL, cursor = NULL"
            ),
            _ => sql!("DO NOTHING"),
        };
        let kind = kind.as_str();
        sql!(
            "INSERT INTO {t} (id, disk, key, kind, tenant_id, created_at, expires_at)
             VALUES ({id}, {disk}, {key}, {kind}, {tenant}, {now}, {now})
             ON CONFLICT (disk, key) {on_conflict}"
        )
        .execute(conn)
        .await
        .map(drop)
        .map_err(database_error)
    }

    /// Mark up to `limit` rows with work to do: the deletes, and what expired; never one marked
    /// less than 10 minutes ago. On Postgres a row locked by an open transaction (a claim not
    /// committed yet) is skipped.
    pub(crate) async fn mark(&self, limit: u32) -> Result<Vec<Due>, DbErr> {
        let backend = self.backend();
        let t = table(backend);
        let now = now_sql(&self.clock, backend);
        let stale = shifted_sql(&self.clock, backend, -RETRY_AFTER);
        let (lock, id) = match backend {
            DatabaseBackend::Sqlite => (sql!(""), sql!("id")),
            _ => (sql!("FOR UPDATE SKIP LOCKED"), sql!("id::text AS id")),
        };
        let rows = sql!(
            "UPDATE {t} SET sweeping_at = {now}, attempts = attempts + 1
             WHERE id IN (
                SELECT id FROM {t}
                WHERE expires_at <= {now} AND (sweeping_at IS NULL OR sweeping_at < {stale})
                ORDER BY expires_at
                LIMIT {limit}
                {lock})
             RETURNING {id}, disk, key, kind, upload_id, cursor"
        )
        .all(&self.db)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(Due {
                    id: get_uuid(row, "id")?,
                    disk: row.try_get("", "disk")?,
                    key: row.try_get("", "key")?,
                    kind: Kind::parse(&row.try_get::<String>("", "kind")?)?,
                    upload_id: row.try_get("", "upload_id")?,
                    cursor: row.try_get("", "cursor")?,
                })
            })
            .collect()
    }

    /// The work of a marked row is done: the row goes, unless something asked for more since
    /// the mark (a prefix started over).
    pub(crate) async fn done(&self, id: Uuid) -> Result<(), DbErr> {
        let backend = self.backend();
        let (t, id) = (table(backend), uuid_sql(backend, id));
        sql!("DELETE FROM {t} WHERE id = {id} AND sweeping_at IS NOT NULL")
            .execute(&self.db)
            .await
            .map(drop)
    }

    /// The work of a marked row failed: it keeps the mark, and comes back in 10 minutes.
    pub(crate) async fn failed(&self, id: Uuid, error: &str) -> Result<(), DbErr> {
        let backend = self.backend();
        let (t, id) = (table(backend), uuid_sql(backend, id));
        let error: String = error.chars().take(1000).collect();
        sql!("UPDATE {t} SET last_error = {error} WHERE id = {id}")
            .execute(&self.db)
            .await
            .map(drop)
    }

    /// A marked row the round had no time for: it loses the mark and the attempt.
    pub(crate) async fn unmark(&self, id: Uuid) -> Result<(), DbErr> {
        let backend = self.backend();
        let (t, id) = (table(backend), uuid_sql(backend, id));
        sql!("UPDATE {t} SET sweeping_at = NULL, attempts = attempts - 1 WHERE id = {id}")
            .execute(&self.db)
            .await
            .map(drop)
    }

    /// A batch of a prefix deleted: the row goes on from `cursor` at the next round, at once.
    pub(crate) async fn advance(&self, id: Uuid, cursor: &str) -> Result<(), DbErr> {
        let backend = self.backend();
        let (t, id) = (table(backend), uuid_sql(backend, id));
        sql!(
            "UPDATE {t} SET cursor = {cursor}, sweeping_at = NULL, last_error = NULL
             WHERE id = {id} AND sweeping_at IS NOT NULL"
        )
        .execute(&self.db)
        .await
        .map(drop)
    }

    /// The counts of `/health`.
    pub(crate) async fn counts(&self) -> Result<Counts, DbErr> {
        let backend = self.backend();
        let t = table(backend);
        let now = now_sql(&self.clock, backend);
        let row = sql!(
            "SELECT
                COUNT(*) FILTER (WHERE expires_at <= {now} AND kind IN ('put', 'ticket')) AS expired,
                MIN(expires_at) FILTER (WHERE expires_at <= {now} AND kind IN ('put', 'ticket'))
                    AS oldest_expired,
                COUNT(*) FILTER (WHERE last_error IS NOT NULL) AS failing,
                MIN(created_at) FILTER (WHERE last_error IS NOT NULL) AS oldest_failing
             FROM {t}"
        )
        .one(&self.db)
        .await?;
        let disks = sql!("SELECT DISTINCT disk FROM {t} ORDER BY disk")
            .all(&self.db)
            .await?
            .iter()
            .map(|row| row.try_get::<String>("", "disk"))
            .collect::<Result<_, _>>()?;
        Ok(Counts {
            expired: row.try_get::<i64>("", "expired")?.max(0) as u64,
            oldest_expired: crate::sql::get_time(&row, "oldest_expired")?,
            failing: row.try_get::<i64>("", "failing")?.max(0) as u64,
            oldest_failing: crate::sql::get_time(&row, "oldest_failing")?,
            disks,
        })
    }
}

/// A ticket's row, as `confirm` reads it.
#[derive(Clone, Debug)]
pub(crate) struct Ticket {
    pub disk: String,
    pub key: String,
    pub tenant: String,
    pub user: Option<String>,
    pub byte_size: u64,
    pub content_type: String,
    pub filename: Option<String>,
}

impl Table {
    /// The ticket row `id` while it lives: not claimed, not expired, not being swept.
    pub(crate) async fn ticket(&self, id: Uuid) -> Result<Option<Ticket>, StorageError> {
        let backend = self.backend();
        let (t, id) = (table(backend), uuid_sql(backend, id));
        let now = now_sql(&self.clock, backend);
        let row = sql!(
            "SELECT disk, key, tenant_id, user_id, byte_size, content_type, filename
             FROM {t}
             WHERE id = {id} AND kind = 'ticket' AND sweeping_at IS NULL AND expires_at > {now}"
        )
        .optional(&self.db)
        .await
        .map_err(database_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let read = || -> Result<Ticket, DbErr> {
            let size: Option<i64> = row.try_get("", "byte_size")?;
            let content_type: Option<String> = row.try_get("", "content_type")?;
            Ok(Ticket {
                disk: row.try_get("", "disk")?,
                key: row.try_get("", "key")?,
                tenant: row.try_get("", "tenant_id")?,
                user: row.try_get("", "user_id")?,
                byte_size: size.and_then(|size| u64::try_from(size).ok()).unwrap_or(0),
                content_type: content_type
                    .unwrap_or_else(|| super::types::OCTET_STREAM.to_string()),
                filename: row.try_get("", "filename")?,
            })
        };
        read().map(Some).map_err(database_error)
    }

    /// Whether `key` of `disk` has a live ticket row: the local `PUT` asks before writing and
    /// again right before the file is published.
    pub(crate) async fn live_ticket(&self, disk: &str, key: &str) -> Result<bool, StorageError> {
        let backend = self.backend();
        let t = table(backend);
        let now = now_sql(&self.clock, backend);
        let row = sql!(
            "SELECT 1 AS live FROM {t}
             WHERE disk = {disk} AND key = {key} AND kind = 'ticket' AND sweeping_at IS NULL
               AND expires_at > {now}"
        )
        .optional(&self.db)
        .await
        .map_err(database_error)?;
        Ok(row.is_some())
    }

    /// The live tickets of `user` in `tenant`.
    pub(crate) async fn open_tickets(&self, tenant: &str, user: &str) -> Result<u64, StorageError> {
        let backend = self.backend();
        let t = table(backend);
        let now = now_sql(&self.clock, backend);
        let row = sql!(
            "SELECT COUNT(*) AS n FROM {t}
             WHERE kind = 'ticket' AND user_id = {user} AND tenant_id = {tenant}
               AND sweeping_at IS NULL AND expires_at > {now}"
        )
        .one(&self.db)
        .await
        .map_err(database_error)?;
        let count: i64 = row.try_get("", "n").map_err(database_error)?;
        Ok(u64::try_from(count).unwrap_or(0))
    }
}

/// A row as the tests see it.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub disk: String,
    pub key: String,
    pub kind: &'static str,
    pub tenant: String,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    /// The multipart upload of an S3 put, noted after its `Create`.
    pub upload_id: Option<String>,
}

impl Table {
    /// Every row, by key: for `app.storage().pending()`.
    pub(crate) async fn all(&self) -> Result<Vec<Row>, DbErr> {
        let t = table(self.backend());
        sql!(
            "SELECT disk, key, kind, tenant_id, attempts, last_error, expires_at, upload_id
             FROM {t} ORDER BY disk, key"
        )
        .all(&self.db)
        .await?
        .iter()
        .map(|row| {
            Ok(Row {
                disk: row.try_get("", "disk")?,
                key: row.try_get("", "key")?,
                kind: Kind::parse(&row.try_get::<String>("", "kind")?)?.as_str(),
                tenant: row.try_get("", "tenant_id")?,
                attempts: row.try_get("", "attempts")?,
                last_error: row.try_get("", "last_error")?,
                expires_at: crate::sql::get_time(row, "expires_at")?,
                upload_id: row.try_get("", "upload_id")?,
            })
        })
        .collect()
    }
}
