//! The ledger: `rwfw_migrations`, one row per migration that ran on the database.
//!
//! Its first columns come from before R15 and keep their names, so an image built with an older
//! RWFW still reads and writes it. `batch` and `seq` came with rollback and accept null: a row
//! without them counts as batch 1, the oldest.

use sea_orm::{ConnectionTrait, DatabaseBackend};

use super::{MIGRATION_LEDGER_TABLE, Migration};
use crate::sql::{Sql, sql};

/// A row of the ledger.
#[derive(Debug, Clone)]
pub(super) struct LedgerRow {
    pub module: String,
    pub version: String,
    pub name: String,
    pub checksum: String,
    pub applied_at: String,
    pub batch: Option<i64>,
    pub seq: Option<i64>,
}

impl LedgerRow {
    /// The batch, with a row written before R15 (or by an older RWFW) in batch 1.
    pub fn batch(&self) -> i64 {
        self.batch.unwrap_or(1)
    }
}

/// The table, schema-qualified on Postgres so a migration that changes `search_path` cannot
/// split the ledger.
pub(super) fn table(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Postgres => "public.rwfw_migrations",
        _ => MIGRATION_LEDGER_TABLE,
    }
}

/// Create the ledger, or add the columns an older one lacks. It only alters the table when a
/// column is missing, so a call on a current ledger takes no lock.
pub(super) async fn ensure(db: &impl ConnectionTrait) -> anyhow::Result<()> {
    // Portable DDL: no schema of its own, `applied_at` is TEXT filled from Rust, and the same
    // statement runs on Postgres and SQLite.
    let table = table(db.get_database_backend());
    sql!(
        "CREATE TABLE IF NOT EXISTS {table:raw} (
            module_name TEXT NOT NULL,
            version TEXT NOT NULL,
            name TEXT NOT NULL,
            checksum TEXT NOT NULL,
            applied_at TEXT NOT NULL,
            batch BIGINT,
            seq BIGINT,
            PRIMARY KEY (module_name, version)
        )"
    )
    .execute(db)
    .await?;

    let columns = columns(db).await?;
    for column in ["batch", "seq"] {
        if !columns.iter().any(|name| name == column) {
            sql!("ALTER TABLE {table:raw} ADD COLUMN {column:raw} BIGINT")
                .execute(db)
                .await?;
        }
    }
    Ok(())
}

/// The columns of the ledger; empty when there is no ledger.
async fn columns(db: &impl ConnectionTrait) -> anyhow::Result<Vec<String>> {
    let query = match db.get_database_backend() {
        DatabaseBackend::Postgres => sql!(
            "SELECT column_name AS name FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name = {MIGRATION_LEDGER_TABLE}"
        ),
        _ => sql!("SELECT name FROM pragma_table_info({MIGRATION_LEDGER_TABLE})"),
    };
    let rows = query.all(db).await?;
    rows.iter()
        .map(|row| Ok(row.try_get::<String>("", "name")?))
        .collect()
}

/// Every row, in the order the migrations ran: by batch, then by `seq`, then, for rows without
/// one, by `applied_at` and version. Empty when there is no ledger yet; it never writes.
pub(super) async fn read_all(db: &impl ConnectionTrait) -> anyhow::Result<Vec<LedgerRow>> {
    let columns = columns(db).await?;
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    let has = |column: &str| columns.iter().any(|name| name == column);
    let optional = |column: &'static str| -> Sql {
        if has(column) {
            sql!("{column:raw}")
        } else {
            sql!("NULL AS {column:raw}")
        }
    };
    let (batch, seq) = (optional("batch"), optional("seq"));
    let table = table(db.get_database_backend());
    let rows = sql!(
        "SELECT module_name, version, name, checksum, applied_at, {batch}, {seq} FROM {table:raw}"
    )
    .all(db)
    .await?;
    let mut rows = rows
        .iter()
        .map(|row| {
            Ok(LedgerRow {
                module: row.try_get("", "module_name")?,
                version: row.try_get("", "version")?,
                name: row.try_get("", "name")?,
                checksum: row.try_get("", "checksum")?,
                applied_at: row.try_get("", "applied_at")?,
                batch: if has("batch") {
                    row.try_get("", "batch")?
                } else {
                    None
                },
                seq: if has("seq") {
                    row.try_get("", "seq")?
                } else {
                    None
                },
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    rows.sort_by(|a, b| {
        (a.batch(), a.seq.unwrap_or(0), &a.applied_at, &a.version).cmp(&(
            b.batch(),
            b.seq.unwrap_or(0),
            &b.applied_at,
            &b.version,
        ))
    });
    Ok(rows)
}

/// The checksum the ledger has for a migration, when it ran.
pub(super) async fn applied_checksum(
    db: &impl ConnectionTrait,
    module: &str,
    version: &str,
) -> anyhow::Result<Option<String>> {
    let table = table(db.get_database_backend());
    let row = sql!(
        "SELECT checksum FROM {table:raw} WHERE module_name = {module} AND version = {version}"
    )
    .optional(db)
    .await?;
    Ok(row.map(|row| row.try_get("", "checksum")).transpose()?)
}

/// The batch the next `migrate` writes: one more than the newest.
pub(super) async fn next_batch(db: &impl ConnectionTrait) -> anyhow::Result<i64> {
    let table = table(db.get_database_backend());
    let row = sql!("SELECT MAX(COALESCE(batch, 1)) AS batch FROM {table:raw}")
        .optional(db)
        .await?;
    let newest: Option<i64> = match row {
        Some(row) => row.try_get("", "batch")?,
        None => None,
    };
    Ok(newest.map_or(1, |batch| batch + 1))
}

/// Record a migration that ran, in batch `batch`, after the newest row.
pub(super) async fn record(
    db: &impl ConnectionTrait,
    module: &str,
    migration: &Migration,
    checksum: &str,
    batch: i64,
) -> anyhow::Result<()> {
    let table = table(db.get_database_backend());
    let row = sql!("SELECT MAX(seq) AS seq FROM {table:raw}")
        .optional(db)
        .await?;
    let last: Option<i64> = match row {
        Some(row) => row.try_get("", "seq")?,
        None => None,
    };
    let seq = last.unwrap_or(0) + 1;
    let applied_at = crate::sql::now_iso();
    sql!(
        "INSERT INTO {table:raw} (module_name, version, name, checksum, applied_at, batch, seq) \
         VALUES ({module}, {migration.version}, {migration.name}, {checksum}, {applied_at}, \
         {batch}, {seq})"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Forget a migration that was rolled back.
pub(super) async fn delete(
    db: &impl ConnectionTrait,
    module: &str,
    version: &str,
) -> anyhow::Result<()> {
    let table = table(db.get_database_backend());
    sql!("DELETE FROM {table:raw} WHERE module_name = {module} AND version = {version}")
        .execute(db)
        .await?;
    Ok(())
}
