//! R18: the harness's bus and a second instance of the app (`app.another_instance`). SQLite by
//! default, Postgres with `RWFW_TEST_DATABASE_URL`.

use rwfw_core::bus::Message;
use rwfw_core::testing::{TestApp, UserFactory};
use sea_orm::{ConnectionTrait as _, DatabaseBackend};

/// The other instance shares the factories' sequences: no second `user1@example.test`.
#[rwfw_macros::test]
async fn another_instance_shares_the_factory_sequences(app: TestApp) {
    let other = app.another_instance(rwfw_app::build_router).await;
    let first = UserFactory::new().create(&app).await;
    let second = UserFactory::new().create(&other).await;
    assert_ne!(first.email, second.email);
    app.assert_database_count("auth_users", 2).await;
}

/// It has its own cookies: signing in on one does not sign in the other.
#[rwfw_macros::test]
async fn another_instance_has_its_own_cookies(app: TestApp) {
    let other = app.another_instance(rwfw_app::build_router).await;
    app.sign_in_admin().await;
    assert!(app.cookie(rwfw_core::auth::SESSION_COOKIE).is_some());
    assert!(other.cookie(rwfw_core::auth::SESSION_COOKIE).is_none());
}

/// The database goes with the last instance, not the first.
#[rwfw_macros::test]
async fn the_database_goes_with_the_last_instance(app: TestApp) {
    let other = app.another_instance(rwfw_app::build_router).await;
    let url = app.database_url().to_string();
    let postgres = app.db().get_database_backend() == DatabaseBackend::Postgres;
    drop(app);
    other.get("/blog/posts").await.assert_ok();
    assert!(
        exists(&url, postgres).await,
        "it went with the first instance"
    );
    drop(other);
    assert!(
        !exists(&url, postgres).await,
        "it stayed after the last instance"
    );
}

async fn exists(url: &str, postgres: bool) -> bool {
    let (server, name) = url.rsplit_once('/').unwrap();
    if !postgres {
        let path = url
            .trim_start_matches("sqlite://")
            .split('?')
            .next()
            .unwrap();
        return std::path::Path::new(path).exists();
    }
    let admin = sea_orm::Database::connect(format!("{server}/postgres"))
        .await
        .unwrap();
    let found = rwfw_core::sql::sql!("SELECT 1 AS found FROM pg_database WHERE datname = {name}")
        .optional(&admin)
        .await
        .unwrap()
        .is_some();
    let _ = admin.close().await;
    found
}

/// What `wait_for` shows when the message does not come: what did.
#[rwfw_macros::test]
async fn wait_for_shows_what_arrived(app: TestApp) {
    let bus = app.bus().await;
    bus.app_bus()
        .publish(Message::new("blog.posts", "1"))
        .await
        .unwrap();
    bus.settle().await;
    let waited = tokio::spawn(async move {
        bus.wait_for("orders.42").await;
    })
    .await;
    let panic = waited.expect_err("wait_for fails").into_panic();
    let text = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(
        text.contains("no bus message on `orders.42` in 5s; delivered: `blog.posts` (\"1\")"),
        "{text}"
    );
}

/// The asserts of the recorder, on either database.
#[rwfw_macros::test]
async fn the_recorder_asserts(app: TestApp) {
    let bus = app.bus().await;
    let mut sub = bus.app_bus().subscribe(["orders.1"]).await.unwrap();
    bus.app_bus()
        .publish(Message::new("orders.1", "a"))
        .await
        .unwrap();
    bus.wait_for("orders.1").await;
    bus.settle().await;
    bus.assert_delivered("orders.1")
        .assert_not_delivered("orders.2");
    assert_eq!(bus.delivered(), [Message::new("orders.1", "a")]);
    bus.gap().await;
    let mut deliveries = Vec::new();
    while let Ok(Some(delivery)) =
        tokio::time::timeout(std::time::Duration::from_millis(200), sub.recv()).await
    {
        deliveries.push(delivery);
    }
    assert!(
        matches!(
            deliveries.as_slice(),
            [
                rwfw_core::bus::Delivery::Message(_),
                rwfw_core::bus::Delivery::Gap(_)
            ]
        ),
        "{deliveries:?}"
    );
}
