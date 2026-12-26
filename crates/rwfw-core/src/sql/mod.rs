//! Backend-aware SQL helpers shared by the migration ledger and raw-SQL call
//! sites. One code path serves both Postgres and SQLite, chosen at runtime from
//! `db.get_database_backend()`.
//!
//! Table names are uniform across backends (prefixed, e.g. `auth_users`,
//! `rwfw_migrations`) so SeaORM entities — whose `table_name` is fixed at
//! compile time — work unchanged on both. The helpers here cover the few places
//! that still genuinely differ: placeholders, boolean literals, case-insensitive
//! matching, and `NOW()`.
//!
//! Raw SQL with values goes through [`sql!`](crate::sql!), which builds a [`Sql`]: the values
//! go as bind parameters, numbered for the backend when it runs (`docs/SQL.md`).

mod builder;

#[doc(hidden)]
pub use builder::__macro;
pub use builder::Sql;
/// The macro again, so `use rwfw_core::sql::{Sql, sql};` brings both. (`use rwfw_core::sql;` does
/// too; `use rwfw_core::sql::{self, ..}` brings the module only.)
pub use rwfw_macros::sql;

use sea_orm::DatabaseBackend;

/// A timestamp column as read: `timestamptz` on Postgres, the RFC 3339 text of [`Sql::time`] on
/// SQLite.
pub fn get_time(
    row: &sea_orm::QueryResult,
    column: &str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, sea_orm::DbErr> {
    crate::jobs::driver::get_time(row, column)
}

/// [`get_time`] of a column that is never `NULL`.
pub(crate) fn time_of(
    row: &sea_orm::QueryResult,
    column: &str,
) -> Result<chrono::DateTime<chrono::Utc>, sea_orm::DbErr> {
    get_time(row, column)?.ok_or_else(|| sea_orm::DbErr::Custom(format!("`{column}` is NULL")))
}

/// A boolean column, or a boolean expression, as read: `bool` on Postgres, an integer on SQLite.
pub fn get_bool(row: &sea_orm::QueryResult, column: &str) -> Result<bool, sea_orm::DbErr> {
    crate::services::get_bool(row, column)
}

/// Bind-parameter placeholder: `$N` on Postgres, `?` on SQLite/MySQL.
pub fn placeholder(backend: DatabaseBackend, n: usize) -> String {
    match backend {
        DatabaseBackend::Postgres => format!("${n}"),
        _ => "?".to_string(),
    }
}

/// Boolean literal: `TRUE`/`FALSE` on Postgres, `1`/`0` on SQLite.
pub fn bool_literal(backend: DatabaseBackend, value: bool) -> &'static str {
    match (backend, value) {
        (DatabaseBackend::Sqlite, true) => "1",
        (DatabaseBackend::Sqlite, false) => "0",
        (_, true) => "TRUE",
        (_, false) => "FALSE",
    }
}

/// ISO-8601 (RFC3339, millisecond precision, `+00:00` offset) timestamp literal
/// for "now". Replaces `NOW()` by computing in Rust so one SQL string works on
/// both backends. Postgres parses it into TIMESTAMPTZ; SQLite stores the TEXT
/// and compares it lexically (the fixed-width UTC form is lexically monotonic).
///
/// The `+00:00` offset (not `Z`) matches what SeaORM/sqlx-sqlite writes and
/// parses for `DateTimeWithTimeZone` columns, so values written here via raw SQL
/// round-trip through the ORM (e.g. reading `auth_users` seeded by raw SQL).
///
/// The time is [`crate::clock::now`], which a test can move.
pub fn now_iso() -> String {
    iso(crate::clock::now())
}

/// ISO-8601 timestamp `seconds` in the future. Replaces `NOW() + INTERVAL`.
pub fn now_plus_seconds_iso(seconds: i64) -> String {
    iso(crate::clock::now() + chrono::Duration::seconds(seconds))
}

/// The text of `at` as the framework stores time in SQLite: RFC 3339, milliseconds, `+00:00`.
pub(crate) fn iso(at: chrono::DateTime<chrono::Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

/// Render a UUID as a SQL literal for the active backend.
///
/// Postgres uses the hyphenated text form (`'xxxx-...'`, cast to `uuid`).
/// SQLite uses a 16-byte blob literal (`X'..'`) to match how SeaORM stores
/// `Uuid` columns there (sqlx-sqlite encodes `Uuid` as a BLOB). Without this,
/// raw-SQL text UUIDs and ORM-written blob UUIDs would not compare equal, so
/// foreign keys and joins between the two would silently fail.
///
/// In [`sql!`](crate::sql!) a `Uuid` goes as a parameter, which needs none of this.
pub fn uuid_literal(backend: DatabaseBackend, id: uuid::Uuid) -> String {
    match backend {
        DatabaseBackend::Sqlite => format!("X'{}'", id.simple()),
        _ => format!("'{id}'"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholders_are_backend_specific() {
        use super::placeholder;
        use sea_orm::DatabaseBackend;
        assert_eq!(placeholder(DatabaseBackend::Postgres, 1), "$1");
        assert_eq!(placeholder(DatabaseBackend::Postgres, 3), "$3");
        assert_eq!(placeholder(DatabaseBackend::Sqlite, 1), "?");
    }
}
