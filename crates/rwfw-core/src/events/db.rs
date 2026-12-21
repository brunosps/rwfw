//! [`EventDb`]: the transaction the listeners of a dispatch run in.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseBackend, DatabaseTransaction, DbErr, ExecResult,
    IsolationLevel, QueryResult, Statement, TransactionError, TransactionTrait,
};

use crate::bus::Message;
use crate::scope::Scope;

/// The transaction of a dispatch's listeners (`ctx.db()`): a savepoint of the caller's
/// transaction, or a transaction of its own on the pool and on SQLite's `ScopedDb`. It keeps the
/// scope of the caller's connection, so a job enqueued in it runs with that scope.
pub struct EventDb {
    tx: DatabaseTransaction,
    scope: Option<Scope>,
    /// The events dispatched down to this one, the root's first.
    pub(crate) chain: Vec<&'static str>,
    /// What the events dispatched inside left: it goes out with the root's.
    outbox: Mutex<Outbox>,
}

/// What the events dispatched inside a dispatch's listeners left, until it commits.
#[derive(Default)]
pub(crate) struct Outbox {
    /// Their messages.
    pub(crate) messages: Vec<Message>,
    /// Their places in the test harness's recorder, undone if this dispatch rolls back.
    pub(crate) records: Vec<usize>,
}

impl EventDb {
    pub(crate) fn new(
        tx: DatabaseTransaction,
        scope: Option<Scope>,
        chain: Vec<&'static str>,
    ) -> Self {
        Self {
            tx,
            scope,
            chain,
            outbox: Mutex::new(Outbox::default()),
        }
    }

    /// The scope of the dispatch's connection: none for a `DatabaseTransaction` or the pool.
    pub fn scope(&self) -> Option<&Scope> {
        self.scope.as_ref()
    }

    /// The transaction itself, for the enqueue.
    pub(crate) fn __transaction(&self) -> &DatabaseTransaction {
        &self.tx
    }

    /// What an event dispatched inside left, once it committed.
    pub(crate) fn push(&self, messages: Vec<Message>, records: Vec<usize>) {
        let mut outbox = self
            .outbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        outbox.messages.extend(messages);
        outbox.records.extend(records);
    }

    /// Commit. What the events dispatched inside left comes back either way: on an error their
    /// records are undone.
    pub(crate) async fn commit(self) -> (Outbox, Result<(), DbErr>) {
        let outbox = self
            .outbox
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = self.tx.commit().await;
        (outbox, result)
    }

    /// Roll back; the messages of the events dispatched inside go with it. Their records come
    /// back, to be undone.
    pub(crate) async fn rollback(self) -> Vec<usize> {
        let outbox = self
            .outbox
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(error) = self.tx.rollback().await {
            tracing::debug!(%error, "the rollback of a dispatch's listeners failed");
        }
        outbox.records
    }
}

impl std::fmt::Debug for EventDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventDb")
            .field("scope", &self.scope)
            .field("chain", &self.chain)
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl ConnectionTrait for EventDb {
    fn get_database_backend(&self) -> DatabaseBackend {
        self.tx.get_database_backend()
    }

    async fn execute(&self, stmt: Statement) -> Result<ExecResult, DbErr> {
        self.tx.execute(stmt).await
    }

    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        self.tx.execute_unprepared(sql).await
    }

    async fn query_one(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr> {
        self.tx.query_one(stmt).await
    }

    async fn query_all(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr> {
        self.tx.query_all(stmt).await
    }

    fn support_returning(&self) -> bool {
        self.tx.support_returning()
    }

    fn is_mock_connection(&self) -> bool {
        self.tx.is_mock_connection()
    }
}

#[async_trait::async_trait]
impl TransactionTrait for EventDb {
    /// A savepoint in this transaction.
    async fn begin(&self) -> Result<DatabaseTransaction, DbErr> {
        self.tx.begin().await
    }

    async fn begin_with_config(
        &self,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<DatabaseTransaction, DbErr> {
        self.tx
            .begin_with_config(isolation_level, access_mode)
            .await
    }

    async fn transaction<F, T, E>(&self, callback: F) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'c>>
            + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        self.tx.transaction(callback).await
    }

    async fn transaction_with_config<F, T, E>(
        &self,
        callback: F,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'c>>
            + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        self.tx
            .transaction_with_config(callback, isolation_level, access_mode)
            .await
    }
}
