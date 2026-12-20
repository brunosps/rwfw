//! R15: `rwfw migrate status` and `rollback` through the commands the app's binary hands to
//! `rwfw_core::command`, on the app's own modules. SQLite by default, Postgres with
//! `RWFW_TEST_DATABASE_URL`.

use rwfw_core::testing::TestApp;
use sea_orm::ConnectionTrait as _;

async fn command(app: &TestApp, args: &[&str]) -> (anyhow::Result<()>, String) {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let mut out = Vec::new();
    let result = rwfw_core::command::run_with(
        &args,
        app.config(),
        rwfw_app::run_migrations,
        rwfw_app::registered_modules,
        &mut out,
    )
    .await;
    (result, String::from_utf8(out).unwrap())
}

#[rwfw_macros::test]
async fn status_lists_each_migration_of_the_app(app: TestApp) {
    let (result, out) = command(&app, &["migrate:status"]).await;
    result.unwrap();

    let blog: Vec<&str> = out
        .lines()
        .filter(|line| line.starts_with("blog "))
        .collect();
    assert_eq!(blog.len(), 2, "{out}");
    for line in blog {
        let cells: Vec<&str> = line.split_whitespace().collect();
        // Module, version, name, status, batch, down.
        assert_eq!(&cells[3..], ["applied", "1", "yes"], "{line}");
    }
    assert!(!out.contains("pending"), "{out}");
}

#[rwfw_macros::test]
async fn the_first_batch_does_not_roll_back_without_the_downs_of_auth(app: TestApp) {
    // A Postgres template kept from an earlier run gets a newer migration in a batch of its own:
    // put every migration in the first batch, as a database migrated in one deploy has them.
    app.db()
        .execute_unprepared("UPDATE rwfw_migrations SET batch = 1")
        .await
        .unwrap();
    let (result, _) = command(&app, &["migrate:rollback"]).await;
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("auth:202605060000 enable_pgcrypto has no down migration"),
        "{error}"
    );
    assert!(error.contains("Nothing was rolled back."), "{error}");

    // The posts are still there.
    let backend = app.db().get_database_backend();
    app.db()
        .query_one(sea_orm::Statement::from_string(
            backend,
            "SELECT COUNT(*) AS n FROM blog_posts".to_string(),
        ))
        .await
        .unwrap();
}

#[rwfw_macros::test]
async fn migrate_again_has_nothing_to_do(app: TestApp) {
    let (result, out) = command(&app, &["migrate"]).await;
    result.unwrap();
    assert!(out.ends_with("No pending migrations.\n"), "{out}");
}

#[rwfw_macros::test]
async fn the_blog_rolls_back_and_migrates_again(app: TestApp) {
    // Every migration in the first batch (a Postgres template kept from an earlier run has newer
    // ones in batches of their own), then the blog in a batch of its own, as if it came in a later
    // deploy. The order of the modules comes from `inventory`.
    let backend = app.db().get_database_backend();
    app.db()
        .execute_unprepared("UPDATE rwfw_migrations SET batch = 1")
        .await
        .unwrap();
    app.db()
        .execute_unprepared("UPDATE rwfw_migrations SET batch = 2 WHERE module_name = 'blog'")
        .await
        .unwrap();

    let (result, out) = command(&app, &["migrate:rollback"]).await;
    result.unwrap();
    assert!(
        out.contains("Rolled back blog:202605060002 create_posts_table"),
        "{out}"
    );
    assert!(
        out.contains("Rolled back blog:202605060001 create_blog_schema"),
        "{out}"
    );
    assert!(out.ends_with("Rolled back 2 migration(s).\n"), "{out}");
    let gone = app
        .db()
        .query_one(sea_orm::Statement::from_string(
            backend,
            "SELECT COUNT(*) AS n FROM blog_posts".to_string(),
        ))
        .await;
    assert!(gone.is_err(), "blog_posts is still there");

    let (result, out) = command(&app, &["migrate:status"]).await;
    result.unwrap();
    assert_eq!(out.matches(" pending ").count(), 2, "{out}");

    let (result, out) = command(&app, &["migrate"]).await;
    result.unwrap();
    assert!(out.ends_with("Applied 2 migration(s).\n"), "{out}");
    let (result, out) = command(&app, &["migrate:status"]).await;
    result.unwrap();
    for line in out.lines().filter(|line| line.starts_with("blog ")) {
        let cells: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(&cells[3..], ["applied", "2", "yes"], "{line}");
    }
}
