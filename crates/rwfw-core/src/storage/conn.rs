//! The connections `claim_in` and `delete_in` go through.

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DatabaseTransaction};

use crate::scope::{ScopedDb, ScopedTransaction};

mod sealed {
    pub trait Sealed {}
}

/// A connection the storage claims and deletes through: the [`ScopedDb`], a transaction
/// (`db.begin()`, a [`ScopedTransaction`], a listener's `EventDb`), the `DatabaseConnection`,
/// or a reference to one.
#[diagnostic::on_unimplemented(
    message = "the storage does not claim nor delete through `{Self}`",
    note = "use the ScopedDb, a transaction (db.begin()), a ScopedTransaction or the \
            DatabaseConnection (state.db)"
)]
pub trait StorageConnection: sealed::Sealed + Send + Sync {
    #[doc(hidden)]
    type Conn: ConnectionTrait + Send + Sync;
    #[doc(hidden)]
    fn __connection(&self) -> &Self::Conn;
    /// Whether a statement through it waits for a commit: a transaction, or the `ScopedDb` on
    /// Postgres (the request's transaction). The pool, and the `ScopedDb` on SQLite, commit
    /// each statement on its own.
    #[doc(hidden)]
    fn __in_transaction(&self) -> bool;
}

impl sealed::Sealed for ScopedDb {}
impl StorageConnection for ScopedDb {
    type Conn = ScopedDb;
    fn __connection(&self) -> &ScopedDb {
        self
    }
    fn __in_transaction(&self) -> bool {
        self.get_database_backend() != DatabaseBackend::Sqlite
    }
}

impl sealed::Sealed for ScopedTransaction {}
impl StorageConnection for ScopedTransaction {
    type Conn = ScopedTransaction;
    fn __connection(&self) -> &ScopedTransaction {
        self
    }
    fn __in_transaction(&self) -> bool {
        true
    }
}

impl sealed::Sealed for DatabaseTransaction {}
impl StorageConnection for DatabaseTransaction {
    type Conn = DatabaseTransaction;
    fn __connection(&self) -> &DatabaseTransaction {
        self
    }
    fn __in_transaction(&self) -> bool {
        true
    }
}

impl sealed::Sealed for DatabaseConnection {}
impl StorageConnection for DatabaseConnection {
    type Conn = DatabaseConnection;
    fn __connection(&self) -> &DatabaseConnection {
        self
    }
    fn __in_transaction(&self) -> bool {
        false
    }
}

impl sealed::Sealed for crate::events::EventDb {}
impl StorageConnection for crate::events::EventDb {
    type Conn = DatabaseTransaction;
    fn __connection(&self) -> &DatabaseTransaction {
        self.__transaction()
    }
    fn __in_transaction(&self) -> bool {
        true
    }
}

impl<T: StorageConnection + ?Sized> sealed::Sealed for &T {}
impl<T: StorageConnection + ?Sized> StorageConnection for &T {
    type Conn = T::Conn;
    fn __connection(&self) -> &T::Conn {
        (**self).__connection()
    }
    fn __in_transaction(&self) -> bool {
        (**self).__in_transaction()
    }
}
