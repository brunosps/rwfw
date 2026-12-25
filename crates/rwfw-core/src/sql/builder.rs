//! The [`Sql`] that `sql!` builds: text and bind parameters, numbered for the backend when it
//! runs. The guide is `docs/SQL.md`.

use std::collections::{BTreeSet, HashSet};
use std::fmt;

use chrono::{DateTime, Utc};

use sea_orm::{
    ConnectionTrait, DatabaseBackend, DbErr, FromQueryResult, QueryResult, Statement, Value,
};

/// What a `NOT IN` with an empty list would return: no row, where every row is right.
const EMPTY_NOT_IN: &str = "sql!: the list after NOT IN is empty, so every row would be left \
                            out; check for an empty list before the query";

/// Raw SQL with its bind parameters, as [`sql!`](crate::sql!) builds it.
///
/// ```ignore
/// use rwfw_core::sql;
///
/// let mut filter = sql!("account_id = {account}");
/// if let Some(since) = &since {
///     filter.push(sql!(" AND created_at >= {since}"));
/// }
/// let rows = sql!("SELECT id, kind FROM audit_events WHERE {filter}").all(&db).await?;
/// ```
///
/// The placeholders are numbered when it runs, `$1..$N` on Postgres and `?` on SQLite, so the
/// same `Sql` runs on both, and a nested `Sql` keeps its parameters in place.
#[derive(Clone, Default)]
pub struct Sql {
    parts: Vec<Part>,
}

#[derive(Clone)]
enum Part {
    Text(&'static str),
    Param(Value),
    List {
        values: Vec<Value>,
        negated: bool,
    },
    /// A time for a timestamp column: `timestamptz` on Postgres, the text of `now_iso()` on
    /// SQLite.
    Time(DateTime<Utc>),
    /// A table or column name in double quotes, each dotted part on its own: the test harness
    /// names tables it learns when it runs, and [`Sql::ident`] the names the app declares.
    Identifier(String),
}

impl Sql {
    /// An empty `Sql`, to [`push`](Self::push) onto.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether it has no text and no parameter.
    pub fn is_empty(&self) -> bool {
        self.parts
            .iter()
            .all(|part| matches!(part, Part::Text(text) if text.is_empty()))
    }

    /// A time for a timestamp column, as a parameter: `{at}` in `sql!`. Postgres gets a
    /// `timestamptz`, which a text parameter is not; SQLite gets the text the framework stores
    /// there (RFC 3339, milliseconds, `+00:00`, as `now_iso()`), so it compares as text with the
    /// rows already there. A column that is `TEXT` on Postgres too takes `now_iso()` instead.
    ///
    /// ```ignore
    /// let expires_at = Sql::time(clock::now() + Duration::hours(1));
    /// sql!("UPDATE auth_sessions SET expires_at = {expires_at} WHERE id = {id}")
    /// ```
    pub fn time(at: DateTime<Utc>) -> Sql {
        Sql {
            parts: vec![Part::Time(at)],
        }
    }

    /// [`Sql::time`] of now, by [`crate::clock::now`], which a test can move.
    pub fn now() -> Sql {
        Sql::time(crate::clock::now())
    }

    /// `name` as a quoted identifier, `"schema"."table"`: a name the framework learns when it
    /// runs, such as the table a test asserts on. A quote inside is doubled, so the name cannot
    /// end the identifier.
    #[cfg(feature = "testing")]
    pub(crate) fn identifier(name: &str) -> Sql {
        let quoted = name
            .split('.')
            .map(|part| format!("\"{}\"", part.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(".");
        Sql {
            parts: vec![Part::Identifier(quoted)],
        }
    }

    /// `name` as a quoted identifier, `"schema"."table"`, for a table or a column the code
    /// declares, such as the columns of `authz::Memberships`. The name is
    /// `[A-Za-z_][A-Za-z0-9_]*`, with an optional `schema.` before it ([`Sql::is_ident`]); it
    /// panics on another, which is a programming error.
    pub fn ident(name: &'static str) -> Sql {
        assert!(
            Sql::is_ident(name),
            "Sql::ident({name:?}): a name is [A-Za-z_][A-Za-z0-9_]*, with an optional `schema.`"
        );
        let quoted = name
            .split('.')
            .map(|part| format!("\"{part}\""))
            .collect::<Vec<_>>()
            .join(".");
        Sql {
            parts: vec![Part::Identifier(quoted)],
        }
    }

    /// Whether `name` is a name [`Sql::ident`] takes.
    pub fn is_ident(name: &str) -> bool {
        fn part(part: &str) -> bool {
            let mut chars = part.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        match name.split_once('.') {
            Some((schema, table)) => part(schema) && part(table),
            None => part(name),
        }
    }

    /// Add `other`, text and parameters, at the end.
    pub fn push(&mut self, other: Sql) -> &mut Self {
        self.parts.extend(other.parts);
        self
    }

    /// `parts` one after the other, with `separator` between them:
    /// `Sql::join(conditions, " AND ")`. Empty when there are none.
    pub fn join(parts: impl IntoIterator<Item = Sql>, separator: &'static str) -> Sql {
        let mut joined = Sql::new();
        for (index, part) in parts.into_iter().enumerate() {
            if index > 0 {
                joined.parts.push(Part::Text(separator));
            }
            joined.push(part);
        }
        joined
    }

    /// The sea-orm `Statement` for `backend`, for what still takes one (`find_by_statement`).
    /// Fails only for a `NOT IN` with an empty list.
    pub fn statement(&self, backend: DatabaseBackend) -> Result<Statement, DbErr> {
        let (sql, values) = self.render(backend, true)?;
        Ok(Statement::from_sql_and_values(backend, sql, values))
    }

    /// Run it and return how many rows changed.
    pub async fn execute(&self, db: &impl ConnectionTrait) -> Result<u64, DbErr> {
        let statement = self.statement(db.get_database_backend())?;
        Ok(db.execute(statement).await?.rows_affected())
    }

    /// The first row, if there is one.
    pub async fn optional(&self, db: &impl ConnectionTrait) -> Result<Option<QueryResult>, DbErr> {
        let statement = self.statement(db.get_database_backend())?;
        db.query_one(statement).await
    }

    /// The first row; `DbErr::RecordNotFound` when there is none.
    pub async fn one(&self, db: &impl ConnectionTrait) -> Result<QueryResult, DbErr> {
        self.optional(db).await?.ok_or_else(|| {
            DbErr::RecordNotFound(format!("sql! found no row for: {}", self.describe()))
        })
    }

    /// Every row.
    pub async fn all(&self, db: &impl ConnectionTrait) -> Result<Vec<QueryResult>, DbErr> {
        let statement = self.statement(db.get_database_backend())?;
        db.query_all(statement).await
    }

    /// The first row, read into `T` (`#[derive(FromQueryResult)]`), if there is one.
    pub async fn optional_as<T: FromQueryResult>(
        &self,
        db: &impl ConnectionTrait,
    ) -> Result<Option<T>, DbErr> {
        self.optional(db)
            .await?
            .map(|row| T::from_query_result(&row, ""))
            .transpose()
    }

    /// The first row, read into `T`; `DbErr::RecordNotFound` when there is none.
    pub async fn one_as<T: FromQueryResult>(&self, db: &impl ConnectionTrait) -> Result<T, DbErr> {
        T::from_query_result(&self.one(db).await?, "")
    }

    /// Every row, read into `T`.
    pub async fn all_as<T: FromQueryResult>(
        &self,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<T>, DbErr> {
        self.all(db)
            .await?
            .iter()
            .map(|row| T::from_query_result(row, ""))
            .collect()
    }

    /// The SQL with Postgres placeholders and the number of parameters, never their values,
    /// which may be secrets.
    fn describe(&self) -> String {
        let (sql, values) = self
            .render(DatabaseBackend::Postgres, false)
            .expect("rendering without the NOT IN check cannot fail");
        let count = values.len();
        let noun = if count == 1 {
            "parameter"
        } else {
            "parameters"
        };
        format!("{} ({count} {noun})", sql.trim())
    }

    fn render(
        &self,
        backend: DatabaseBackend,
        check_not_in: bool,
    ) -> Result<(String, Vec<Value>), DbErr> {
        let mut sql = String::new();
        let mut values = Vec::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => sql.push_str(text),
                Part::Identifier(name) => sql.push_str(name),
                Part::Param(value) => {
                    values.push(value.clone());
                    sql.push_str(&super::placeholder(backend, values.len()));
                }
                Part::Time(at) => {
                    values.push(match backend {
                        DatabaseBackend::Sqlite => super::iso(*at).into(),
                        _ => (*at).into(),
                    });
                    sql.push_str(&super::placeholder(backend, values.len()));
                }
                Part::List {
                    values: items,
                    negated,
                } => {
                    if items.is_empty() {
                        if *negated && check_not_in {
                            return Err(DbErr::Custom(EMPTY_NOT_IN.to_string()));
                        }
                        sql.push_str("NULL");
                    }
                    for (index, item) in items.iter().enumerate() {
                        if index > 0 {
                            sql.push_str(", ");
                        }
                        values.push(item.clone());
                        sql.push_str(&super::placeholder(backend, values.len()));
                    }
                }
            }
        }
        Ok((sql, values))
    }

    #[doc(hidden)]
    pub fn __text(&mut self, text: &'static str) {
        self.parts.push(Part::Text(text));
    }

    #[doc(hidden)]
    pub fn __raw(&mut self, text: impl __macro::StaticText) {
        self.parts.push(Part::Text(text.text()));
    }
}

impl fmt::Debug for Sql {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Sql").field(&self.describe()).finish()
    }
}

/// Not public API: what `sql!` expands to. A capture is a method call, so a reference (`&Uuid`)
/// works as the value does.
#[doc(hidden)]
pub mod __macro {
    use super::*;

    /// `{name}` with a value: a bind parameter.
    pub trait SqlValue {
        fn __rwfw_sql_arg(&self, sql: &mut Sql);
    }

    impl<T: Clone + Into<Value>> SqlValue for T {
        fn __rwfw_sql_arg(&self, sql: &mut Sql) {
            sql.parts.push(Part::Param(self.clone().into()));
        }
    }

    /// `{name}` with a `Sql`: its text and parameters, in place. `Sql` is not a `Value`, so a
    /// capture is never both.
    pub trait SqlFragment {
        fn __rwfw_sql_arg(&self, sql: &mut Sql);
    }

    impl SqlFragment for Sql {
        fn __rwfw_sql_arg(&self, sql: &mut Sql) {
            sql.parts.extend(self.parts.iter().cloned());
        }
    }

    /// `{name:list}`: one parameter per item. A slice covers `Vec` and arrays.
    pub trait SqlList {
        fn __rwfw_sql_list(&self, sql: &mut Sql, negated: bool);
    }

    fn list<'a, V: Clone + Into<Value> + 'a>(
        items: impl IntoIterator<Item = &'a V>,
        sql: &mut Sql,
        negated: bool,
    ) {
        let values = items.into_iter().map(|item| item.clone().into()).collect();
        sql.parts.push(Part::List { values, negated });
    }

    impl<V: Clone + Into<Value>> SqlList for [V] {
        fn __rwfw_sql_list(&self, sql: &mut Sql, negated: bool) {
            list(self, sql, negated);
        }
    }

    impl<V: Clone + Into<Value>, S> SqlList for HashSet<V, S> {
        fn __rwfw_sql_list(&self, sql: &mut Sql, negated: bool) {
            list(self, sql, negated);
        }
    }

    impl<V: Clone + Into<Value>> SqlList for BTreeSet<V> {
        fn __rwfw_sql_list(&self, sql: &mut Sql, negated: bool) {
            list(self, sql, negated);
        }
    }

    /// `{name:raw}`: text known when the code compiles.
    #[diagnostic::on_unimplemented(
        message = "`:raw` takes a `&'static str`, text known when the code compiles, not `{Self}`",
        label = "not a `&'static str`",
        note = "to send this value as a bind parameter, drop the `:raw`"
    )]
    pub trait StaticText {
        fn text(self) -> &'static str;
    }

    impl StaticText for &'static str {
        fn text(self) -> &'static str {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql;

    #[test]
    fn an_ident_is_quoted_part_by_part() {
        let sql = Sql::ident("app.project_roles");
        let (text, values) = sql.render(DatabaseBackend::Postgres, true).unwrap();
        assert_eq!(text, "\"app\".\"project_roles\"");
        assert!(values.is_empty());
        assert!(Sql::is_ident("_x1"));
        for bad in ["", "1x", "a.b.c", "a-b", "a\"b", "a b", ".a", "a."] {
            assert!(!Sql::is_ident(bad), "{bad:?}");
        }
    }

    fn rendered(sql: &Sql, backend: DatabaseBackend) -> (String, usize) {
        let (text, values) = sql.render(backend, true).unwrap();
        (text, values.len())
    }

    #[test]
    fn placeholders_are_numbered_for_the_backend() {
        let id = 7_i64;
        let name = String::from("a");
        let query = sql!("SELECT * FROM t WHERE id = {id} AND name = {name}");
        assert_eq!(
            rendered(&query, DatabaseBackend::Postgres),
            ("SELECT * FROM t WHERE id = $1 AND name = $2".into(), 2)
        );
        assert_eq!(
            rendered(&query, DatabaseBackend::Sqlite),
            ("SELECT * FROM t WHERE id = ? AND name = ?".into(), 2)
        );
        // `name` was only borrowed.
        assert_eq!(name, "a");
    }

    #[test]
    fn nested_pushed_and_joined_parts_keep_their_order() {
        let account = 1_i64;
        let since = "2026-12-09";
        let kinds = ["a", "b"];
        let mut filter = sql!("account_id = {account}");
        filter.push(sql!(" AND created_at >= {since}"));
        let conditions = Sql::join(
            [sql!("kind IN ({kinds:list})"), sql!("deleted = {account}")],
            " OR ",
        );
        const TABLE: &str = "audit_events";
        let query =
            sql!("SELECT * FROM {TABLE:raw} WHERE {filter} AND ({conditions}) LIMIT {account}");
        assert_eq!(
            rendered(&query, DatabaseBackend::Postgres),
            (
                "SELECT * FROM audit_events WHERE account_id = $1 AND created_at >= $2 \
                 AND (kind IN ($3, $4) OR deleted = $5) LIMIT $6"
                    .into(),
                6
            )
        );
        assert!(Sql::join(Vec::new(), " AND ").is_empty());
        assert!(!filter.is_empty());
    }

    #[test]
    fn lists_and_braces() {
        let none: Vec<i64> = Vec::new();
        let one = [5_i64];
        assert_eq!(
            rendered(
                &sql!("x IN ({none:list}) AND y IN ({one:list})"),
                DatabaseBackend::Sqlite
            ),
            ("x IN (NULL) AND y IN (?)".into(), 1)
        );
        let error = sql!("x NOT IN ({none:list})")
            .statement(DatabaseBackend::Postgres)
            .unwrap_err();
        assert!(
            error.to_string().contains("the list after NOT IN is empty"),
            "{error}"
        );
        assert_eq!(
            rendered(&sql!("SELECT '{{}}'::jsonb"), DatabaseBackend::Postgres).0,
            "SELECT '{}'::jsonb"
        );
    }

    #[test]
    fn debug_shows_the_sql_and_not_the_values() {
        let password = "hunter2";
        let query = sql!("UPDATE users SET password = {password} WHERE id = {password}");
        let shown = format!("{query:?}");
        assert_eq!(
            shown,
            "Sql(\"UPDATE users SET password = $1 WHERE id = $2 (2 parameters)\")"
        );
        assert!(!shown.contains("hunter2"));
    }
}
