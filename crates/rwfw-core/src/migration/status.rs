//! `rwfw migrate status`: each migration of the code and of the ledger, and where it stands.

use std::collections::HashMap;

use sea_orm::DatabaseConnection;

use super::{declared, ledger};
use crate::module::Module;

/// Where a migration stands on the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationState {
    /// It ran, with the up the code has.
    Applied,
    /// It has not run yet.
    Pending,
    /// It ran with another up: the next `migrate` stops on it with a checksum mismatch.
    Changed,
    /// The ledger has it, the code does not: a module that left, or a version renamed.
    Missing,
}

impl MigrationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Pending => "pending",
            Self::Changed => "changed",
            Self::Missing => "missing",
        }
    }
}

impl std::fmt::Display for MigrationState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One migration and where it stands.
#[derive(Debug, Clone)]
pub struct MigrationStatus {
    pub module: String,
    pub version: String,
    pub name: String,
    pub state: MigrationState,
    /// The batch that applied it; `None` when it did not run.
    pub batch: Option<i64>,
    /// When it ran, as the ledger has it.
    pub applied_at: Option<String>,
    /// Whether `rollback` can undo it.
    pub has_down: bool,
}

/// Every migration of the framework, of `modules` and of the ledger: first the ones that ran, in
/// the order they ran, then the pending ones, by module and in the order of the code. It only
/// reads, so a readiness check can call it: a database without a ledger has every migration
/// pending.
pub async fn status(
    db: &DatabaseConnection,
    modules: &[Box<dyn Module>],
) -> anyhow::Result<Vec<MigrationStatus>> {
    let rows = ledger::read_all(db).await?;
    let declared = declared(modules);
    let code: HashMap<(&str, &str), _> = declared
        .iter()
        .flat_map(|(module, migrations)| {
            migrations
                .iter()
                .map(move |migration| ((module.as_str(), migration.version), migration))
        })
        .collect();

    let mut statuses = Vec::new();
    for row in &rows {
        let migration = code.get(&(row.module.as_str(), row.version.as_str()));
        let state = match migration {
            None => MigrationState::Missing,
            Some(migration) if migration.checksum() != row.checksum => MigrationState::Changed,
            Some(_) => MigrationState::Applied,
        };
        statuses.push(MigrationStatus {
            module: row.module.clone(),
            version: row.version.clone(),
            name: row.name.clone(),
            state,
            batch: Some(row.batch()),
            applied_at: Some(row.applied_at.clone()),
            has_down: migration.is_some_and(|migration| migration.has_down()),
        });
    }

    for (module, migrations) in &declared {
        for migration in migrations {
            let ran = rows
                .iter()
                .any(|row| row.module == *module && row.version == migration.version);
            if !ran {
                statuses.push(MigrationStatus {
                    module: module.clone(),
                    version: migration.version.to_string(),
                    name: migration.name.to_string(),
                    state: MigrationState::Pending,
                    batch: None,
                    applied_at: None,
                    has_down: migration.has_down(),
                });
            }
        }
    }
    Ok(statuses)
}
