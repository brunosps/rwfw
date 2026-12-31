//! Migrations: SQL each module owns, applied in order and recorded in the `rwfw_migrations`
//! ledger. A migration may carry the SQL that undoes it (`down`), which `rollback` runs. Each
//! migration runs in a transaction with its ledger row, under a lock on Postgres, so a failure
//! leaves nothing half done and two replicas never apply the same migration. The guide is the
//! "Migrations" section of `docs/MODULES.md`.

mod ledger;
mod lock;
mod rollback;
mod status;

pub use rollback::{Rollback, RollbackPlan, RollbackReport, plan_rollback, rollback};
pub use status::{MigrationState, MigrationStatus, status};

use crate::module::Module;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, TransactionTrait};
use std::hash::{Hash, Hasher};

/// Migration ledger table. The logical name is uniform across backends.
pub const MIGRATION_LEDGER_TABLE: &str = "rwfw_migrations";

#[derive(Debug, Clone)]
pub struct Migration {
    pub version: &'static str,
    pub name: &'static str,
    /// Postgres (and default) SQL body.
    pub sql: &'static str,
    /// Optional SQLite-specific SQL body; falls back to `sql` when `None`.
    pub sqlite_sql: Option<&'static str>,
    down: Option<&'static str>,
    sqlite_down: Option<&'static str>,
    transaction: bool,
}

impl Migration {
    /// A migration whose single SQL body runs on every backend.
    pub const fn new(version: &'static str, name: &'static str, sql: &'static str) -> Self {
        Self {
            version,
            name,
            sql,
            sqlite_sql: None,
            down: None,
            sqlite_down: None,
            transaction: true,
        }
    }

    /// A migration carrying both a Postgres body and a SQLite body.
    pub const fn with_sqlite(
        version: &'static str,
        name: &'static str,
        sql: &'static str,
        sqlite_sql: &'static str,
    ) -> Self {
        Self {
            version,
            name,
            sql,
            sqlite_sql: Some(sqlite_sql),
            down: None,
            sqlite_down: None,
            transaction: true,
        }
    }

    /// The SQL that undoes this migration, on every backend: what `rwfw migrate rollback`
    /// runs. The checksum covers the up only, so a down can be added to a migration that ran.
    pub const fn down(mut self, sql: &'static str) -> Self {
        self.down = Some(sql);
        self
    }

    /// The SQLite body of the down, when it differs from [`down`](Self::down).
    pub const fn down_sqlite(mut self, sql: &'static str) -> Self {
        self.sqlite_down = Some(sql);
        self
    }

    /// Run this migration, and its down, outside a transaction: for what Postgres refuses in
    /// one (`CREATE INDEX CONCURRENTLY`, `VACUUM`). Postgres still runs a body of several
    /// statements in an implicit transaction, so such a statement goes alone in its migration.
    /// On SQLite each statement commits on its own, and a failure halfway leaves what ran.
    pub const fn without_transaction(mut self) -> Self {
        self.transaction = false;
        self
    }

    /// The SQL body to apply on the active backend.
    pub fn body(&self, backend: DatabaseBackend) -> &'static str {
        match backend {
            DatabaseBackend::Sqlite => self.sqlite_sql.unwrap_or(self.sql),
            _ => self.sql,
        }
    }

    /// The down to run on the active backend, if the migration has one.
    pub fn down_body(&self, backend: DatabaseBackend) -> Option<&'static str> {
        match backend {
            DatabaseBackend::Sqlite => self.sqlite_down.or(self.down),
            _ => self.down,
        }
    }

    /// Whether `rollback` can undo this migration.
    pub fn has_down(&self) -> bool {
        self.down.is_some() || self.sqlite_down.is_some()
    }

    /// Whether the migration runs in a transaction (the default).
    pub fn runs_in_transaction(&self) -> bool {
        self.transaction
    }

    /// Backend-independent checksum of the Postgres body, so a ledger row stays stable whatever
    /// backend applied it. SipHash-1-3 with zero keys, the algorithm `DefaultHasher` used when
    /// the ledger began, fixed by the `siphasher` crate so a new Rust cannot change it.
    pub fn checksum(&self) -> String {
        let mut hasher = siphasher::sip::SipHasher13::new();
        self.sql.trim_end().hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

#[derive(Debug, Default)]
pub struct MigrationReport {
    pub applied: Vec<MigrationRecord>,
    pub skipped: Vec<MigrationRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRecord {
    pub module: String,
    pub version: String,
    pub name: String,
}

impl MigrationRecord {
    fn of(module: &str, migration: &Migration) -> Self {
        Self {
            module: module.to_string(),
            version: migration.version.to_string(),
            name: migration.name.to_string(),
        }
    }
}

impl std::fmt::Display for MigrationRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{} {}", self.module, self.version, self.name)
    }
}

impl MigrationReport {
    fn extend(&mut self, other: MigrationReport) {
        self.applied.extend(other.applied);
        self.skipped.extend(other.skipped);
    }
}

/// Name the framework's own migrations carry in the ledger.
pub const CORE_MIGRATIONS_MODULE: &str = "rwfw";

/// The framework's migrations this database has not run, as `version_name`: what a binary
/// served before its `migrate` lacks. It only reads; a database without a ledger lacks them all.
pub async fn pending_core(db: &DatabaseConnection) -> anyhow::Result<Vec<String>> {
    let rows = ledger::read_all(db).await?;
    Ok(core_migrations()
        .iter()
        .filter(|migration| {
            !rows
                .iter()
                .any(|row| row.module == CORE_MIGRATIONS_MODULE && row.version == migration.version)
        })
        .map(|migration| format!("{}_{}", migration.version, migration.name))
        .collect())
}

/// The framework's own tables, applied before any module's.
pub fn core_migrations() -> Vec<Migration> {
    vec![
        Migration::new(
            "202612080001",
            "create_flash_table",
            include_str!("../migrations/202612080001_create_flash_table.sql"),
        ),
        Migration::with_sqlite(
            "202612100001",
            "create_rwfw_scope",
            include_str!("../migrations/202612100001_create_rwfw_scope.sql"),
            include_str!("../migrations/202612100001_create_rwfw_scope.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612100001_create_rwfw_scope.down.sql"
        ))
        // SQLite has no row-level security, and the up made nothing there.
        .down_sqlite("SELECT 1;"),
        Migration::with_sqlite(
            "202612110001",
            "create_rwfw_jobs",
            include_str!("../migrations/202612110001_create_rwfw_jobs.sql"),
            include_str!("../migrations/202612110001_create_rwfw_jobs.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612110001_create_rwfw_jobs.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612110001_create_rwfw_jobs.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612120001",
            "create_rwfw_schedules",
            include_str!("../migrations/202612120001_create_rwfw_schedules.sql"),
            include_str!("../migrations/202612120001_create_rwfw_schedules.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612120001_create_rwfw_schedules.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612120001_create_rwfw_schedules.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612140001",
            "create_rwfw_cache_and_limits",
            include_str!("../migrations/202612140001_create_rwfw_cache_and_limits.sql"),
            include_str!("../migrations/202612140001_create_rwfw_cache_and_limits.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612140001_create_rwfw_cache_and_limits.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612140001_create_rwfw_cache_and_limits.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612140002",
            "create_rwfw_mails",
            include_str!("../migrations/202612140002_create_rwfw_mails.sql"),
            include_str!("../migrations/202612140002_create_rwfw_mails.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612140002_create_rwfw_mails.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612140002_create_rwfw_mails.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612210001",
            "create_rwfw_presence",
            include_str!("../migrations/202612210001_create_rwfw_presence.sql"),
            include_str!("../migrations/202612210001_create_rwfw_presence.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612210001_create_rwfw_presence.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612210001_create_rwfw_presence.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612220001",
            "create_rwfw_notifications",
            include_str!("../migrations/202612220001_create_rwfw_notifications.sql"),
            include_str!("../migrations/202612220001_create_rwfw_notifications.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612220001_create_rwfw_notifications.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612220001_create_rwfw_notifications.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612220002",
            "create_rwfw_storage",
            include_str!("../migrations/202612220002_create_rwfw_storage.sql"),
            include_str!("../migrations/202612220002_create_rwfw_storage.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612220002_create_rwfw_storage.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612220002_create_rwfw_storage.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612230001",
            "add_job_chains_and_batches",
            include_str!("../migrations/202612230001_add_job_chains_and_batches.sql"),
            include_str!("../migrations/202612230001_add_job_chains_and_batches.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612230001_add_job_chains_and_batches.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612230001_add_job_chains_and_batches.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612230002",
            "add_shown_to_rwfw_flash",
            include_str!("../migrations/202612230002_add_shown_to_rwfw_flash.sql"),
            include_str!("../migrations/202612230002_add_shown_to_rwfw_flash.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612230002_add_shown_to_rwfw_flash.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612230002_add_shown_to_rwfw_flash.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612240001",
            "create_rwfw_memberships",
            include_str!("../migrations/202612240001_create_rwfw_memberships.sql"),
            include_str!("../migrations/202612240001_create_rwfw_memberships.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612240001_create_rwfw_memberships.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612240001_create_rwfw_memberships.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612250001",
            "create_rwfw_grants",
            include_str!("../migrations/202612250001_create_rwfw_grants.sql"),
            include_str!("../migrations/202612250001_create_rwfw_grants.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612250001_create_rwfw_grants.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612250001_create_rwfw_grants.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612260001",
            "create_rwfw_api_tokens",
            include_str!("../migrations/202612260001_create_rwfw_api_tokens.sql"),
            include_str!("../migrations/202612260001_create_rwfw_api_tokens.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612260001_create_rwfw_api_tokens.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612260001_create_rwfw_api_tokens.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612280001",
            "add_trace_to_rwfw_jobs",
            include_str!("../migrations/202612280001_add_trace_to_rwfw_jobs.sql"),
            include_str!("../migrations/202612280001_add_trace_to_rwfw_jobs.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612280001_add_trace_to_rwfw_jobs.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612280001_add_trace_to_rwfw_jobs.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612280002",
            "create_rwfw_features",
            include_str!("../migrations/202612280002_create_rwfw_features.sql"),
            include_str!("../migrations/202612280002_create_rwfw_features.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612280002_create_rwfw_features.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612280002_create_rwfw_features.down.sqlite.sql"
        )),
        Migration::with_sqlite(
            "202612310001",
            "add_steps_to_rwfw_jobs",
            include_str!("../migrations/202612310001_add_steps_to_rwfw_jobs.sql"),
            include_str!("../migrations/202612310001_add_steps_to_rwfw_jobs.sqlite.sql"),
        )
        .down(include_str!(
            "../migrations/202612310001_add_steps_to_rwfw_jobs.down.sql"
        ))
        .down_sqlite(include_str!(
            "../migrations/202612310001_add_steps_to_rwfw_jobs.down.sqlite.sql"
        )),
    ]
}

/// The migrations of the framework and of `modules`, by module, in the order they run.
fn declared(modules: &[Box<dyn Module>]) -> Vec<(String, Vec<Migration>)> {
    std::iter::once((CORE_MIGRATIONS_MODULE.to_string(), core_migrations()))
        .chain(
            modules
                .iter()
                .map(|module| (module.name().to_string(), module.migrations())),
        )
        .collect()
}

/// Apply what is pending, the framework's migrations first, then each module's in the order
/// given, all in one batch. Then sync the modules' permissions.
pub async fn run_pending_migrations(
    db: &DatabaseConnection,
    modules: &[Box<dyn Module>],
) -> anyhow::Result<MigrationReport> {
    let batch = start_batch(db).await?;

    let mut report = MigrationReport::default();
    for (module, migrations) in declared(modules) {
        report.extend(apply_all(db, &module, migrations, batch).await?);
    }

    let declared_permissions = modules
        .iter()
        .map(|module| (module.name().to_string(), module.permissions()))
        .filter(|(_, permissions)| !permissions.is_empty())
        .collect::<Vec<_>>();

    if crate::auth::rbac_tables_available(db).await? {
        crate::auth::ensure_role(db, "admin", "Full framework administrator").await?;
        crate::auth::ensure_permissions(db, "rwfw", &crate::jobs::panel::PERMISSIONS).await?;
        for (module_name, permissions) in declared_permissions {
            crate::auth::ensure_permissions(db, &module_name, &permissions).await?;
        }
    } else if !declared_permissions.is_empty() {
        tracing::warn!(
            "Skipping permission sync because auth RBAC tables are not available; include the auth module to enable RBAC"
        );
    }

    Ok(report)
}

/// Apply what is pending of one module, in a batch of its own.
pub async fn run_module_migrations(
    db: &DatabaseConnection,
    module: &str,
    migrations: Vec<Migration>,
) -> anyhow::Result<MigrationReport> {
    let batch = start_batch(db).await?;
    apply_all(db, module, migrations, batch).await
}

/// Create or update the ledger, under the lock, and number the batch this run writes.
async fn start_batch(db: &DatabaseConnection) -> anyhow::Result<i64> {
    let txn = db.begin().await?;
    lock::hold(&txn).await?;
    ledger::ensure(&txn).await?;
    let batch = ledger::next_batch(&txn).await?;
    txn.commit().await?;
    Ok(batch)
}

async fn apply_all(
    db: &DatabaseConnection,
    module: &str,
    migrations: Vec<Migration>,
    batch: i64,
) -> anyhow::Result<MigrationReport> {
    let mut report = MigrationReport::default();
    for migration in migrations {
        let record = MigrationRecord::of(module, &migration);
        if apply(db, module, &migration, batch).await? {
            report.applied.push(record);
        } else {
            report.skipped.push(record);
        }
    }
    Ok(report)
}

/// Apply one migration unless the ledger has it. True when it ran.
async fn apply(
    db: &DatabaseConnection,
    module: &str,
    migration: &Migration,
    batch: i64,
) -> anyhow::Result<bool> {
    if migration.transaction {
        let txn = db.begin().await?;
        lock::hold(&txn).await?;
        match apply_on(&txn, module, migration, batch).await {
            Ok(applied) => {
                txn.commit().await?;
                Ok(applied)
            }
            Err(error) => {
                let _ = txn.rollback().await;
                Err(error)
            }
        }
    } else {
        let session = lock::Session::open(db).await?;
        let result = apply_on(session.db(), module, migration, batch).await;
        session.release().await;
        result
    }
}

async fn apply_on(
    db: &impl ConnectionTrait,
    module: &str,
    migration: &Migration,
    batch: i64,
) -> anyhow::Result<bool> {
    let checksum = migration.checksum();
    if let Some(applied) = ledger::applied_checksum(db, module, migration.version).await? {
        if applied != checksum {
            anyhow::bail!(
                "Migration checksum mismatch for {}:{} ({})",
                module,
                migration.version,
                migration.name
            );
        }
        return Ok(false);
    }

    tracing::info!(
        module = %module,
        version = %migration.version,
        name = %migration.name,
        "Applying migration"
    );
    let backend = db.get_database_backend();
    // rwfw: raw sql: the migration's own file, which may hold several statements.
    if let Err(error) = db.execute_unprepared(migration.body(backend)).await {
        anyhow::bail!(
            "Migration {module}:{} ({}) {}: {error}",
            migration.version,
            migration.name,
            failure(migration)
        );
    }
    ledger::record(db, module, migration, &checksum, batch).await?;
    Ok(true)
}

/// What a failed migration (or down) left behind.
fn failure(migration: &Migration) -> &'static str {
    if migration.transaction {
        "failed and was rolled back"
    } else {
        "failed outside a transaction, so part of it may have run"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksum_is_the_one_the_ledgers_have() {
        // The values `DefaultHasher` gave before R15, which apps' ledgers hold.
        let flash = core_migrations().remove(0);
        assert_eq!(flash.checksum(), "dadeadb9ab5efb15");
        assert_eq!(
            Migration::new("1", "x", "SELECT 1;\n\n").checksum(),
            "1517f283357a530e"
        );
    }

    #[test]
    fn the_down_and_the_transaction_are_options_of_the_migration() {
        const PLAIN: Migration = Migration::new("1", "a", "CREATE TABLE a (id INT)");
        assert!(!PLAIN.has_down());
        assert!(PLAIN.runs_in_transaction());
        assert_eq!(PLAIN.down_body(DatabaseBackend::Postgres), None);

        const BOTH: Migration = Migration::with_sqlite("1", "a", "pg", "lite")
            .down("DROP TABLE a")
            .down_sqlite("DROP TABLE IF EXISTS a")
            .without_transaction();
        assert!(BOTH.has_down());
        assert!(!BOTH.runs_in_transaction());
        assert_eq!(
            BOTH.down_body(DatabaseBackend::Postgres),
            Some("DROP TABLE a")
        );
        assert_eq!(
            BOTH.down_body(DatabaseBackend::Sqlite),
            Some("DROP TABLE IF EXISTS a")
        );

        let one = Migration::new("1", "a", "x").down("DROP TABLE a");
        assert_eq!(one.down_body(DatabaseBackend::Sqlite), Some("DROP TABLE a"));
        // The down is not part of the checksum.
        assert_eq!(one.checksum(), Migration::new("1", "a", "x").checksum());
    }
}
