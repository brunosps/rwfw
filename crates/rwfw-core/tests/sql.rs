//! R16: `sql!` on the database of each test: values go as bind parameters and come back the
//! same, text that is not a value goes in only as `&'static str`, and the parts of a query keep
//! their parameters. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use axum::Router;
use chrono::{DateTime, TimeZone, Utc};
use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::TestApp;
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, FromQueryResult, TransactionTrait};
use uuid::Uuid;

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = run_pending_migrations(&db, &[]).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::boot(build_router, run_migrations).await
}

/// A table with a column of each kind, typed for the backend.
async fn create_values_table(db: &impl ConnectionTrait) {
    let postgres = db.get_database_backend() == DatabaseBackend::Postgres;
    let (uuid, flag, time, json): (&'static str, &'static str, &'static str, &'static str) =
        if postgres {
            ("UUID", "BOOLEAN", "TIMESTAMPTZ", "JSONB")
        } else {
            ("BLOB", "INTEGER", "TEXT", "TEXT")
        };
    sql!(
        "CREATE TABLE sq_values (
            label TEXT NOT NULL,
            amount BIGINT NOT NULL,
            active {flag:raw} NOT NULL,
            ref_id {uuid:raw} NOT NULL,
            at {time:raw} NOT NULL,
            data {json:raw} NOT NULL,
            note TEXT
        )"
    )
    .execute(db)
    .await
    .unwrap();
}

#[derive(Debug, FromQueryResult)]
struct Row {
    label: String,
    amount: i64,
    active: bool,
    ref_id: Uuid,
    at: DateTime<Utc>,
    data: serde_json::Value,
    note: Option<String>,
}

async fn insert(
    db: &impl ConnectionTrait,
    label: &str,
    amount: i64,
    note: Option<&str>,
) -> Result<u64, DbErr> {
    let active = amount % 2 == 0;
    let ref_id = Uuid::from_u128(amount as u128);
    let at = Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap();
    let data = serde_json::json!({ "amount": amount, "tags": ["a", "b"] });
    sql!(
        "INSERT INTO sq_values (label, amount, active, ref_id, at, data, note)
         VALUES ({label}, {amount}, {active}, {ref_id}, {at}, {data}, {note})"
    )
    .execute(db)
    .await
}

async fn labels(db: &impl ConnectionTrait, query: Sql) -> Vec<String> {
    query
        .all(db)
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get("", "label").unwrap())
        .collect()
}

#[rwfw_macros::test(app = app)]
async fn each_kind_of_value_goes_and_comes_back(app: TestApp) {
    let db = app.db();
    create_values_table(db).await;
    assert_eq!(insert(db, "first", 2, Some("a note")).await.unwrap(), 1);
    insert(db, "second", 3, None).await.unwrap();

    let label = "first";
    let first: Row = sql!("SELECT * FROM sq_values WHERE label = {label}")
        .one_as(db)
        .await
        .unwrap();
    assert_eq!(first.label, "first");
    assert_eq!(first.amount, 2);
    assert!(first.active);
    assert_eq!(first.ref_id, Uuid::from_u128(2));
    assert_eq!(
        first.at,
        Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap()
    );
    assert_eq!(first.data["tags"][1], "b");
    assert_eq!(first.note.as_deref(), Some("a note"));

    // A reference and an `Option` that is `None`, captured as they are.
    let id = &Uuid::from_u128(3);
    let second: Row = sql!("SELECT * FROM sq_values WHERE ref_id = {id}")
        .one_as(db)
        .await
        .unwrap();
    assert_eq!(second.note, None);
    assert!(!second.active);
}

#[rwfw_macros::test(app = app)]
async fn a_value_never_becomes_sql(app: TestApp) {
    let db = app.db();
    create_values_table(db).await;
    let attack = "x'); DROP TABLE sq_values; --";
    insert(db, attack, 1, None).await.unwrap();

    let row = sql!("SELECT label FROM sq_values WHERE label = {attack}")
        .one(db)
        .await
        .unwrap();
    assert_eq!(row.try_get::<String>("", "label").unwrap(), attack);
    let count = sql!("SELECT COUNT(*) AS n FROM sq_values")
        .one(db)
        .await
        .unwrap();
    assert_eq!(count.try_get::<i64>("", "n").unwrap(), 1);
}

#[rwfw_macros::test(app = app)]
async fn raw_text_and_optional_conditions(app: TestApp) {
    let db = app.db();
    create_values_table(db).await;
    for (label, amount) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
        insert(db, label, amount, None).await.unwrap();
    }

    const TABLE: &str = "sq_values";
    let order = |descending: bool| -> &'static str { if descending { "DESC" } else { "ASC" } };
    let direction = order(true);
    assert_eq!(
        labels(
            db,
            sql!("SELECT label FROM {TABLE:raw} ORDER BY amount {direction:raw}")
        )
        .await,
        ["d", "c", "b", "a"]
    );

    // No condition, one, several: the parameters stay numbered.
    let filtered = |min: Option<i64>, active: Option<bool>| {
        let mut conditions = Vec::new();
        if let Some(min) = min {
            conditions.push(sql!("amount >= {min}"));
        }
        if let Some(active) = active {
            conditions.push(sql!("active = {active}"));
        }
        let mut query = sql!("SELECT label FROM sq_values");
        if !conditions.is_empty() {
            let conditions = Sql::join(conditions, " AND ");
            query.push(sql!(" WHERE {conditions}"));
        }
        query.push(sql!(" ORDER BY amount"));
        query
    };
    assert_eq!(labels(db, filtered(None, None)).await, ["a", "b", "c", "d"]);
    assert_eq!(labels(db, filtered(Some(3), None)).await, ["c", "d"]);
    assert_eq!(labels(db, filtered(Some(2), Some(true))).await, ["b", "d"]);
}

#[rwfw_macros::test(app = app)]
async fn lists_of_any_length(app: TestApp) {
    let db = app.db();
    create_values_table(db).await;
    for (label, amount) in [("a", 1), ("b", 2), ("c", 3)] {
        insert(db, label, amount, None).await.unwrap();
    }
    let none: Vec<i64> = Vec::new();
    let one = [2_i64];
    let three = [1_i64, 2, 3];
    let by = |query: Sql| labels(db, query);

    assert!(
        by(sql!(
            "SELECT label FROM sq_values WHERE amount IN ({none:list})"
        ))
        .await
        .is_empty()
    );
    assert_eq!(
        by(sql!(
            "SELECT label FROM sq_values WHERE amount IN ({one:list})"
        ))
        .await,
        ["b"]
    );
    assert_eq!(
        by(sql!(
            "SELECT label FROM sq_values WHERE amount IN ({three:list}) ORDER BY label"
        ))
        .await,
        ["a", "b", "c"]
    );
    assert_eq!(
        by(sql!(
            "SELECT label FROM sq_values WHERE amount NOT IN ({one:list}) ORDER BY label"
        ))
        .await,
        ["a", "c"]
    );
    // On Postgres a `Vec` is an array, for `= ANY(..)`. Without the feature it is not a value.
    #[cfg(feature = "postgres")]
    if db.get_database_backend() == DatabaseBackend::Postgres {
        let names = vec!["a".to_string(), "c".to_string()];
        assert_eq!(
            by(sql!(
                "SELECT label FROM sq_values WHERE label = ANY({names}) ORDER BY label"
            ))
            .await,
            ["a", "c"]
        );
    }
    let error = sql!("SELECT label FROM sq_values WHERE amount NOT IN ({none:list})")
        .all(db)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("the list after NOT IN is empty"),
        "{error}"
    );
}

#[rwfw_macros::test(app = app)]
async fn one_optional_and_all(app: TestApp) {
    let db = app.db();
    create_values_table(db).await;
    insert(db, "a", 1, None).await.unwrap();
    let missing = "nobody";

    let query = sql!("SELECT label FROM sq_values WHERE label = {missing}");
    assert!(query.optional(db).await.unwrap().is_none());
    assert!(query.all(db).await.unwrap().is_empty());
    assert!(query.optional_as::<Row>(db).await.unwrap().is_none());
    let error = query.one(db).await.unwrap_err();
    assert!(matches!(error, DbErr::RecordNotFound(_)), "{error:?}");
    let message = error.to_string();
    assert!(
        message.contains(
            "sql! found no row for: SELECT label FROM sq_values WHERE label = $1 (1 parameter)"
        ),
        "{message}"
    );
    assert!(!message.contains("nobody"), "{message}");

    let changed = sql!("UPDATE sq_values SET note = {missing}")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(changed, 1);
    let rows: Vec<Row> = sql!("SELECT * FROM sq_values").all_as(db).await.unwrap();
    assert_eq!(rows[0].note.as_deref(), Some("nobody"));
}

#[rwfw_macros::test(app = app)]
async fn in_a_transaction(app: TestApp) {
    let db = app.db();
    create_values_table(db).await;

    let txn = db.begin().await.unwrap();
    insert(&txn, "kept", 1, None).await.unwrap();
    txn.commit().await.unwrap();

    let txn = db.begin().await.unwrap();
    insert(&txn, "undone", 2, None).await.unwrap();
    let seen = labels(&txn, sql!("SELECT label FROM sq_values ORDER BY label")).await;
    assert_eq!(seen, ["kept", "undone"]);
    txn.rollback().await.unwrap();

    assert_eq!(
        labels(db, sql!("SELECT label FROM sq_values")).await,
        ["kept"]
    );
}
