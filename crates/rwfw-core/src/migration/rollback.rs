//! `rwfw migrate rollback`: undo the last batch, or the last N migrations, with their downs.

use std::collections::HashMap;

use sea_orm::{ConnectionTrait, DatabaseConnection, TransactionTrait};

use super::{Migration, MigrationRecord, declared, failure, ledger, lock};
use crate::module::Module;

/// What to roll back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rollback {
    /// The migrations the last `migrate` applied.
    LastBatch,
    /// The last N migrations, across batches.
    Steps(usize),
}

/// The migrations a rollback undoes, newest first, checked before anything runs.
#[derive(Debug, Clone)]
pub struct RollbackPlan {
    steps: Vec<Step>,
}

#[derive(Debug, Clone)]
struct Step {
    record: MigrationRecord,
    migration: Migration,
    changed: bool,
}

impl RollbackPlan {
    /// The migrations, in the order they will be undone.
    pub fn migrations(&self) -> Vec<&MigrationRecord> {
        self.steps.iter().map(|step| &step.record).collect()
    }

    /// The ones whose up changed after they ran: their down is the one in the code now.
    pub fn changed(&self) -> Vec<&MigrationRecord> {
        self.steps
            .iter()
            .filter(|step| step.changed)
            .map(|step| &step.record)
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Undo each migration: its down and the removal of its ledger row, in a transaction and
    /// under the lock, newest first.
    pub async fn run(self, db: &DatabaseConnection) -> anyhow::Result<RollbackReport> {
        let mut report = RollbackReport::default();
        for step in self.steps {
            let undone = undo(db, &step).await.map_err(|error| {
                if report.rolled_back.is_empty() {
                    error
                } else {
                    error.context(format!(
                        "{} migration(s) were rolled back before this one",
                        report.rolled_back.len()
                    ))
                }
            })?;
            if undone {
                report.rolled_back.push(step.record);
            }
        }
        Ok(report)
    }
}

/// What a rollback undid.
#[derive(Debug, Default)]
pub struct RollbackReport {
    /// In the order they were undone, newest first.
    pub rolled_back: Vec<MigrationRecord>,
}

/// The migrations `rollback` would undo. Fails, naming them all, when one of them has no down
/// or is no longer in the code: a rollback never stops halfway for want of a down.
pub async fn plan_rollback(
    db: &DatabaseConnection,
    modules: &[Box<dyn Module>],
    what: Rollback,
) -> anyhow::Result<RollbackPlan> {
    let rows = ledger::read_all(db).await?;
    let chosen: Vec<_> = match what {
        Rollback::LastBatch => match rows.last().map(|row| row.batch()) {
            Some(batch) => rows.iter().filter(|row| row.batch() == batch).collect(),
            None => Vec::new(),
        },
        Rollback::Steps(count) => rows.iter().skip(rows.len().saturating_sub(count)).collect(),
    };

    let declared = declared(modules);
    let code: HashMap<(&str, &str), &Migration> = declared
        .iter()
        .flat_map(|(module, migrations)| {
            migrations
                .iter()
                .map(move |migration| ((module.as_str(), migration.version), migration))
        })
        .collect();

    let mut steps = Vec::new();
    let mut problems = Vec::new();
    for row in chosen.into_iter().rev() {
        let record = MigrationRecord {
            module: row.module.clone(),
            version: row.version.clone(),
            name: row.name.clone(),
        };
        match code.get(&(row.module.as_str(), row.version.as_str())) {
            None => problems.push(format!(
                "{}:{} is in rwfw_migrations but not in the code of module {}",
                row.module, row.version, row.module
            )),
            Some(migration) if !migration.has_down() => problems.push(format!(
                "{record} has no down migration (add one with `.down(..)`)"
            )),
            Some(migration) => steps.push(Step {
                changed: migration.checksum() != row.checksum,
                migration: (*migration).clone(),
                record,
            }),
        }
    }
    if !problems.is_empty() {
        anyhow::bail!(
            "Cannot roll back:\n  {}\nNothing was rolled back.",
            problems.join("\n  ")
        );
    }
    Ok(RollbackPlan { steps })
}

/// Undo the last batch, or the last N migrations. See [`plan_rollback`] and
/// [`RollbackPlan::run`].
pub async fn rollback(
    db: &DatabaseConnection,
    modules: &[Box<dyn Module>],
    what: Rollback,
) -> anyhow::Result<RollbackReport> {
    plan_rollback(db, modules, what).await?.run(db).await
}

/// Undo one migration. False when another process already rolled it back.
async fn undo(db: &DatabaseConnection, step: &Step) -> anyhow::Result<bool> {
    if step.migration.runs_in_transaction() {
        let txn = db.begin().await?;
        lock::hold(&txn).await?;
        match undo_on(&txn, step).await {
            Ok(undone) => {
                txn.commit().await?;
                Ok(undone)
            }
            Err(error) => {
                let _ = txn.rollback().await;
                Err(error)
            }
        }
    } else {
        let session = lock::Session::open(db).await?;
        let result = undo_on(session.db(), step).await;
        session.release().await;
        result
    }
}

async fn undo_on(db: &impl ConnectionTrait, step: &Step) -> anyhow::Result<bool> {
    let record = &step.record;
    if ledger::applied_checksum(db, &record.module, &record.version)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    let backend = db.get_database_backend();
    let Some(down) = step.migration.down_body(backend) else {
        anyhow::bail!("{record} has no down migration");
    };
    tracing::info!(
        module = %record.module,
        version = %record.version,
        name = %record.name,
        "Rolling back migration"
    );
    // rwfw: raw sql: the down file of the migration, which may hold several statements.
    if let Err(error) = db.execute_unprepared(down).await {
        anyhow::bail!(
            "Rolling back {}:{} ({}) {}: {error}",
            record.module,
            record.version,
            record.name,
            failure(&step.migration)
        );
    }
    ledger::delete(db, &record.module, &record.version).await?;
    Ok(true)
}
