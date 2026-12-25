//! R34: the invite of an app without `password_login`, from `send_invite` to the session it opens,
//! and the invite of an app with it, which still goes to the page of a new password.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use std::future::IntoFuture;

use axum::http::Method;
use mod_auth::links::LinkError;
use mod_auth::mail::Invite;
use mod_auth::tokens::{self, Purpose};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, TestAppBuilder, UserFactory};
use serde_json::json;
use uuid::Uuid;

const PASSWORD: &str = "supersecret123";
const IP: &str = "198.51.100.4";
const ANA: &str = "ana@example.com";

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

fn no_passwords() -> TestAppBuilder {
    TestApp::builder()
        .config("auth.password_login", false)
        .config("auth.login_link", true)
        .config("auth.invites", true)
}

async fn invites() -> TestApp {
    boot_with(no_passwords()).await
}

async fn invites_with_passwords() -> TestApp {
    boot_with(TestApp::builder().config("auth.invites", true)).await
}

async fn invites_without_a_way_in() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.password_login", false)
            .config("auth.login_link", false)
            .config("auth.invites", true),
    )
    .await
}

async fn account(app: &TestApp, email: &str) -> Uuid {
    mod_auth::accounts::create_without_password(app.db(), "Ana", email)
        .await
        .unwrap()
}

/// The path of the link in the last mail to `email`.
fn link_in(app: &TestApp, email: &str, fragment: &str) -> String {
    let link = app
        .mail()
        .last_to(email)
        .link_containing(fragment)
        .unwrap_or_else(|| panic!("no link with {fragment} in the mail to {email}"));
    link.strip_prefix("http://localhost")
        .unwrap_or(&link)
        .to_string()
}

/// Send an invite and give the path of its link.
async fn invite(app: &TestApp, user_id: Uuid, email: &str) -> String {
    mod_auth::links::send_invite(app.state(), app.db(), user_id)
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    link_in(app, email, "/auth/invite/")
}

async fn invite_from(app: &TestApp, user_id: Uuid, email: &str, from: &str) -> String {
    mod_auth::links::send_invite_from(app.state(), app.db(), user_id, from)
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    link_in(app, email, "/auth/invite/")
}

async fn accept(app: &TestApp, path: &str) -> rwfw_core::testing::TestResponse {
    app.post(path).from_ip(IP).form(&[("_back", path)]).await
}

async fn refused(app: &TestApp, user_id: Uuid) -> LinkError {
    mod_auth::links::send_invite(app.state(), app.db(), user_id)
        .await
        .unwrap_err()
}

async fn add_identity(app: &TestApp, user_id: Uuid, email: &str) {
    let id = Uuid::new_v4();
    let subject = format!("google-{user_id}");
    let verified = true;
    sql!(
        "INSERT INTO auth_oauth_identities (id, user_id, provider, issuer, subject, email, \
         email_verified) VALUES ({id}, {user_id}, 'google', 'https://google.example.com', \
         {subject}, {email}, {verified})"
    )
    .execute(app.db())
    .await
    .unwrap();
}

async fn set_password_hash(app: &TestApp, user_id: Uuid) {
    sql!("UPDATE auth_users SET password_hash = 'x' WHERE id = {user_id}")
        .execute(app.db())
        .await
        .unwrap();
}

async fn confirm(app: &TestApp, user_id: Uuid) {
    let now = Sql::now();
    sql!("UPDATE auth_users SET email_verified_at = {now} WHERE id = {user_id}")
        .execute(app.db())
        .await
        .unwrap();
}

// --- accepting -------------------------------------------------------------------------------

#[rwfw_macros::test(app = invites)]
async fn an_invite_from_the_mail_to_the_session(app: TestApp) {
    let user_id = account(&app, ANA).await;
    mod_auth::links::send_invite_from(app.state(), app.db(), user_id, "Marina")
        .await
        .unwrap();
    app.mail()
        .assert_queued::<Invite>(|mail| mail.signs_in && mail.to.email() == ANA)
        .await;
    app.jobs().drain().await.assert_all_completed();
    assert!(app.mail().last_to(ANA).subject().starts_with("Your invite"));
    let path = link_in(&app, ANA, "/auth/invite/");

    for _ in 0..2 {
        app.get(&path)
            .await
            .assert_ok()
            .assert_header("referrer-policy", "no-referrer")
            .assert_header("cache-control", "no-store")
            .assert_see_text("Hello, Ana. Marina invited you.")
            .assert_see_text(ANA)
            .assert_see_text("Accept and sign in");
        app.request(Method::HEAD, &path).await.assert_ok();
    }
    app.assert_database_count("auth_sessions", 0).await;

    accept(&app, &path)
        .await
        .assert_redirect("/home")
        .assert_flash("success", "Your account is ready.");
    app.assert_database_count("auth_sessions", 1).await;
    app.assert_database_has("auth_sessions", json!({ "auth_method": "invite" }))
        .await;
    let user = rwfw_core::auth::find_user_by_id(app.db(), user_id)
        .await
        .unwrap()
        .unwrap();
    assert!(user.email_verified);
}

#[rwfw_macros::test(app = invites)]
async fn an_invite_enters_once_and_takes_the_other_ones_with_it(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let first = invite(&app, user_id, ANA).await;
    let second = invite(&app, user_id, ANA).await;
    accept(&app, &first).await.assert_redirect("/home");
    app.sign_out().await;

    accept(&app, &first).await.assert_not_found();
    app.get(&second).await.assert_not_found();
    accept(&app, &second).await.assert_not_found();
    app.assert_database_count("auth_sessions", 0).await;
}

#[rwfw_macros::test(app = invites)]
async fn the_invite_of_an_account_that_entered_by_a_sign_in_link_does_not_enter(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let invite = invite(&app, user_id, ANA).await;
    app.post("/auth/link")
        .from_ip(IP)
        .from("/auth/link")
        .form(&[("email", ANA)])
        .await
        .assert_redirect("/auth/link");
    app.jobs().drain().await.assert_all_completed();
    let login = link_in(&app, ANA, "/auth/link/");
    accept(&app, &login).await.assert_redirect("/home");
    app.sign_out().await;

    app.get(&invite).await.assert_not_found();
    accept(&app, &invite).await.assert_not_found();
    app.assert_database_count("auth_sessions", 0).await;
}

#[rwfw_macros::test(app = invites)]
async fn twenty_accepts_at_once_open_one_session(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let path = invite(&app, user_id, ANA).await;
    let mut attempts = tokio::task::JoinSet::new();
    for _ in 0..20 {
        attempts.spawn(app.post(&path).from_ip(IP).json(&json!({})).into_future());
    }
    let mut entered = 0;
    let mut gone = 0;
    while let Some(answer) = attempts.join_next().await {
        match answer.unwrap().status().as_u16() {
            200 => entered += 1,
            404 => gone += 1,
            other => panic!("status {other}"),
        }
    }
    assert_eq!((entered, gone), (1, 19));
    app.assert_database_count("auth_sessions", 1).await;
}

#[rwfw_macros::test(app = invites)]
async fn an_invite_does_not_enter_an_account_that_changed_after_it(app: TestApp) {
    let with_password = account(&app, "one@example.com").await;
    let with_mark = account(&app, "two@example.com").await;
    let with_identity = account(&app, "three@example.com").await;
    let moved = account(&app, "four@example.com").await;
    let paths = [
        invite(&app, with_password, "one@example.com").await,
        invite(&app, with_mark, "two@example.com").await,
        invite(&app, with_identity, "three@example.com").await,
        invite(&app, moved, "four@example.com").await,
    ];
    set_password_hash(&app, with_password).await;
    confirm(&app, with_mark).await;
    add_identity(&app, with_identity, "three@example.com").await;
    sql!("UPDATE auth_users SET email = 'five@example.com' WHERE id = {moved}")
        .execute(app.db())
        .await
        .unwrap();

    for path in &paths {
        app.get(path).await.assert_not_found();
        accept(&app, path).await.assert_not_found();
    }
    app.assert_database_count("auth_sessions", 0).await;
}

// --- sending ---------------------------------------------------------------------------------

#[rwfw_macros::test(app = invites)]
async fn send_invite_refuses_an_account_that_has_a_way_in(app: TestApp) {
    let with_mark = account(&app, "one@example.com").await;
    confirm(&app, with_mark).await;
    assert!(matches!(
        refused(&app, with_mark).await,
        LinkError::AlreadyConfirmed
    ));
    let with_password = account(&app, "two@example.com").await;
    set_password_hash(&app, with_password).await;
    assert!(matches!(
        refused(&app, with_password).await,
        LinkError::HasPassword
    ));
    let with_identity = account(&app, "three@example.com").await;
    add_identity(&app, with_identity, "three@example.com").await;
    assert!(matches!(
        refused(&app, with_identity).await,
        LinkError::SsoAccount
    ));
    app.mail().assert_not_queued::<Invite>().await;
}

#[rwfw_macros::test(app = invites)]
async fn the_fourth_invite_of_a_day_is_refused_and_the_three_still_work(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let mut paths = Vec::new();
    for _ in 0..3 {
        paths.push(invite(&app, user_id, ANA).await);
        app.travel(chrono::Duration::seconds(1));
    }
    assert!(matches!(refused(&app, user_id).await, LinkError::TooMany));
    for path in &paths {
        app.get(path).await.assert_ok();
    }
    app.travel(chrono::Duration::hours(24) + chrono::Duration::minutes(1));
    let fresh = invite(&app, user_id, ANA).await;
    assert!(!paths.contains(&fresh));
    app.get(&fresh).await.assert_ok();
}

#[rwfw_macros::test(app = invites)]
async fn who_invites_is_in_the_mail_and_on_the_page_as_one_line(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let path = invite_from(&app, user_id, ANA, "  Marina,\r\nof\n\tStudio   North ").await;
    let mail = app.mail().last_to(ANA);
    let said = "Marina, of Studio North invited you.";
    assert!(mail.text().contains(said), "{}", mail.text());
    assert!(mail.html().unwrap().contains(said));
    app.get(&path).await.assert_see_text(said);
}

#[rwfw_macros::test(app = invites)]
async fn a_from_with_a_site_or_only_spaces_is_left_out(app: TestApp) {
    let cases = [
        ("one@example.com", "see https://evil.test"),
        ("two@example.com", "see WWW.evil.test"),
        ("three@example.com", " \n\t "),
    ];
    for (email, from) in cases {
        let user_id = account(&app, email).await;
        let path = invite_from(&app, user_id, email, from).await;
        let mail = app.mail().last_to(email);
        assert!(!mail.text().contains("invited you"), "{}", mail.text());
        assert!(!mail.text().contains("evil"), "{}", mail.text());
        assert!(!mail.html().unwrap().contains("evil"));
        app.get(&path)
            .await
            .assert_see_text("Hello, Ana. An account was made for you.")
            .assert_dont_see("evil");
        app.get(&path)
            .accept_json()
            .await
            .assert_json("/from", serde_json::Value::Null);
    }
}

#[rwfw_macros::test(app = invites)]
async fn a_long_from_is_cut_at_120_characters(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let path = invite_from(&app, user_id, ANA, &"q".repeat(500)).await;
    let mail = app.mail().last_to(ANA);
    assert!(mail.text().contains(&"q".repeat(120)));
    assert!(!mail.text().contains(&"q".repeat(121)));
    app.get(&path)
        .accept_json()
        .await
        .assert_json("/from", "q".repeat(120));
}

#[rwfw_macros::test(app = invites)]
async fn markup_in_from_is_escaped_on_the_page_and_in_the_mail(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let path = invite_from(&app, user_id, ANA, "<script>alert(1)").await;
    let mail = app.mail().last_to(ANA);
    let html = mail.html().unwrap();
    assert!(html.contains("&lt;script&gt;alert(1)"), "{html}");
    assert!(!html.contains("<script>alert"), "{html}");
    app.get(&path)
        .await
        .assert_see("&lt;script&gt;alert(1)")
        .assert_dont_see("<script>alert");
}

// --- another account, and JSON ---------------------------------------------------------------

#[rwfw_macros::test(app = invites)]
async fn another_account_signed_in_does_not_accept_the_invite(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let path = invite(&app, user_id, ANA).await;
    let bia = UserFactory::new()
        .email("bia@example.com")
        .password(PASSWORD)
        .create(&app)
        .await;
    app.sign_in(bia.id).await;
    app.get(&path)
        .await
        .assert_forbidden()
        .assert_see_text("bia@example.com")
        .assert_see_text(ANA);
    accept(&app, &path)
        .await
        .assert_forbidden()
        .assert_see_text("bia@example.com")
        .assert_see_text(ANA);
    app.get(&path)
        .accept_json()
        .await
        .assert_forbidden()
        .assert_json("/error", "other_session");
    app.post(&path)
        .json(&json!({}))
        .await
        .assert_forbidden()
        .assert_json("/error", "other_session");
    app.sign_out().await;
    app.get(&path).await.assert_ok();
}

#[rwfw_macros::test(app = invites)]
async fn the_json_of_an_invite(app: TestApp) {
    let user_id = account(&app, ANA).await;
    let path = invite_from(&app, user_id, ANA, "Marina").await;
    let shown = app
        .get(&path)
        .accept_json()
        .await
        .assert_ok()
        .assert_json("/purpose", "invite")
        .assert_json("/name", "Ana")
        .assert_json("/email", ANA)
        .assert_json("/from", "Marina")
        .json_value();
    assert!(shown["expires_at"].is_string(), "{shown}");
    app.post(&path)
        .json(&json!({}))
        .await
        .assert_ok()
        .assert_json("/status", "signed_in");
    app.assert_database_count("auth_sessions", 1).await;
}

// --- with password_login, and with no way in -------------------------------------------------

#[rwfw_macros::test(app = invites_with_passwords)]
async fn with_password_login_the_invite_goes_to_the_password_page(app: TestApp) {
    let user_id = account(&app, ANA).await;
    mod_auth::links::send_invite_from(app.state(), app.db(), user_id, "Marina")
        .await
        .unwrap();
    app.mail()
        .assert_queued::<Invite>(|mail| !mail.signs_in)
        .await;
    app.jobs().drain().await.assert_all_completed();
    let mail = app.mail().last_to(ANA);
    assert!(
        mail.text().contains("Marina invited you."),
        "{}",
        mail.text()
    );
    assert!(mail.link_containing("/auth/invite/").is_none());
    let path = link_in(&app, ANA, "/auth/password/reset/");
    app.get(&path).await.assert_ok();

    let token = path.rsplit('/').next().unwrap();
    let invite_path = format!("/auth/invite/{token}");
    app.get(&invite_path).await.assert_not_found();
    accept(&app, &invite_path).await.assert_not_found();

    let login = tokens::issue(app.db(), Purpose::Login, Some(user_id), ANA, None, 900)
        .await
        .unwrap();
    let wrong = format!("/auth/password/reset/{}", login.token);
    app.get(&wrong).await.assert_not_found();
    app.post(&wrong)
        .form(&[("password", PASSWORD), ("password_confirmation", PASSWORD)])
        .await
        .assert_not_found();
}

/// An invite token made by hand: with no way in, `send_invite` makes none.
async fn assert_no_password_page(app: &TestApp) {
    let user_id = account(app, ANA).await;
    let token = tokens::issue(app.db(), Purpose::Invite, Some(user_id), ANA, None, 3600)
        .await
        .unwrap()
        .token;
    let path = format!("/auth/password/reset/{token}");
    app.get(&path).await.assert_not_found();
    app.post(&path)
        .form(&[("password", PASSWORD), ("password_confirmation", PASSWORD)])
        .await
        .assert_not_found();
}

#[rwfw_macros::test(app = invites)]
async fn without_password_login_there_is_no_password_page_for_an_invite(app: TestApp) {
    assert_no_password_page(&app).await;
}

#[rwfw_macros::test(app = invites_without_a_way_in)]
async fn with_no_way_in_send_invite_is_off(app: TestApp) {
    let user_id = account(&app, "bia@example.com").await;
    assert!(matches!(refused(&app, user_id).await, LinkError::Off));
    assert_no_password_page(&app).await;
}
