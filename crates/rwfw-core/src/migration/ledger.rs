//! The ledger: `rwfw_migrations`, one row per migration that ran on the database.
//!
//! Its first columns come from before R15 and keep their names, so an image built with an older
//! RWFW still reads and writes it. `batch` and `seq` came with rollback and accept null: a row
//! without them counts as batch 1, the oldest.

use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, Value};

use super::{MIGRATION_LEDGER_TABLE, Migration};
use crate::sql::placeholder;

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
    db.execute_unprepared(&format!(
        "CREATE TABLE IF NOT EXISTS {table} (
            module_name TEXT NOT NULL,
            version TEXT NOT NULL,
            name TEXT NOT NULL,
            checksum TEXT NOT NULL,
            applied_at TEXT NOT NULL,
            batch BIGINT,
            seq BIGINT,
            PRIMARY KEY (module_name, version)
        )"
    ))
    .await?;

    let columns = columns(db).await?;
    for column in ["batch", "seq"] {
        if !columns.iter().any(|name| name == column) {
            db.execute_unprepared(&format!("ALTER TABLE {table} ADD COLUMN {column} BIGINT"))
                .await?;
        }
    }
    Ok(())
}

/// The columns of the ledger; empty when there is no ledger.
async fn columns(db: &impl ConnectionTrait) -> anyhow::Result<Vec<String>> {
    let backend = db.get_database_backend();
    let sql = match backend {
        DatabaseBackend::Postgres => format!(
            "SELECT column_name AS name FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name = '{MIGRATION_LEDGER_TABLE}'"
        ),
        _ => format!("SELECT name FROM pragma_table_info('{MIGRATION_LEDGER_TABLE}')"),
    };
    let rows = db.query_all(Statement::from_string(backend, sql)).await?;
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
    let backend = db.get_database_backend();
    let has = |column: &str| columns.iter().any(|name| name == column);
    let optional = |column: &str| {
        if has(column) {
            column.to_string()
        } else {
            format!("NULL AS {column}")
        }
    };
    let sql = format!(
        "SELECT module_name, version, name, checksum, applied_at, {}, {} FROM {}",
        optional("batch"),
        optional("seq"),
        table(backend)
    );
    let rows = db.query_all(Statement::from_string(backend, sql)).await?;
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
    let backend = db.get_database_backend();
    let sql = format!(
        "SELECT checksum FROM {} WHERE module_name = {} AND version = {}",
        table(backend),
        placeholder(backend, 1),
        placeholder(backend, 2),
    );
    let row = db
        .query_one(Statement::from_sql_and_values(
            backend,
            sql,
            vec![Value::from(module), Value::from(version)],
        ))
        .await?;
    Ok(row.map(|row| row.try_get("", "checksum")).transpose()?)
}

/// The batch the next `migrate` writes: one more than the newest.
pub(super) async fn next_batch(db: &impl ConnectionTrait) -> anyhow::Result<i64> {
    let backend = db.get_database_backend();
    let sql = format!(
        "SELECT MAX(COALESCE(batch, 1)) AS batch FROM {}",
        table(backend)
    );
    let row = db.query_one(Statement::from_string(backend, sql)).await?;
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
    let backend = db.get_database_backend();
    let table = table(backend);
    let row = db
        .query_one(Statement::from_string(
            backend,
            format!("SELECT MAX(seq) AS seq FROM {table}"),
        ))
        .await?;
    let last: Option<i64> = match row {
        Some(row) => row.try_get("", "seq")?,
        None => None,
    };
    let sql = format!(
        "INSERT INTO {table} (module_name, version, name, checksum, applied_at, batch, seq) \
         VALUES ({}, {}, {}, {}, {}, {}, {})",
        placeholder(backend, 1),
        placeholder(backend, 2),
        placeholder(backend, 3),
        placeholder(backend, 4),
        placeholder(backend, 5),
        placeholder(backend, 6),
        placeholder(backend, 7),
    );
    db.execute(Statement::from_sql_and_values(
        backend,
        sql,
        vec![
            Value::from(module),
            Value::from(migration.version),
            Value::from(migration.name),
            Value::from(checksum),
            Value::from(crate::sql::now_iso()),
            Value::from(batch),
            Value::from(last.unwrap_or(0) + 1),
        ],
    ))
    .await?;
    Ok(())
}

/// Forget a migration that was rolled back.
pub(super) async fn delete(
    db: &impl ConnectionTrait,
    module: &str,
    version: &str,
) -> anyhow::Result<()> {
    let backend = db.get_database_backend();
    let sql = format!(
        "DELETE FROM {} WHERE module_name = {} AND version = {}",
        table(backend),
        placeholder(backend, 1),
        placeholder(backend, 2),
    );
    db.execute(Statement::from_sql_and_values(
        backend,
        sql,
        vec![Value::from(module), Value::from(version)],
    ))
    .await?;
    Ok(())
}
