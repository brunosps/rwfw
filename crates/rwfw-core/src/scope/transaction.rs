//! [`ScopedTransaction`]: what [`Scope::begin`](super::Scope::begin) returns.

use std::ops::Deref;
use std::pin::Pin;

use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseBackend, DatabaseTransaction, DbErr, ExecResult,
    IsolationLevel, QueryResult, Statement, StreamTrait, TransactionError, TransactionTrait,
};

use super::Scope;

/// A transaction opened with a [`Scope`]: the sea-orm transaction, which it derefs to, and the
/// scope, so a job enqueued in it ([`Jobs::enqueue_in`](crate::jobs::Jobs::enqueue_in)) runs
/// with that scope.
///
/// ```ignore
/// let tx = Scope::new().tenant(account_id).begin(&state.db).await?;
/// sql!("UPDATE accounts SET plan = {plan} WHERE id = {account_id}").execute(&tx).await?;
/// state.jobs.enqueue_in(&tx, Reconcile { account_id }).await?;
/// tx.commit().await?;
/// ```
///
/// A function that takes `&DatabaseTransaction` takes `&tx` too, by deref; the scope does not go
/// with it, so a job enqueued there runs without it (with a tenant, the enqueue refuses).
pub struct ScopedTransaction {
    tx: DatabaseTransaction,
    scope: Scope,
}

impl ScopedTransaction {
    pub(crate) fn new(tx: DatabaseTransaction, scope: Scope) -> Self {
        Self { tx, scope }
    }

    /// The scope the transaction was opened with.
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub async fn commit(self) -> Result<(), DbErr> {
        self.tx.commit().await
    }

    pub async fn rollback(self) -> Result<(), DbErr> {
        self.tx.rollback().await
    }

    /// The sea-orm transaction, without the scope.
    pub fn into_inner(self) -> DatabaseTransaction {
        self.tx
    }
}

impl Deref for ScopedTransaction {
    type Target = DatabaseTransaction;

    fn deref(&self) -> &DatabaseTransaction {
        &self.tx
    }
}

impl std::fmt::Debug for ScopedTransaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopedTransaction")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl ConnectionTrait for ScopedTransaction {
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

impl StreamTrait for ScopedTransaction {
    type Stream<'a> = <DatabaseTransaction as StreamTrait>::Stream<'a>;

    fn stream<'a>(
        &'a self,
        stmt: Statement,
    ) -> Pin<Box<dyn Future<Output = Result<Self::Stream<'a>, DbErr>> + 'a + Send>> {
        self.tx.stream(stmt)
    }
}

#[async_trait::async_trait]
impl TransactionTrait for ScopedTransaction {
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
