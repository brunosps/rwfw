//! What a database error is, by its SQLSTATE.
//!
//! Postgres writes the text of an error in the language of its `lc_messages`, which a server
//! installed on a system in Portuguese takes from it, and which only a superuser changes. So the
//! text is for whoever reads the log, and is matched only where it is the one thing there is: an
//! error without a SQLSTATE (a `DbErr::Custom`) and SQLite, whose code for a missing table is the
//! one of a syntax error too. Names, as a table's, are in the text in every language.

use sea_orm::{DbErr, RuntimeErr, sqlx};

/// An error of Postgres that shares its SQLSTATE with others. What tells them apart is the
/// function of Postgres's source that raises it, which goes in the error and is not translated.
struct Raised {
    code: &'static str,
    routine: &'static str,
    /// What the text has in English.
    english: &'static str,
}

const ROW_SECURITY: Raised = Raised {
    code: "42501",
    routine: "ExecWithCheckOptions",
    english: "violates row-level security policy",
};
const NO_GRANT: Raised = Raised {
    code: "42501",
    routine: "aclcheck_error",
    english: "permission denied for ",
};
const SET_ROLE: Raised = Raised {
    code: "42501",
    routine: "call_string_check_hook",
    english: "permission denied to set role",
};
const QUEUE_FULL: Raised = Raised {
    code: "54000",
    routine: "PreCommit_Notify",
    english: "too many notifications in the NOTIFY queue",
};

impl Raised {
    /// The text in English still counts beside the routine, which another version of Postgres
    /// may have renamed.
    fn is(&self, error: &DbErr) -> bool {
        let english = || error.to_string().contains(self.english);
        match postgres_code(error) {
            Some(code) => code == self.code && (routine(error) == Some(self.routine) || english()),
            None => english(),
        }
    }
}

fn database(error: &DbErr) -> Option<&(dyn sqlx::error::DatabaseError + 'static)> {
    match error {
        DbErr::Conn(RuntimeErr::SqlxError(sqlx::Error::Database(database)))
        | DbErr::Exec(RuntimeErr::SqlxError(sqlx::Error::Database(database)))
        | DbErr::Query(RuntimeErr::SqlxError(sqlx::Error::Database(database))) => {
            Some(database.as_ref())
        }
        _ => None,
    }
}

/// The SQLSTATE of a database error (Postgres), or SQLite's extended code.
pub(crate) fn sqlstate(error: &DbErr) -> Option<String> {
    database(error)?.code().map(|code| code.to_string())
}

/// The SQLSTATE, of five characters. SQLite's codes are numbers of up to four.
fn postgres_code(error: &DbErr) -> Option<String> {
    sqlstate(error).filter(|code| code.len() == 5)
}

/// The function of Postgres's source that raised the error.
#[cfg(feature = "postgres")]
fn routine(error: &DbErr) -> Option<&str> {
    database(error)?
        .try_downcast_ref::<sqlx::postgres::PgDatabaseError>()?
        .routine()
}

#[cfg(not(feature = "postgres"))]
fn routine(_error: &DbErr) -> Option<&str> {
    None
}

/// Something `migrate` makes is not there, and the error names it: a table whose name has `name`
/// in it, a column of one, a function. A statement finds this on a database without the migrations.
pub(crate) fn is_missing(error: &DbErr, name: &str) -> bool {
    let text = error.to_string();
    let undefined = match postgres_code(error) {
        // undefined_table, _column, _function and _object, and invalid_schema_name.
        Some(code) => matches!(
            code.as_str(),
            "42P01" | "42703" | "42883" | "42704" | "3F000"
        ),
        None => text.contains("does not exist") || text.contains("no such table"),
    };
    undefined && text.contains(name)
}

/// A column is not there: 42703, or SQLite's "no such column" and "has no column".
pub(crate) fn is_missing_column(error: &DbErr) -> bool {
    match postgres_code(error) {
        Some(code) => code == "42703",
        None => {
            let text = error.to_string();
            (text.contains("column") && text.contains("does not exist"))
                || text.contains("no such column")
                || text.contains("has no column")
        }
    }
}

/// A deadlock Postgres undid by refusing this statement (40P01).
pub(crate) fn is_deadlock(error: &DbErr) -> bool {
    sqlstate(error).as_deref() == Some("40P01")
}

/// Postgres's refusal of a row by a policy: "new row violates row-level security policy".
pub(crate) fn is_row_security_refusal(error: &DbErr) -> bool {
    ROW_SECURITY.is(error)
}

/// The refusal with `note` at its end. It becomes a `DbErr::Custom`, which has no SQLSTATE: when
/// Postgres did not write in English, the English goes in, and tells the refusal from there on.
pub(crate) fn note_row_security_refusal(error: &DbErr, note: &str) -> DbErr {
    let text = error.to_string();
    let english = ROW_SECURITY.english;
    DbErr::Custom(if text.contains(english) {
        format!("{text} {note}")
    } else {
        format!("new row {english}: {text} {note}")
    })
}

/// The role has no right to do what the statement does: "permission denied for table things", and
/// also "must be owner of table things", which Postgres raises in the same place.
pub(crate) fn is_grant_refusal(error: &DbErr) -> bool {
    NO_GRANT.is(error)
}

/// The login may not act as the role a statement sets: "permission denied to set role".
pub(crate) fn is_set_role_refusal(error: &DbErr) -> bool {
    SET_ROLE.is(error)
}

/// A commit found the queue of notifications full.
pub(crate) fn is_notify_queue_full(error: &DbErr) -> bool {
    QUEUE_FULL.is(error)
}

/// An error as a server answers it, for the tests: its SQLSTATE and its text.
#[cfg(test)]
pub(crate) fn answered(code: &'static str, text: &'static str) -> DbErr {
    DbErr::Query(RuntimeErr::SqlxError(sqlx::Error::Database(Box::new(
        Answer { code, text },
    ))))
}

#[cfg(test)]
#[derive(Debug)]
struct Answer {
    code: &'static str,
    text: &'static str,
}

#[cfg(test)]
impl std::fmt::Display for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text)
    }
}

#[cfg(test)]
impl std::error::Error for Answer {}

#[cfg(test)]
impl sqlx::error::DatabaseError for Answer {
    fn message(&self) -> &str {
        self.text
    }

    fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
        Some(self.code.into())
    }

    fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
        self
    }

    fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
        self
    }

    fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        self
    }

    fn kind(&self) -> sqlx::error::ErrorKind {
        sqlx::error::ErrorKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom(text: &str) -> DbErr {
        DbErr::Custom(text.to_string())
    }

    #[test]
    fn a_missing_table_is_known_in_any_language() {
        let said = [
            answered("42P01", "relation \"public.rwfw_cache\" does not exist"),
            answered("42P01", "relação \"public.rwfw_cache\" não existe"),
            answered("42P01", "la relation « public.rwfw_cache » n'existe pas"),
            answered("1", "no such table: rwfw_cache"),
            custom("relation \"public.rwfw_cache\" does not exist"),
        ];
        for error in &said {
            assert!(is_missing(error, "rwfw_cache"), "{error}");
            assert!(!is_missing(error, "rwfw_jobs"), "{error}");
            assert!(!is_missing_column(error), "{error}");
        }
        for error in [
            answered("40P01", "rwfw_cache: deadlock detected"),
            // The code stands over the text.
            answered("23505", "rwfw_cache does not exist"),
            answered("1", "near \"rwfw_cache\": syntax error"),
            custom("rwfw_cache: connection refused"),
        ] {
            assert!(!is_missing(&error, "rwfw_cache"), "{error}");
        }
    }

    #[test]
    fn a_missing_column_is_known_in_any_language() {
        for error in [
            answered("42703", "column \"waits\" does not exist"),
            answered("42703", "coluna \"waits\" não existe"),
            answered("1", "no such column: waits"),
            answered("1", "table rwfw_jobs has no column named waits"),
            custom("column \"waits\" of relation \"rwfw_jobs\" does not exist"),
        ] {
            assert!(is_missing_column(&error), "{error}");
        }
        assert!(!is_missing_column(&answered(
            "22P02",
            "column does not exist"
        )));
    }

    #[test]
    fn a_deadlock_is_known_in_any_language() {
        assert!(is_deadlock(&answered("40P01", "deadlock detected")));
        assert!(is_deadlock(&answered(
            "40P01",
            "impasse detectado (deadlock)"
        )));
        assert!(!is_deadlock(&answered("40001", "deadlock detected")));
    }

    #[test]
    fn the_refusal_of_a_row_keeps_its_name_when_it_loses_its_code() {
        let english = note_row_security_refusal(
            &custom("new row violates row-level security policy for table \"items\""),
            "(scope: unscoped)",
        );
        assert_eq!(
            english.to_string(),
            "Custom Error: Custom Error: new row violates row-level security policy for table \
             \"items\" (scope: unscoped)"
        );
        let other = note_row_security_refusal(
            &answered("42501", "nova linha viola a política da tabela \"items\""),
            "(scope: unscoped)",
        );
        assert!(is_row_security_refusal(&other), "{other}");
        assert!(other.to_string().ends_with("\"items\" (scope: unscoped)"));
    }

    /// The errors that share a SQLSTATE, as the Postgres of `RWFW_TEST_DATABASE_URL` raises them:
    /// by the code and the routine, so this also passes on a server that does not speak English.
    #[cfg(feature = "postgres")]
    #[tokio::test]
    async fn postgres_raises_each_refusal_where_it_is_looked_for() {
        use sea_orm::{ConnectionTrait, TransactionTrait};

        let Some(url) = std::env::var("RWFW_TEST_DATABASE_URL")
            .ok()
            .filter(|url| url.starts_with("postgres"))
        else {
            return;
        };
        let db = crate::db::connect_url_with(&url, Some(1)).await.unwrap();
        // What is made here goes with the rollback, the role too.
        let refused = async |statement: &str, as_role: bool| {
            let tx = db.begin().await.unwrap();
            tx.execute_unprepared(
                "CREATE ROLE rwfw_refused NOLOGIN; \
                 CREATE TABLE rwfw_refused_open (id int); \
                 ALTER TABLE rwfw_refused_open ENABLE ROW LEVEL SECURITY; \
                 GRANT INSERT ON rwfw_refused_open TO rwfw_refused; \
                 CREATE TABLE rwfw_refused_closed (id int);",
            )
            .await
            .unwrap();
            if as_role {
                tx.execute_unprepared("SET LOCAL SESSION AUTHORIZATION rwfw_refused")
                    .await
                    .unwrap();
            }
            let error = tx.execute_unprepared(statement).await.unwrap_err();
            tx.rollback().await.unwrap();
            error
        };
        let found = |error: &DbErr| {
            (
                sqlstate(error).unwrap_or_default(),
                routine(error).unwrap_or_default().to_string(),
            )
        };
        let wanted = |raised: &Raised| (raised.code.to_string(), raised.routine.to_string());

        let row = refused("INSERT INTO rwfw_refused_open VALUES (1)", true).await;
        assert_eq!(found(&row), wanted(&ROW_SECURITY), "{row}");
        assert!(is_row_security_refusal(&row) && !is_grant_refusal(&row));

        let table = refused("SELECT id FROM rwfw_refused_closed", true).await;
        assert_eq!(found(&table), wanted(&NO_GRANT), "{table}");
        assert!(is_grant_refusal(&table) && !is_row_security_refusal(&table));

        // The same place as the grant: the text alone tells them apart.
        let owner = refused("ALTER TABLE rwfw_refused_closed ADD x int", true).await;
        assert_eq!(found(&owner), wanted(&NO_GRANT), "{owner}");

        let login = "SELECT set_config('role', rolname::text, true) FROM pg_roles \
                     WHERE rolsuper ORDER BY oid LIMIT 1";
        let login = refused(login, true).await;
        assert_eq!(found(&login), wanted(&SET_ROLE), "{login}");
        assert!(is_set_role_refusal(&login) && !is_grant_refusal(&login));

        let missing = refused("SELECT id FROM rwfw_refused_none", false).await;
        assert!(is_missing(&missing, "rwfw_refused_none"), "{missing}");
        let column = refused("SELECT nothing FROM rwfw_refused_open", false).await;
        assert!(is_missing_column(&column), "{column}");
    }
}
