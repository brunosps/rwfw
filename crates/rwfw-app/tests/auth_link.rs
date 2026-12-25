//! R34: "Send me a link to sign in", from the request to the session. The request goes through the
//! worker (`auth.link_request`); the link comes from the mail it sent.
//!
//! The IdP of the SSO cases is the local one of `tests/idp`. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.

mod idp;
#[path = "common/race.rs"]
mod race;

use axum::http::Method;
use idp::{Idp, PROVIDER, key, with_idp};
use mod_auth::accounts;
use mod_auth::jobs::{LinkRequest, Request};
use mod_auth::mail::{LoginLink, PasswordChanged, SsoOnly};
use mod_auth::tokens::{self, Purpose};
use rwfw_core::mail::Mailable;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, TestUser, UserFactory};
use sea_orm::TransactionTrait;
use serde_json::json;

const PASSWORD: &str = "supersecret123";
const NEW_PASSWORD: &str = "a-brand-new-one-42";
const EMAIL: &str = "ana@example.com";
const IP: &str = "198.51.100.4";

const SENT: &str = "If an account uses this email, we sent a link to sign in. If you asked a moment ago, use the last email. The link works for 15 minutes.";

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

fn with_links() -> TestAppBuilder {
    TestApp::builder().config("auth.login_link", true)
}

async fn links() -> TestApp {
    boot_with(with_links()).await
}

async fn links_without_password() -> TestApp {
    boot_with(with_links().config("auth.password_login", false)).await
}

async fn links_with_idp(builder: TestAppBuilder) -> (Idp, TestApp) {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(with_idp(&idp, builder)).await;
    (idp, app)
}

async fn ana(app: &TestApp) -> TestUser {
    UserFactory::new()
        .name("Ana")
        .email(EMAIL)
        .password(PASSWORD)
        .create(app)
        .await
}

async fn unconfirmed_ana(app: &TestApp) -> TestUser {
    UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(app)
        .await
}

async fn ask(app: &TestApp, email: &str, ip: &str) -> TestResponse {
    app.post("/auth/link")
        .from_ip(ip)
        .from("/auth/link")
        .form(&[("email", email)])
        .await
}

/// The path of the link in the last mail to `email`.
fn link_in(app: &TestApp, email: &str) -> String {
    let link = app
        .mail()
        .last_to(email)
        .link_containing("/auth/link/")
        .unwrap_or_else(|| panic!("no sign-in link in the mail to {email}"));
    link.strip_prefix("http://localhost")
        .unwrap_or(&link)
        .to_string()
}

/// Ask for a link, run the worker and give its path.
async fn mailed_link(app: &TestApp, email: &str) -> String {
    ask(app, email, IP).await;
    app.jobs().drain().await.assert_all_completed();
    link_in(app, email)
}

/// The POST of the link's page with nothing typed.
async fn enter(app: &TestApp, path: &str) -> TestResponse {
    app.post(path).from_ip(IP).form(&[("_back", path)]).await
}

async fn sign_in(app: &TestApp, password: &str) -> TestResponse {
    app.post("/auth/login")
        .from_ip(IP)
        .from("/auth/login")
        .form(&[("email", EMAIL), ("password", password)])
        .await
}

async fn add_identity(app: &TestApp, user_id: uuid::Uuid, provider: &str, verified: bool) {
    add_identity_of(app, user_id, provider, EMAIL, verified).await;
}

async fn add_identity_of(
    app: &TestApp,
    user_id: uuid::Uuid,
    provider: &str,
    email: &str,
    verified: bool,
) {
    let id = uuid::Uuid::new_v4();
    let subject = format!("{provider}-{user_id}");
    let issuer = format!("https://{provider}.example.com");
    sql!(
        "INSERT INTO auth_oauth_identities (id, user_id, provider, issuer, subject, email, \
         email_verified) VALUES ({id}, {user_id}, {provider}, {issuer}, {subject}, {email}, \
         {verified})"
    )
    .execute(app.db())
    .await
    .unwrap();
}

async fn without_password(app: &TestApp, user_id: uuid::Uuid) {
    sql!("UPDATE auth_users SET password_hash = NULL WHERE id = {user_id}")
        .execute(app.db())
        .await
        .unwrap();
}

async fn account(app: &TestApp, user_id: uuid::Uuid) -> accounts::Account {
    accounts::load(app.db(), user_id)
        .await
        .unwrap()
        .expect("the account")
}

async fn session_of(app: &TestApp, token: &str) -> Option<rwfw_core::auth::CurrentUser> {
    rwfw_core::auth::find_current_user(app.db(), token)
        .await
        .unwrap()
}

async fn elsewhere(app: &TestApp, user_id: uuid::Uuid) -> String {
    rwfw_core::auth::create_session(app.db(), user_id, 3600, None, None)
        .await
        .unwrap()
}

// --- the pages ------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn with_the_link_off_its_routes_do_not_exist(app: TestApp) {
    app.get("/auth/link").await.assert_not_found();
    app.post("/auth/link")
        .form(&[("email", EMAIL)])
        .await
        .assert_not_found();
    app.get("/auth/link/x").await.assert_not_found();
    app.post("/auth/link/x")
        .form(&[("password", "x")])
        .await
        .assert_not_found();
    app.get("/auth/login")
        .await
        .assert_ok()
        .assert_dont_see("/auth/link");
}

#[rwfw_macros::test(app = links)]
async fn the_login_page_links_to_the_sign_in_link(app: TestApp) {
    app.get("/auth/login")
        .await
        .assert_select(r#"a[href^="/auth/link"]"#)
        .assert_select(r#"input[name="password"]"#);
    app.get("/auth/link")
        .await
        .assert_ok()
        .assert_select(r#"form[action="/auth/link"] input[name="email"]"#);
}

#[rwfw_macros::test(app = links_without_password)]
async fn without_the_password_the_login_page_asks_for_the_link(app: TestApp) {
    app.get("/auth/login")
        .await
        .assert_select(r#"form[action="/auth/link"] input[name="email"]"#)
        .assert_dont_select(r#"input[name="password"]"#);
}

// --- the way in -----------------------------------------------------------------------------

#[rwfw_macros::test(app = links)]
async fn a_confirmed_account_signs_in_from_the_link(app: TestApp) {
    let user = ana(&app).await;
    let path = mailed_link(&app, EMAIL).await;
    assert_eq!(app.mail().last_to(EMAIL).mailable(), LoginLink::NAME);
    app.get(&path)
        .await
        .assert_ok()
        .assert_header("referrer-policy", "no-referrer")
        .assert_header("cache-control", "no-store")
        .assert_see_text("Sign in")
        .assert_see_text("You are signing in as ana@example.com.");
    enter(&app, &path).await.assert_redirect("/home");
    let token = app.cookie("rwfw_session").expect("a session cookie");
    let current = session_of(&app, &token).await.expect("a session");
    assert_eq!(current.id, user.id);
    assert_eq!(current.auth_method.as_deref(), Some("email_link"));
    assert!(current.authenticated_at.is_some());
}

#[rwfw_macros::test(app = links)]
async fn a_local_return_to_is_followed_and_an_outside_one_goes_home(app: TestApp) {
    ana(&app).await;
    for (return_to, landing) in [
        ("/blog/posts/create", "/blog/posts/create"),
        ("//evil.test", "/home"),
        ("https://evil.test", "/home"),
    ] {
        app.post("/auth/link")
            .from_ip(IP)
            .from("/auth/link")
            .form(&[("email", EMAIL), ("return_to", return_to)])
            .await
            .assert_redirect("/auth/link");
        app.jobs().drain().await.assert_all_completed();
        let path = link_in(&app, EMAIL);
        enter(&app, &path).await.assert_redirect(landing);
        app.sign_out().await;
        app.travel(chrono::Duration::seconds(61));
    }
}

#[rwfw_macros::test(app = links)]
async fn opening_the_link_spends_nothing_and_a_second_post_finds_nothing(app: TestApp) {
    ana(&app).await;
    let path = mailed_link(&app, EMAIL).await;
    for _ in 0..10 {
        app.get(&path).await.assert_ok();
        app.request(Method::HEAD, &path).await.assert_ok();
    }
    app.assert_database_count("auth_sessions", 0).await;
    enter(&app, &path).await.assert_redirect("/home");
    app.sign_out().await;
    enter(&app, &path).await.assert_not_found();
    app.get(&path).await.assert_not_found();
    app.assert_database_count("auth_sessions", 0).await;
}

#[rwfw_macros::test(app = links)]
async fn twenty_posts_at_once_open_one_session(app: TestApp) {
    ana(&app).await;
    let path = mailed_link(&app, EMAIL).await;
    let mut attempts = tokio::task::JoinSet::new();
    for _ in 0..20 {
        attempts.spawn(
            app.post(&path)
                .from_ip(IP)
                .accept_json()
                .form(&[("_back", path.as_str())])
                .into_future(),
        );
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

#[rwfw_macros::test(app = links)]
async fn with_three_links_alive_no_other_goes_and_entering_by_one_takes_the_rest(app: TestApp) {
    ana(&app).await;
    let mut paths = Vec::new();
    for ip in ["203.0.113.1", "203.0.113.2", "203.0.113.3"] {
        ask(&app, EMAIL, ip).await;
        app.jobs().drain().await.assert_all_completed();
        paths.push(link_in(&app, EMAIL));
        app.travel(chrono::Duration::seconds(61));
    }
    ask(&app, EMAIL, "203.0.113.4").await;
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(app.mail().sent().len(), 3);
    for path in &paths {
        app.get(path).await.assert_ok();
    }
    enter(&app, &paths[0]).await.assert_redirect("/home");
    app.sign_out().await;
    for path in &paths[1..] {
        app.get(path).await.assert_not_found();
    }
}

#[rwfw_macros::test(app = links)]
async fn the_harness_signs_in_by_the_link(app: TestApp) {
    let user = ana(&app).await;
    app.sign_in_by_link(EMAIL).await;
    let token = app.cookie("rwfw_session").expect("a session cookie");
    let current = session_of(&app, &token).await.expect("a session");
    assert_eq!(current.id, user.id);
    assert_eq!(current.auth_method.as_deref(), Some("email_link"));
}

// --- purposes -------------------------------------------------------------------------------

#[rwfw_macros::test(app = links)]
async fn a_token_of_another_purpose_does_not_open_the_link_page(app: TestApp) {
    let user = ana(&app).await;
    for purpose in [
        Purpose::PasswordReset,
        Purpose::Invite,
        Purpose::EmailConfirmation,
        Purpose::EmailChange,
        Purpose::EmailRevert,
    ] {
        let issued = tokens::issue(app.db(), purpose, Some(user.id), EMAIL, None, 3600)
            .await
            .unwrap();
        let path = format!("/auth/link/{}", issued.token);
        app.get(&path).await.assert_not_found();
        enter(&app, &path).await.assert_not_found();
    }
    app.assert_database_count("auth_sessions", 0).await;
}

async fn links_and_every_other() -> TestApp {
    boot_with(
        with_links()
            .config("auth.password_reset", true)
            .config("auth.email_change", true)
            .config("auth.email_confirmation", "optional"),
    )
    .await
}

#[rwfw_macros::test(app = links_and_every_other)]
async fn a_sign_in_token_opens_no_other_page(app: TestApp) {
    let user = ana(&app).await;
    let issued = tokens::issue(app.db(), Purpose::Login, Some(user.id), EMAIL, None, 900)
        .await
        .unwrap();
    for page in [
        "/auth/password/reset",
        "/auth/email/confirm",
        "/auth/email/change",
        "/auth/email/revert",
    ] {
        let path = format!("{page}/{}", issued.token);
        app.get(&path).await.assert_not_found();
        app.post(&path)
            .form(&[
                ("password", NEW_PASSWORD),
                ("password_confirmation", NEW_PASSWORD),
            ])
            .await
            .assert_not_found();
    }
    app.get(&format!("/auth/link/{}", issued.token))
        .await
        .assert_ok();
}

// --- the same answer ------------------------------------------------------------------------

#[rwfw_macros::test]
async fn the_request_answers_the_same_whatever_the_address() {
    let (_idp, app) = links_with_idp(with_links()).await;
    ana(&app).await;
    let sso = UserFactory::new()
        .email("sso@example.com")
        .create(&app)
        .await;
    without_password(&app, sso.id).await;
    add_identity(&app, sso.id, PROVIDER, true).await;
    let full = UserFactory::new()
        .email("full@example.com")
        .create(&app)
        .await;
    for _ in 0..tokens::LIVE {
        tokens::issue(
            app.db(),
            Purpose::Login,
            Some(full.id),
            "full@example.com",
            None,
            900,
        )
        .await
        .unwrap();
    }
    let emails = [
        EMAIL,
        "nobody@example.com",
        "sso@example.com",
        "full@example.com",
    ];
    let mut bodies = Vec::new();
    for email in emails {
        let answer = ask(&app, email, IP)
            .await
            .assert_redirect("/auth/link")
            .assert_flash("success", SENT);
        bodies.push((answer.status(), answer.text()));
    }
    assert!(bodies.iter().all(|body| *body == bodies[0]), "{bodies:?}");
    for email in emails {
        let answer = app
            .post("/auth/link")
            .from_ip(IP)
            .json(&json!({ "email": email }))
            .await
            .assert_status(202);
        assert_eq!(answer.json_value(), json!({ "status": "accepted" }));
    }
    app.jobs().drain().await.assert_all_completed();
    let sent = app.mail().sent();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().any(|mail| mail.is_to(EMAIL)));
    assert!(sent.iter().any(|mail| mail.is_to("sso@example.com")));
}

// --- what the account is now ----------------------------------------------------------------

#[rwfw_macros::test(app = links)]
async fn a_link_made_for_the_old_address_does_not_work_after_a_change(app: TestApp) {
    let user = ana(&app).await;
    let path = mailed_link(&app, EMAIL).await;
    let id = user.id;
    sql!("UPDATE auth_users SET email = 'ana@example.org' WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    app.get(&path).await.assert_not_found();
    enter(&app, &path).await.assert_not_found();
    app.assert_database_count("auth_sessions", 0).await;
}

#[rwfw_macros::test]
async fn a_link_stops_working_once_the_account_is_held_to_sso() {
    let (_idp, app) = links_with_idp(with_links()).await;
    let user = ana(&app).await;
    let path = mailed_link(&app, EMAIL).await;
    without_password(&app, user.id).await;
    add_identity(&app, user.id, PROVIDER, true).await;
    app.get(&path).await.assert_not_found();
    enter(&app, &path).await.assert_not_found();
    app.assert_database_count("auth_sessions", 0).await;
}

/// The job of a request for the link tells the account how it signs in, and mails no link.
async fn assert_told_to_use_sso(app: &TestApp) {
    ask(app, EMAIL, IP).await;
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<SsoOnly>(|mail| mail.link && mail.providers == ["Rotating IdP"])
        .await;
    app.mail().assert_not_queued::<LoginLink>().await;
}

#[rwfw_macros::test]
async fn an_account_that_signs_in_only_by_sso_gets_no_link() {
    let (_idp, app) = links_with_idp(with_links()).await;
    let user = ana(&app).await;
    without_password(&app, user.id).await;
    add_identity(&app, user.id, PROVIDER, true).await;
    assert_told_to_use_sso(&app).await;
}

#[rwfw_macros::test]
async fn without_the_password_sign_in_a_stored_password_does_not_free_from_sso() {
    let (_idp, app) = links_with_idp(with_links().config("auth.password_login", false)).await;
    let user = ana(&app).await;
    add_identity(&app, user.id, PROVIDER, true).await;
    assert_told_to_use_sso(&app).await;
}

#[rwfw_macros::test]
async fn with_the_provider_off_the_sso_account_gets_a_link() {
    let (_idp, app) = links_with_idp(with_links().config("auth.sso", false)).await;
    let user = ana(&app).await;
    without_password(&app, user.id).await;
    add_identity(&app, user.id, PROVIDER, true).await;
    let path = mailed_link(&app, EMAIL).await;
    enter(&app, &path).await.assert_redirect("/home");
}

#[rwfw_macros::test]
async fn the_link_takes_out_a_planted_identity_and_its_session() {
    let (_idp, app) = links_with_idp(with_links().config(
        &format!("auth.oidc.providers.{PROVIDER}.require_verified_email"),
        false,
    ))
    .await;
    let user_id = accounts::create_without_password(app.db(), "Ana", EMAIL)
        .await
        .unwrap();
    add_identity(&app, user_id, PROVIDER, false).await;
    let planted = elsewhere(&app, user_id).await;
    let path = mailed_link(&app, EMAIL).await;
    enter(&app, &path).await.assert_redirect("/home");
    assert!(
        accounts::identities(app.db(), user_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(session_of(&app, &planted).await.is_none());
    assert!(account(&app, user_id).await.verified);
}

/// The stranger who made the account by SSO changed the email at the provider for one of theirs,
/// which the provider confirmed.
#[rwfw_macros::test]
async fn an_identity_confirmed_for_another_address_does_not_hold_the_account_and_goes() {
    let (_idp, app) = links_with_idp(with_links()).await;
    let user_id = accounts::create_without_password(app.db(), "Ana", EMAIL)
        .await
        .unwrap();
    add_identity_of(&app, user_id, PROVIDER, "stranger@example.com", true).await;
    let planted = elsewhere(&app, user_id).await;
    let path = mailed_link(&app, EMAIL).await;
    enter(&app, &path).await.assert_redirect("/home");
    let left = accounts::identities(app.db(), user_id).await.unwrap();
    assert!(left.is_empty(), "{left:?}");
    assert!(session_of(&app, &planted).await.is_none());
}

#[rwfw_macros::test]
async fn a_new_password_takes_out_an_identity_confirmed_for_another_address() {
    let (_idp, app) = links_with_idp(with_links()).await;
    let user = unconfirmed_ana(&app).await;
    add_identity_of(&app, user.id, PROVIDER, "stranger@example.com", true).await;
    let path = mailed_link(&app, EMAIL).await;
    app.post(&path)
        .from_ip(IP)
        .form(&[
            ("_back", path.as_str()),
            ("new_password", NEW_PASSWORD),
            ("new_password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/home");
    let left = accounts::identities(app.db(), user.id).await.unwrap();
    assert!(left.is_empty(), "{left:?}");
}

async fn links_and_invites() -> TestApp {
    boot_with(with_links().config("auth.invites", true)).await
}

#[rwfw_macros::test(app = links_and_invites)]
async fn the_first_way_in_by_a_link_ends_the_invites_of_the_account(app: TestApp) {
    let user_id = accounts::create_without_password(app.db(), "Ana", EMAIL)
        .await
        .unwrap();
    let invite = tokens::issue(app.db(), Purpose::Invite, Some(user_id), EMAIL, None, 3600)
        .await
        .unwrap();
    let invite = format!("/auth/password/reset/{}", invite.token);
    app.get(&invite).await.assert_ok();
    let path = mailed_link(&app, EMAIL).await;
    enter(&app, &path).await.assert_redirect("/home");
    app.sign_out().await;
    app.get(&invite).await.assert_not_found();
    app.post(&invite)
        .form(&[
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_not_found();
    assert!(!account(&app, user_id).await.has_password());
}

// --- a password nobody proved ---------------------------------------------------------------

#[rwfw_macros::test(app = links)]
async fn a_password_without_the_mark_is_asked_for(app: TestApp) {
    let user = unconfirmed_ana(&app).await;
    let path = mailed_link(&app, EMAIL).await;
    enter(&app, &path)
        .await
        .assert_redirect(&path)
        .assert_errors(&["password"]);
    app.post(&path)
        .from_ip(IP)
        .form(&[("_back", path.as_str()), ("password", "not-the-one-1")])
        .await
        .assert_redirect(&path)
        .assert_errors(&["password"]);
    app.assert_database_count("auth_sessions", 0).await;
    app.get(&path)
        .await
        .assert_ok()
        .assert_select(r#"input[name="password"]"#);
    app.post(&path)
        .from_ip(IP)
        .form(&[("_back", path.as_str()), ("password", PASSWORD)])
        .await
        .assert_redirect("/home");
    assert!(app.cookie("rwfw_session").is_some());
    assert!(account(&app, user.id).await.verified);
}

#[rwfw_macros::test(app = links)]
async fn a_new_password_takes_the_place_of_the_one_nobody_proved(app: TestApp) {
    let user = unconfirmed_ana(&app).await;
    let other = elsewhere(&app, user.id).await;
    let path = mailed_link(&app, EMAIL).await;
    for (new, confirmation, field) in [
        (
            NEW_PASSWORD,
            "another-one-entirely-7",
            "new_password_confirmation",
        ),
        ("short", "short", "new_password"),
    ] {
        app.post(&path)
            .from_ip(IP)
            .form(&[
                ("_back", path.as_str()),
                ("new_password", new),
                ("new_password_confirmation", confirmation),
            ])
            .await
            .assert_redirect(&path)
            .assert_errors(&[field]);
        app.get(&path).await.assert_ok();
    }
    app.post(&path)
        .from_ip(IP)
        .form(&[
            ("_back", path.as_str()),
            ("new_password", NEW_PASSWORD),
            ("new_password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/home");
    assert!(session_of(&app, &other).await.is_none());
    assert!(account(&app, user.id).await.verified);
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(app.mail().last_to(EMAIL).mailable(), PasswordChanged::NAME);
    app.sign_out().await;
    sign_in(&app, PASSWORD)
        .await
        .assert_redirect("/auth/login")
        .assert_errors(&["email"]);
    sign_in(&app, NEW_PASSWORD).await.assert_redirect("/home");
}

#[rwfw_macros::test(app = links_without_password)]
async fn without_the_password_sign_in_the_old_password_goes(app: TestApp) {
    let user = unconfirmed_ana(&app).await;
    let path = mailed_link(&app, EMAIL).await;
    app.get(&path)
        .await
        .assert_ok()
        .assert_see_text("The password no longer signs in here");
    enter(&app, &path).await.assert_redirect("/home");
    let after = account(&app, user.id).await;
    assert!(after.password_hash.is_none());
    assert!(after.verified);
}

/// A sign-in by the old password, under way when the password changes, makes no session: with the
/// account locked it finds another hash. On SQLite, with one connection, it reads the new one.
#[rwfw_macros::test(app = links)]
async fn a_sign_in_under_way_does_not_outlive_the_change_of_the_password(app: TestApp) {
    let user = unconfirmed_ana(&app).await;
    let new_hash = rwfw_core::auth::hash_password(NEW_PASSWORD).unwrap();
    // Of the app's own pool: on SQLite its one connection is what the sign-in waits for.
    let txn = app.state().db.begin().await.unwrap();
    accounts::lock(&txn, user.id).await.unwrap();
    let under_way = tokio::spawn(
        app.post("/auth/login")
            .from_ip(IP)
            .accept_json()
            .form(&[("email", EMAIL), ("password", PASSWORD)])
            .into_future(),
    );
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert!(!under_way.is_finished(), "it waits for the account");
    accounts::set_password(&txn, user.id, Some(&new_hash))
        .await
        .unwrap();
    txn.commit().await.unwrap();
    under_way.await.unwrap().assert_status(422);
    app.assert_database_count("auth_sessions", 0).await;
}

/// A change of email under way when the job of the request runs: no link of the account goes to the
/// address it leaves.
#[rwfw_macros::test(app = links)]
async fn on_postgres_a_change_of_email_under_way_sends_no_link_to_the_old_address(app: TestApp) {
    if !race::postgres(&app) {
        return;
    }
    let user = ana(&app).await;
    ask(&app, EMAIL, IP).await;
    let txn = app.state().db.begin().await.unwrap();
    accounts::lock(&txn, user.id).await.unwrap();
    accounts::set_email(&txn, user.id, "new@example.com")
        .await
        .unwrap();
    let change = async {
        race::someone_waits(&app).await;
        txn.commit().await.unwrap();
    };
    let worker = app.jobs();
    let (jobs, ()) = tokio::join!(worker.drain(), change);
    jobs.assert_all_completed();
    app.mail().assert_nothing_sent();
}

// --- sessions -------------------------------------------------------------------------------

#[rwfw_macros::test(app = links)]
async fn another_session_never_spends_the_link(app: TestApp) {
    ana(&app).await;
    let bea = UserFactory::new()
        .email("bea@example.com")
        .create(&app)
        .await;
    let path = mailed_link(&app, EMAIL).await;
    app.sign_in(bea.id).await;
    let message = "You are signed in as bea@example.com, and this link is for ana@example.com. \
                   Sign out, then open the link again.";
    app.get(&path)
        .await
        .assert_forbidden()
        .assert_see_text(message);
    enter(&app, &path)
        .await
        .assert_forbidden()
        .assert_see_text(message);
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

#[rwfw_macros::test(app = links)]
async fn the_account_already_signed_in_enters(app: TestApp) {
    let user = ana(&app).await;
    let path = mailed_link(&app, EMAIL).await;
    app.sign_in(user.id).await;
    app.get(&path).await.assert_ok();
    enter(&app, &path).await.assert_redirect("/home");
}

// --- limits ---------------------------------------------------------------------------------

async fn links_and_resets() -> TestApp {
    boot_with(with_links().config("auth.password_reset", true)).await
}

#[rwfw_macros::test(app = links_and_resets)]
async fn a_flood_of_resets_does_not_keep_the_owner_from_the_link(app: TestApp) {
    ana(&app).await;
    for _ in 0..8 {
        let request = LinkRequest::new(
            app.config(),
            Request::PasswordReset {
                email: EMAIL.into(),
                support: false,
            },
        );
        app.jobs().handle().enqueue(request).await.unwrap();
        app.jobs().drain().await;
        app.travel(chrono::Duration::seconds(61));
    }
    assert_eq!(app.mail().sent().len(), 5, "`auth.mail.to` is full");
    let path = mailed_link(&app, EMAIL).await;
    assert_eq!(app.mail().sent().len(), 6);
    enter(&app, &path).await.assert_redirect("/home");
}

#[rwfw_macros::test(app = links)]
async fn a_stranger_who_keeps_asking_does_not_lock_the_owner_out(app: TestApp) {
    ana(&app).await;
    for n in 1..=10 {
        ask(&app, EMAIL, &format!("203.0.113.{n}")).await;
        app.jobs().drain().await.assert_all_completed();
        app.travel(chrono::Duration::seconds(61));
    }
    assert_eq!(app.mail().sent().len(), 3);
    app.travel(chrono::Duration::minutes(20));
    let path = mailed_link(&app, EMAIL).await;
    assert_eq!(app.mail().sent().len(), 4);
    enter(&app, &path).await.assert_redirect("/home");
}
