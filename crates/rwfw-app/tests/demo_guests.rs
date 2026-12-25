//! R34's dogfood: a manager invites a guest to a project of `/demo/projects`, the guest opens the
//! link, and the manager revokes it. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, UserFactory};
use uuid::Uuid;

const GUEST: &str = "bia@example.com";
const PROJECT: &str = "/demo/projects/1";
const LIST: &str = "/demo/projects/1/guests";

async fn with_guests() -> TestApp {
    TestApp::builder()
        .config("auth.guests", true)
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

/// A project and its manager.
async fn seed(app: &TestApp) -> Uuid {
    let manager = UserFactory::new().create(app).await.id;
    sql!("INSERT INTO demo_orgs (id, name) VALUES (1, 'One')")
        .execute(app.db())
        .await
        .unwrap();
    sql!("INSERT INTO demo_projects (id, org_id, name) VALUES (1, 1, 'Live')")
        .execute(app.db())
        .await
        .unwrap();
    sql!(
        "INSERT INTO demo_project_members (project_id, user_id, role) \
         VALUES (1, {manager}, 'manager')"
    )
    .execute(app.db())
    .await
    .unwrap();
    manager
}

#[rwfw_macros::test(app = with_guests)]
async fn a_guest_views_the_project_until_revoked(app: TestApp) {
    let manager = seed(&app).await;
    app.sign_in(manager).await;
    app.post(LIST)
        .form(&[("email", GUEST)])
        .await
        .assert_redirect(LIST);
    app.get(LIST).await.assert_ok().assert_see(GUEST);
    app.jobs().drain().await.assert_all_completed();
    let link = app
        .mail()
        .last_to(GUEST)
        .link_containing("/auth/guest/")
        .expect("a guest link in the mail");
    let path = link.strip_prefix("http://localhost").unwrap_or(&link);

    app.sign_out().await;
    app.get(path).await.assert_ok();
    app.post(path)
        .form(&[("_back", path)])
        .await
        .assert_redirect(PROJECT);
    app.get(PROJECT)
        .await
        .assert_ok()
        .assert_see("Live")
        .assert_dont_select("#publish")
        .assert_dont_select("#archive")
        .assert_dont_select("#guests");
    app.get(LIST).await.assert_forbidden();

    app.sign_in(manager).await;
    let grant: Uuid = sql!("SELECT id FROM rwfw_grants")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "id")
        .unwrap();
    app.post(&format!("{LIST}/{grant}/revoke"))
        .await
        .assert_redirect(LIST);
    app.get(LIST).await.assert_ok().assert_dont_see(GUEST);

    app.sign_out().await;
    app.get(PROJECT)
        .await
        .assert_redirect("/auth/guest?return_to=%2Fdemo%2Fprojects%2F1");
}

#[rwfw_macros::test]
async fn with_the_guests_off_there_is_no_list(app: TestApp) {
    let manager = seed(&app).await;
    app.sign_in(manager).await;
    app.get(LIST).await.assert_not_found();
    app.get(PROJECT)
        .await
        .assert_ok()
        .assert_dont_select("#guests");
}
