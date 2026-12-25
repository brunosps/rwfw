//! R22a: "Forgot your password?" and the invite, from the request to the new password. The
//! request goes through the worker (`auth.link_request`); the link comes from the mail it sent.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use mod_auth::jobs::{LinkRequest, Request};
use mod_auth::mail::{PasswordChanged, PasswordReset, SsoOnly};
use mod_auth::tokens::{self, Purpose};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, UserFactory};
use sea_orm::TransactionTrait;

const PASSWORD: &str = "supersecret123";
const NEW_PASSWORD: &str = "a-brand-new-one-42";
const IP: &str = "198.51.100.4";

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

async fn resets() -> TestApp {
    boot_with(TestApp::builder().config("auth.password_reset", true)).await
}

async fn ana(app: &TestApp) -> rwfw_core::testing::TestUser {
    UserFactory::new()
        .name("Ana")
        .email("ana@example.com")
        .password(PASSWORD)
        .create(app)
        .await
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

async fn forgot(app: &TestApp, email: &str) -> rwfw_core::testing::TestResponse {
    app.post("/auth/password/forgot")
        .from_ip(IP)
        .from("/auth/password/forgot")
        .form(&[("email", email)])
        .await
}

async fn sign_in(app: &TestApp, email: &str, password: &str) -> rwfw_core::testing::TestResponse {
    app.post("/auth/login")
        .from_ip(IP)
        .from("/auth/login")
        .form(&[("email", email), ("password", password)])
        .await
}

const SENT: &str = "If an account uses this email, we sent a link to reset its password. The link works for 60 minutes.";

#[rwfw_macros::test(app = resets)]
async fn the_request_answers_the_same_with_and_without_an_account(app: TestApp) {
    ana(&app).await;
    let with = forgot(&app, "ana@example.com")
        .await
        .assert_redirect("/auth/password/forgot")
        .assert_flash("success", SENT);
    let without = forgot(&app, "nobody@example.com")
        .await
        .assert_redirect("/auth/password/forgot")
        .assert_flash("success", SENT);
    assert_eq!(with.status(), without.status());
    assert_eq!(with.text(), without.text());
    // A dotted capital I: Postgres may lower it to a candidate, the canonical form does not
    // match, and nothing goes to the address typed.
    forgot(&app, "ana@exİmple.com").await;
    app.jobs().drain().await.assert_all_completed();
    let sent = app.mail().sent();
    assert_eq!(sent.len(), 1, "only the account gets a mail");
    assert!(sent[0].is_to("ana@example.com"));
}

#[rwfw_macros::test(app = resets)]
async fn a_reset_from_the_request_to_the_new_password(app: TestApp) {
    let user = ana(&app).await;
    app.sign_in(user.id).await;
    let bus = app.bus().await;
    // A variant of the address finds the account; the mail goes to the address stored.
    forgot(&app, "ANA@Example.COM").await;
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<PasswordReset>(|mail| mail.to.email() == "ana@example.com" && !mail.set)
        .await;
    app.jobs().drain().await.assert_all_completed();
    let sent = app.mail().last_to("ana@example.com");
    assert_eq!(sent.subject(), "Reset your password");
    assert!(
        sent.text().contains("It works for 60 minutes"),
        "{}",
        sent.text()
    );
    let path = link_in(&app, "ana@example.com", "/auth/password/reset/");

    // The GET spends nothing, and the page leaks no Referer and is not stored.
    for _ in 0..2 {
        app.get(&path)
            .await
            .assert_ok()
            .assert_header("referrer-policy", "no-referrer")
            .assert_header("cache-control", "no-store")
            .assert_see_text("Reset your password")
            .assert_select(r#"input[autocomplete="username"][readonly]"#);
    }
    // A short password goes back to the same page by `_back`, without a Referer, and keeps the
    // token.
    app.post(&path)
        .form(&[
            ("_back", path.as_str()),
            ("password", "short"),
            ("password_confirmation", "short"),
        ])
        .await
        .assert_redirect(&path)
        .assert_errors(&["password"]);
    app.post(&path)
        .from_ip(IP)
        .form(&[
            ("_back", path.as_str()),
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/auth/login")
        .assert_flash(
            "success",
            "Your password was changed. Sign in with the new one.",
        );
    // Every session went; the event says so, and the time is kept.
    app.get("/home")
        .await
        .assert_dont_select(r#"button[title="Sign out"]"#);
    app.assert_database_count("auth_sessions", 0).await;
    bus.wait_for("auth.sessions_revoked").await;
    let changed = rwfw_core::auth::credentials_changed_at(app.db(), user.id)
        .await
        .unwrap();
    assert!(changed.is_some());
    // The link is spent; the old password is gone.
    app.get(&path).await.assert_not_found();
    sign_in(&app, "ana@example.com", PASSWORD)
        .await
        .assert_redirect("/auth/login")
        .assert_errors(&["email"]);
    sign_in(&app, "ana@example.com", NEW_PASSWORD)
        .await
        .assert_redirect("/home");
    // The notice went to the account.
    app.jobs().drain().await;
    assert_eq!(
        app.mail().last_to("ana@example.com").mailable(),
        PasswordChanged::NAME
    );
}

use rwfw_core::mail::Mailable;

#[rwfw_macros::test(app = resets)]
async fn an_expired_link_and_an_unknown_one_fail(app: TestApp) {
    ana(&app).await;
    forgot(&app, "ana@example.com").await;
    app.jobs().drain().await;
    let path = link_in(&app, "ana@example.com", "/auth/password/reset/");
    app.travel(chrono::Duration::minutes(61));
    app.get(&path)
        .await
        .assert_not_found()
        .assert_see_text("This link is invalid or has expired. If you just used it, sign in.");
    app.post(&path)
        .form(&[
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_not_found();
    app.get("/auth/password/reset/not-a-token")
        .accept_json()
        .await
        .assert_not_found()
        .assert_json("/error", "invalid_token")
        .assert_json("/hint", "sign_in_if_used");
}

#[rwfw_macros::test(app = resets)]
async fn a_fourth_link_takes_the_first_out(app: TestApp) {
    let user = ana(&app).await;
    let mut issued = Vec::new();
    for _ in 0..4 {
        issued.push(
            tokens::issue(
                app.db(),
                Purpose::PasswordReset,
                Some(user.id),
                "ana@example.com",
                None,
                3600,
            )
            .await
            .unwrap(),
        );
        app.travel(chrono::Duration::seconds(1));
    }
    let alive = |token: &str| {
        let token = token.to_string();
        let db = app.db().clone();
        async move {
            tokens::find(&db, &token, &[Purpose::PasswordReset])
                .await
                .unwrap()
                .is_some()
        }
    };
    assert!(!alive(&issued[0].token).await, "the oldest went");
    for later in &issued[1..] {
        assert!(alive(&later.token).await);
    }
}

#[rwfw_macros::test(app = resets)]
async fn a_link_made_for_the_old_address_does_not_work_after_a_change(app: TestApp) {
    let user = ana(&app).await;
    forgot(&app, "ana@example.com").await;
    app.jobs().drain().await;
    let path = link_in(&app, "ana@example.com", "/auth/password/reset/");
    let id = user.id;
    sql!("UPDATE auth_users SET email = 'ana@example.org' WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    app.get(&path).await.assert_not_found();
}

async fn add_identity(app: &TestApp, user_id: uuid::Uuid, provider: &str, verified: bool) {
    let id = uuid::Uuid::new_v4();
    let subject = format!("{provider}-{user_id}");
    let issuer = format!("https://{provider}.example.com");
    sql!(
        "INSERT INTO auth_oauth_identities (id, user_id, provider, issuer, subject, email, \
         email_verified) VALUES ({id}, {user_id}, {provider}, {issuer}, {subject}, \
         'ana@example.com', {verified})"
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

#[rwfw_macros::test(app = resets)]
async fn an_account_that_signs_in_only_by_sso_is_told_so(app: TestApp) {
    let user = ana(&app).await;
    without_password(&app, user.id).await;
    add_identity(&app, user.id, "google", true).await;
    forgot(&app, "ana@example.com").await;
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<SsoOnly>(|mail| mail.providers == ["Google"])
        .await;
    app.mail().assert_not_queued::<PasswordReset>().await;
}

async fn resets_for_sso() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.password_reset", true)
            .config("auth.password_reset_for_sso", true),
    )
    .await
}

#[rwfw_macros::test(app = resets_for_sso)]
async fn with_password_reset_for_sso_the_sso_account_gets_a_link(app: TestApp) {
    let user = ana(&app).await;
    without_password(&app, user.id).await;
    add_identity(&app, user.id, "google", true).await;
    forgot(&app, "ana@example.com").await;
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<PasswordReset>(|mail| mail.set)
        .await;
}

#[rwfw_macros::test(app = resets)]
async fn an_account_without_a_password_sets_one(app: TestApp) {
    let user = ana(&app).await;
    without_password(&app, user.id).await;
    forgot(&app, "ana@example.com").await;
    app.jobs().drain().await;
    assert_eq!(
        app.mail().last_to("ana@example.com").subject(),
        "Set your password"
    );
    let path = link_in(&app, "ana@example.com", "/auth/password/reset/");
    app.get(&path).await.assert_see_text("Set your password");
    app.post(&path)
        .form(&[
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/auth/login")
        .assert_flash("success", "Your password is set. Sign in with it.");
    // No "your password was changed": there was none.
    app.jobs().drain().await;
    app.mail().assert_not_queued::<PasswordChanged>().await;
}

#[rwfw_macros::test(app = resets)]
async fn the_reset_marks_the_account_and_clears_the_sign_in_limits(app: TestApp) {
    let user = UserFactory::new()
        .email("ana@example.com")
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    // Five wrong passwords from this address lock the pair.
    for _ in 0..5 {
        sign_in(&app, "ana@example.com", "wrong-password-1").await;
    }
    sign_in(&app, "ana@example.com", PASSWORD)
        .await
        .assert_redirect("/auth/login");
    forgot(&app, "ana@example.com").await;
    app.jobs().drain().await;
    let path = link_in(&app, "ana@example.com", "/auth/password/reset/");
    app.post(&path)
        .from_ip(IP)
        .form(&[
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/auth/login");
    sign_in(&app, "ana@example.com", NEW_PASSWORD)
        .await
        .assert_redirect("/home");
    let found = rwfw_core::auth::find_user_by_id(app.db(), user.id)
        .await
        .unwrap()
        .unwrap();
    assert!(found.email_verified, "the link proved the mailbox");
}

#[rwfw_macros::test(app = resets)]
async fn the_limits_count_with_and_without_an_account(app: TestApp) {
    for _ in 0..5 {
        forgot(&app, "nobody@example.com")
            .await
            .assert_redirect("/auth/password/forgot");
        app.travel(chrono::Duration::seconds(1));
    }
    forgot(&app, "NOBODY@example.com")
        .await
        .assert_redirect("/auth/password/forgot")
        .assert_errors(&["email"]);
}

#[rwfw_macros::test(app = resets)]
async fn the_throttle_drops_a_second_request_of_the_minute(app: TestApp) {
    ana(&app).await;
    forgot(&app, "ana@example.com").await;
    forgot(&app, "ana@example.com").await;
    app.jobs().drain().await;
    assert_eq!(app.mail().sent().len(), 1);
    // A support request has a key of its own.
    let support = LinkRequest::new(
        app.config(),
        Request::PasswordReset {
            email: "ana@example.com".into(),
            support: true,
        },
    );
    app.jobs().handle().enqueue(support).await.unwrap();
    app.jobs().drain().await;
    assert_eq!(app.mail().sent().len(), 2);
}

#[rwfw_macros::test(app = resets)]
async fn the_sixth_mail_of_the_hour_to_an_address_is_left_out(app: TestApp) {
    ana(&app).await;
    for _ in 0..6 {
        let request = LinkRequest::new(
            app.config(),
            Request::PasswordReset {
                email: "ana@example.com".into(),
                support: false,
            },
        );
        app.jobs().handle().enqueue(request).await.unwrap();
        app.jobs().drain().await;
        app.travel(chrono::Duration::seconds(61));
    }
    assert_eq!(app.mail().sent().len(), 5);
    // A support request is not counted.
    let support = LinkRequest::new(
        app.config(),
        Request::PasswordReset {
            email: "ana@example.com".into(),
            support: true,
        },
    );
    app.jobs().handle().enqueue(support).await.unwrap();
    app.jobs().drain().await;
    assert_eq!(app.mail().sent().len(), 6);
}

#[rwfw_macros::test(app = resets)]
async fn the_json_of_the_reset(app: TestApp) {
    let user = ana(&app).await;
    app.post("/auth/password/forgot")
        .json(&serde_json::json!({ "email": "ana@example.com" }))
        .await
        .assert_status(202)
        .assert_json("/status", "accepted");
    app.post("/auth/password/forgot")
        .json(&serde_json::json!({ "email": "not an email" }))
        .await
        .assert_unprocessable();
    app.jobs().drain().await;
    let path = link_in(&app, "ana@example.com", "/auth/password/reset/");
    app.get(&path)
        .accept_json()
        .await
        .assert_ok()
        .assert_json("/purpose", "password_reset")
        .assert_json("/email", "ana@example.com");
    app.post(&path)
        .json(&serde_json::json!({ "password": "short", "password_confirmation": "short" }))
        .await
        .assert_unprocessable();
    app.post(&path)
        .json(&serde_json::json!({
            "password": NEW_PASSWORD,
            "password_confirmation": NEW_PASSWORD,
        }))
        .await
        .assert_ok()
        .assert_json("/status", "password_changed")
        .assert_header("referrer-policy", "no-referrer");
    let _ = user;
}

#[rwfw_macros::test]
async fn with_the_reset_off_its_routes_do_not_exist(app: TestApp) {
    app.get("/auth/password/forgot").await.assert_not_found();
    app.post("/auth/password/forgot")
        .form(&[("email", "ana@example.com")])
        .await
        .assert_not_found();
    app.get("/auth/password/reset/x").await.assert_not_found();
    app.get("/auth/login")
        .await
        .assert_dont_see_text("Forgot your password?");
}

#[rwfw_macros::test(app = resets)]
async fn the_login_page_links_to_the_reset(app: TestApp) {
    app.get("/auth/login")
        .await
        .assert_select(r#"a[href="/auth/password/forgot"]"#);
}

/// Whoever linked a provider to someone else's account does not get in after the owner sets a new
/// password, also when the account already had the mark.
#[rwfw_macros::test(app = resets)]
async fn a_new_password_takes_out_the_identities_that_did_not_confirm_the_email(app: TestApp) {
    let user = ana(&app).await;
    let found = rwfw_core::auth::find_user_by_id(app.db(), user.id)
        .await
        .unwrap()
        .unwrap();
    assert!(found.email_verified, "the account had the mark");
    add_identity(&app, user.id, "google", true).await;
    add_identity(&app, user.id, "github", false).await;
    forgot(&app, "ana@example.com").await;
    app.jobs().drain().await;
    let path = link_in(&app, "ana@example.com", "/auth/password/reset/");
    app.post(&path)
        .form(&[
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/auth/login");
    let id = user.id;
    let left = sql!("SELECT provider FROM auth_oauth_identities WHERE user_id = {id}")
        .all(app.db())
        .await
        .unwrap();
    let left: Vec<String> = left
        .iter()
        .map(|row| row.try_get("", "provider").unwrap())
        .collect();
    assert_eq!(left, ["google"]);
}

// --- invite --------------------------------------------------------------------------------

async fn invites_only() -> TestApp {
    boot_with(TestApp::builder().config("auth.invites", true)).await
}

#[rwfw_macros::test(app = invites_only)]
async fn an_invite_sets_the_password_and_confirms_the_email(app: TestApp) {
    let txn = app.db().begin().await.unwrap();
    let user_id = mod_auth::accounts::create_without_password(&txn, "Ana", "ana@example.com")
        .await
        .unwrap();
    mod_auth::links::send_invite(app.state(), &txn, user_id)
        .await
        .unwrap();
    txn.commit().await.unwrap();
    // The same email again is taken.
    assert!(matches!(
        mod_auth::accounts::create_without_password(app.db(), "Ana", "ANA@example.com").await,
        Err(mod_auth::accounts::AccountError::EmailTaken)
    ));
    app.jobs().drain().await;
    let mail = app.mail().last_to("ana@example.com");
    assert_eq!(mail.subject(), "Set your password");
    assert!(mail.text().contains("Hello, Ana."), "{}", mail.text());
    let path = link_in(&app, "ana@example.com", "/auth/password/reset/");
    // With `password_reset` off, the page of the invite still opens.
    app.get(&path)
        .await
        .assert_ok()
        .assert_see_text("Set your password");
    app.post(&path)
        .form(&[
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/auth/login");
    let user = rwfw_core::auth::find_user_by_id(app.db(), user_id)
        .await
        .unwrap()
        .unwrap();
    assert!(user.email_verified);
    sign_in(&app, "ana@example.com", NEW_PASSWORD)
        .await
        .assert_redirect("/home");
    // Now it has a password: no second invite.
    let refused = mod_auth::links::send_invite(app.state(), app.db(), user_id)
        .await
        .unwrap_err();
    assert!(matches!(refused, mod_auth::links::LinkError::HasPassword));
}

#[rwfw_macros::test]
async fn with_invites_off_send_invite_refuses(app: TestApp) {
    let user_id = mod_auth::accounts::create_without_password(app.db(), "Ana", "ana@example.com")
        .await
        .unwrap();
    let refused = mod_auth::links::send_invite(app.state(), app.db(), user_id)
        .await
        .unwrap_err();
    assert!(matches!(refused, mod_auth::links::LinkError::Off));
}

async fn invites_and_resets() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.invites", true)
            .config("auth.password_reset", true),
    )
    .await
}

#[rwfw_macros::test(app = invites_and_resets)]
async fn a_reset_request_does_not_take_the_invite_out(app: TestApp) {
    let user_id = mod_auth::accounts::create_without_password(app.db(), "Ana", "ana@example.com")
        .await
        .unwrap();
    mod_auth::links::send_invite(app.state(), app.db(), user_id)
        .await
        .unwrap();
    app.jobs().drain().await;
    let invite = link_in(&app, "ana@example.com", "/auth/password/reset/");
    forgot(&app, "ana@example.com").await;
    app.jobs().drain().await;
    app.get(&invite).await.assert_ok();
}

// --- return_to -----------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_return_to_outside_the_app_goes_home(app: TestApp) {
    UserFactory::new()
        .email("ana@example.com")
        .password(PASSWORD)
        .create(&app)
        .await;
    // `/%09/evil.com` of a query arrives decoded, with the tab.
    for evil in [
        "/\\evil.com",
        "/\t/evil.com",
        "//evil.com",
        "https://evil.com",
    ] {
        app.post("/auth/login")
            .from("/auth/login")
            .form(&[
                ("email", "ana@example.com"),
                ("password", PASSWORD),
                ("return_to", evil),
            ])
            .await
            .assert_redirect("/home");
        app.sign_out().await;
    }
}

// --- auth.links and the boot -----------------------------------------------------------------

async fn own_links() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.password_reset", true)
            .config(
                "auth.links.password_reset",
                "https://app.example.com/reset?t={token}",
            ),
    )
    .await
}

#[rwfw_macros::test(app = own_links)]
async fn a_link_of_the_app_goes_in_the_mail(app: TestApp) {
    ana(&app).await;
    forgot(&app, "ana@example.com").await;
    app.jobs().drain().await;
    let link = app
        .mail()
        .last_to("ana@example.com")
        .link_containing("https://app.example.com/reset?t=")
        .expect("the app's own link");
    // The token of that link also opens the module's page.
    let token = link.rsplit("t=").next().unwrap();
    app.get(&format!("/auth/password/reset/{token}"))
        .await
        .assert_ok();
}

#[rwfw_macros::test]
async fn an_invalid_auth_section_stops_the_boot() {
    let Err(without_token) = TestApp::builder()
        .config("auth.links.password_reset", "/reset")
        .try_boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
    else {
        panic!("the boot took auth.links.password_reset");
    };
    assert!(
        format!("{without_token:#}")
            .contains("auth.links.password_reset is `/reset`: it carries `{token}` exactly once"),
        "{without_token:#}"
    );
    let Err(out_of_range) = TestApp::builder()
        .config("auth.password_reset_ttl", 90_000)
        .try_boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
    else {
        panic!("the boot took auth.password_reset_ttl");
    };
    assert!(
        format!("{out_of_range:#}")
            .contains("auth.password_reset_ttl is 90000: it goes from 300 to 86400 seconds"),
        "{out_of_range:#}"
    );
}
