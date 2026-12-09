//! One `migrate` or `rollback` at a time on a Postgres database.
//!
//! Each migration takes a transaction lock before it reads the ledger, so two replicas that boot
//! together and both migrate apply each migration once: the second waits, then finds the row the
//! first wrote. The lock goes with the transaction, also when the process dies. Postgres scopes
//! advisory locks to the database, so tests, each on a database of its own, never wait on each
//! other. SQLite has one writer at a time and no such lock.

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement, Value};

/// The key of RWFW's migration lock: the bytes of "rwfwmigr".
pub(super) const KEY: i64 = 0x7277_6677_6d69_6772;

/// Hold the lock until the transaction `db` is in ends. No-op outside Postgres.
pub(super) async fn hold(db: &impl ConnectionTrait) -> anyhow::Result<()> {
    if db.get_database_backend() == DatabaseBackend::Postgres {
        db.execute(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT pg_advisory_xact_lock($1)",
            vec![Value::from(KEY)],
        ))
        .await?;
    }
    Ok(())
}

/// A connection for a migration that runs outside a transaction. On Postgres it is a pool of
/// one connection that holds the session lock until [`release`](Session::release); elsewhere
/// it is the app's own connection.
pub(super) struct Session {
    db: DatabaseConnection,
    locked: bool,
}

impl Session {
    pub(super) async fn open(db: &DatabaseConnection) -> anyhow::Result<Self> {
        #[cfg(feature = "postgres")]
        if db.get_database_backend() == DatabaseBackend::Postgres {
            let options = (*db.get_postgres_connection_pool().connect_options()).clone();
            let pool = sea_orm::sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .min_connections(1)
                .connect_with(options)
                .await?;
            let single = sea_orm::SqlxPostgresConnector::from_sqlx_postgres_pool(pool);
            single
                .execute(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT pg_advisory_lock($1)",
                    vec![Value::from(KEY)],
                ))
                .await?;
            return Ok(Self {
                db: single,
                locked: true,
            });
        }
        Ok(Self {
            db: db.clone(),
            locked: false,
        })
    }

    pub(super) fn db(&self) -> &DatabaseConnection {
        &self.db
    }

    /// Release the lock and close the connection. Closing alone would release it too.
    pub(super) async fn release(self) {
        if self.locked {
            let _ = self
                .db
                .execute(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT pg_advisory_unlock($1)",
                    vec![Value::from(KEY)],
                ))
                .await;
            let _ = self.db.close().await;
        }
    }
}
