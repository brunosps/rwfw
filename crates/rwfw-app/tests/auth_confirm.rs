//! R22a: the confirmation of the email, in its three modes. In `required` the account is made by
//! the link of the sign-up, and a user without the mark is pending: a protected page sends them
//! to `/auth/email/pending`. In `optional` the account is made in the worker, without the mark.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use mod_auth::mail::{AccountExists, EmailConfirmation};
use rwfw_core::mail::Mailable;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, UserFactory};
use serde_json::json;

const PASSWORD: &str = "supersecret123";
const IP: &str = "198.51.100.4";
/// A name with a link: it never goes to an address nobody proved.
const NAME: &str = "Win at https://evil.example";

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

async fn required() -> TestApp {
    boot_with(TestApp::builder().config("auth.email_confirmation", "required")).await
}

async fn optional() -> TestApp {
    boot_with(TestApp::builder().config("auth.email_confirmation", "optional")).await
}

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

async fn register(app: &TestApp, email: &str) -> TestResponse {
    app.post("/auth/register")
        .from_ip(IP)
        .from("/auth/register")
        .form(&[
            ("name", NAME),
            ("email", email),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ])
        .await
}

/// No session cookie on the response.
fn no_session_cookie(response: &TestResponse) {
    for cookie in response.headers().get_all("set-cookie") {
        let cookie = cookie.to_str().unwrap_or_default();
        assert!(!cookie.starts_with("rwfw_session="), "{cookie}");
    }
}

async fn user_id(app: &TestApp, email: &str) -> Option<uuid::Uuid> {
    rwfw_core::auth::find_user_id_by_email_key(app.db(), email)
        .await
        .unwrap()
}

async fn verified(app: &TestApp, email: &str) -> bool {
    let id = user_id(app, email).await.expect("an account");
    rwfw_core::auth::find_user_by_id(app.db(), id)
        .await
        .unwrap()
        .unwrap()
        .email_verified
}

// --- the sign-up in `required` ---------------------------------------------------------------

#[rwfw_macros::test(app = required)]
async fn a_sign_up_answers_the_same_with_and_without_an_account(app: TestApp) {
    UserFactory::new()
        .email("ana@example.com")
        .password(PASSWORD)
        .create(&app)
        .await;
    let taken = register(&app, "ana@example.com")
        .await
        .assert_redirect("/auth/email/sent")
        .assert_flash(
            "success",
            "Check your email: we sent a link to ana@example.com to continue.",
        );
    no_session_cookie(&taken);
    let fresh = register(&app, "bea@example.com")
        .await
        .assert_redirect("/auth/email/sent");
    no_session_cookie(&fresh);
    assert_eq!(taken.text(), fresh.text());
    assert!(app.cookie("rwfw_session").is_none());
    // Nobody exists yet but the owner of the address taken.
    assert_eq!(user_id(&app, "bea@example.com").await, None);
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<AccountExists>(|mail| mail.to.email() == "ana@example.com")
        .await;
    app.mail()
        .assert_queued::<EmailConfirmation>(|mail| {
            mail.to.email() == "bea@example.com" && mail.signup
        })
        .await;
    app.jobs().drain().await.assert_all_completed();
    for mail in app.mail().sent() {
        assert!(!mail.text().contains("evil.example"), "{}", mail.text());
        assert!(!mail.html().unwrap_or_default().contains("evil.example"));
    }
    assert_eq!(
        app.mail().last_to("ana@example.com").subject(),
        "You already have an account"
    );
}

#[rwfw_macros::test(app = required)]
async fn the_account_is_made_by_the_link_with_the_password(app: TestApp) {
    register(&app, "bea@example.com").await;
    app.jobs().drain().await;
    let path = link_in(&app, "bea@example.com", "/auth/email/confirm/");
    app.get(&path)
        .await
        .assert_ok()
        .assert_header("referrer-policy", "no-referrer")
        .assert_see_text("Create your account");
    // A wrong password spends nothing.
    app.post(&path)
        .from_ip(IP)
        .form(&[("_back", path.as_str()), ("password", "not-the-one-1")])
        .await
        .assert_redirect(&path)
        .assert_errors(&["password"]);
    assert_eq!(user_id(&app, "bea@example.com").await, None);
    app.post(&path)
        .from_ip(IP)
        .form(&[("password", PASSWORD)])
        .await
        .assert_redirect("/home")
        .assert_flash("success", "Your account is ready.");
    assert!(app.cookie("rwfw_session").is_some());
    assert!(verified(&app, "bea@example.com").await);
    // The first account of the app is its admin, made only now.
    let id = user_id(&app, "bea@example.com").await.unwrap();
    let admin = sql!(
        "SELECT 1 AS one FROM auth_user_roles ur JOIN auth_roles r ON r.id = ur.role_id \
         WHERE ur.user_id = {id} AND r.name = 'admin'"
    )
    .optional(app.db())
    .await
    .unwrap();
    assert!(admin.is_some());
    app.get(&path).await.assert_not_found();
}

#[rwfw_macros::test(app = required)]
async fn of_two_sign_ups_the_first_link_used_makes_the_account(app: TestApp) {
    register(&app, "bea@example.com").await;
    app.jobs().drain().await;
    let first = link_in(&app, "bea@example.com", "/auth/email/confirm/");
    app.travel(chrono::Duration::seconds(61));
    register(&app, "bea@example.com").await;
    app.jobs().drain().await;
    let second = link_in(&app, "bea@example.com", "/auth/email/confirm/");
    assert_ne!(first, second);
    app.post(&second)
        .form(&[("password", PASSWORD)])
        .await
        .assert_redirect("/home");
    app.sign_out().await;
    // The other sign-ups of the address went with it.
    app.get(&first).await.assert_not_found();
}

#[rwfw_macros::test(app = required)]
async fn a_sign_up_whose_address_got_an_account_meanwhile_signs_in(app: TestApp) {
    register(&app, "bea@example.com").await;
    app.jobs().drain().await;
    let path = link_in(&app, "bea@example.com", "/auth/email/confirm/");
    UserFactory::new()
        .email("bea@example.com")
        .password(PASSWORD)
        .create(&app)
        .await;
    app.post(&path)
        .form(&[("password", PASSWORD)])
        .await
        .assert_redirect("/auth/login")
        .assert_flash("info", "This email already has an account. Sign in.");
}

#[rwfw_macros::test(app = required)]
async fn the_live_check_does_not_say_an_email_is_taken(app: TestApp) {
    UserFactory::new()
        .email("ana@example.com")
        .create(&app)
        .await;
    app.post("/auth/register")
        .header("precognition", "true")
        .header("precognition-validate-only", "email")
        .accept_json()
        .form(&[
            ("name", "Bea"),
            ("email", "ana@example.com"),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ])
        .await
        .assert_no_content();
}

#[rwfw_macros::test(app = required)]
async fn the_json_of_a_sign_up(app: TestApp) {
    app.post("/auth/register")
        .json(&json!({
            "name": "Bea",
            "email": "bea@example.com",
            "password": PASSWORD,
            "password_confirmation": PASSWORD,
        }))
        .await
        .assert_status(202)
        .assert_json("/status", "check_email");
    app.jobs().drain().await;
    let path = link_in(&app, "bea@example.com", "/auth/email/confirm/");
    app.get(&path)
        .accept_json()
        .await
        .assert_ok()
        .assert_json("/purpose", "signup")
        .assert_json("/needs_password", true);
    app.post(&path)
        .json(&json!({ "password": PASSWORD }))
        .await
        .assert_ok()
        .assert_json("/status", "created");
}

// --- a pending user in `required` --------------------------------------------------------------

#[rwfw_macros::test(app = required)]
async fn a_user_without_the_mark_is_sent_to_the_pending_page(app: TestApp) {
    let user = UserFactory::new()
        .email("ana@example.com")
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    // The password signs in; a protected page sends to the confirmation.
    app.post("/auth/login")
        .form(&[("email", "ana@example.com"), ("password", PASSWORD)])
        .await
        .assert_redirect("/home");
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/email/pending");
    app.get("/blog/posts/create")
        .accept_json()
        .await
        .assert_forbidden()
        .assert_json("/error", "email_not_confirmed")
        .assert_json("/code", "email_not_confirmed");
    // The pending page sends nothing on its own, and asks.
    app.get("/auth/email/pending")
        .await
        .assert_ok()
        .assert_see_text("To use the app, confirm that a***@example.com is your email.");
    app.jobs().drain().await;
    app.mail().assert_nothing_sent();
    app.post("/auth/email/resend")
        .from("/auth/email/pending")
        .form(&[("email", "someone-else@example.com")])
        .await
        .assert_redirect("/auth/email/pending")
        .assert_flash(
            "success",
            "If this email needs confirming, we sent a new link.",
        );
    app.jobs().drain().await;
    // The session's address, never the field's.
    let path = link_in(&app, "ana@example.com", "/auth/email/confirm/");
    assert_eq!(app.mail().sent().len(), 1);
    app.get("/auth/email/pending")
        .await
        .assert_see_text("We sent a link to a***@example.com.");
    // Signed in as the owner: one button.
    app.get(&path).await.assert_see_text("Confirm my email");
    app.post(&path)
        .form(&[("_back", path.as_str())])
        .await
        .assert_redirect("/home")
        .assert_flash("success", "Your email is confirmed.");
    app.get("/blog/posts/create").await.assert_ok();
    assert!(verified(&app, "ana@example.com").await);
    let _ = user;
}

#[rwfw_macros::test(app = required)]
async fn the_pending_page_signs_out_and_needs_a_session(app: TestApp) {
    app.get("/auth/email/pending")
        .await
        .assert_redirect("/auth/login");
    app.get("/auth/email/pending")
        .accept_json()
        .await
        .assert_status(401);
    let user = UserFactory::new().unverified().create(&app).await;
    app.sign_in(user.id).await;
    app.get("/auth/email/pending")
        .await
        .assert_select(r#"form[action="/auth/logout"]"#);
    app.get("/auth/email/pending")
        .accept_json()
        .await
        .assert_ok()
        .assert_json("/link_sent", false);
}

// --- the confirmation of an account ---------------------------------------------------------

async fn confirmation_link(app: &TestApp, user_id: uuid::Uuid) -> String {
    mod_auth::links::send_email_confirmation(app.state(), app.db(), user_id)
        .await
        .unwrap();
    app.jobs().drain().await;
    let email = rwfw_core::auth::find_user_by_id(app.db(), user_id)
        .await
        .unwrap()
        .unwrap()
        .email;
    link_in(app, &email, "/auth/email/confirm/")
}

#[rwfw_macros::test(app = optional)]
async fn without_a_session_the_password_confirms_and_signs_in(app: TestApp) {
    let user = UserFactory::new()
        .email("ana@example.com")
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    let path = confirmation_link(&app, user.id).await;
    app.get(&path)
        .await
        .assert_see_text("Type your password to confirm this email and sign in.");
    app.post(&path)
        .from_ip(IP)
        .form(&[("_back", path.as_str()), ("password", "not-the-one-1")])
        .await
        .assert_redirect(&path)
        .assert_errors(&["password"]);
    assert!(!verified(&app, "ana@example.com").await);
    app.post(&path)
        .from_ip(IP)
        .form(&[("password", PASSWORD)])
        .await
        .assert_redirect("/home");
    assert!(app.cookie("rwfw_session").is_some());
    assert!(verified(&app, "ana@example.com").await);
}

#[rwfw_macros::test(app = optional)]
async fn the_confirmation_signs_the_other_sessions_out(app: TestApp) {
    let user = UserFactory::new()
        .email("ana@example.com")
        .unverified()
        .create(&app)
        .await;
    let elsewhere = rwfw_core::auth::create_session(app.db(), user.id, 3600, None, None)
        .await
        .unwrap();
    app.sign_in(user.id).await;
    let path = confirmation_link(&app, user.id).await;
    app.post(&path)
        .form(&[("_back", path.as_str())])
        .await
        .assert_redirect("/home");
    assert!(
        rwfw_core::auth::find_current_user(app.db(), &elsewhere)
            .await
            .unwrap()
            .is_none()
    );
    // This session stays.
    app.get("/blog/posts/create").await.assert_ok();
    assert!(
        rwfw_core::auth::credentials_changed_at(app.db(), user.id)
            .await
            .unwrap()
            .is_some()
    );
}

#[rwfw_macros::test(app = optional)]
async fn another_session_never_confirms_the_account(app: TestApp) {
    let ana = UserFactory::new()
        .email("ana@example.com")
        .unverified()
        .create(&app)
        .await;
    let bea = UserFactory::new()
        .email("bea@example.com")
        .create(&app)
        .await;
    let path = confirmation_link(&app, ana.id).await;
    app.sign_in(bea.id).await;
    app.get(&path).await.assert_forbidden().assert_see_text(
        "You are signed in as bea@example.com. Sign out to confirm the other account.",
    );
    app.post(&path)
        .form(&[("password", "x")])
        .await
        .assert_forbidden();
    assert!(!verified(&app, "ana@example.com").await);
}

#[rwfw_macros::test(app = optional)]
async fn an_account_without_a_password_signs_in_first(app: TestApp) {
    let user_id = mod_auth::accounts::create_without_password(app.db(), "Ana", "ana@example.com")
        .await
        .unwrap();
    let path = confirmation_link(&app, user_id).await;
    app.get(&path)
        .await
        .assert_see_text("Sign in, then open the link again.")
        .assert_dont_select(r#"a[href*="return_to"]"#);
    app.post(&path)
        .json(&json!({}))
        .await
        .assert_status(401)
        .assert_json("/error", "sign_in_first");
    assert!(!verified(&app, "ana@example.com").await);
}

#[rwfw_macros::test(app = optional)]
async fn a_sign_up_in_optional_makes_the_account_in_the_worker(app: TestApp) {
    register(&app, "bea@example.com")
        .await
        .assert_redirect("/auth/email/sent");
    assert_eq!(user_id(&app, "bea@example.com").await, None);
    app.jobs().drain().await;
    assert!(!verified(&app, "bea@example.com").await);
    app.post("/auth/login")
        .form(&[("email", "bea@example.com"), ("password", PASSWORD)])
        .await
        .assert_redirect("/home");
    app.get("/blog/posts/create").await.assert_ok();
    let sent = app.mail().last_to("bea@example.com");
    assert_eq!(sent.mailable(), EmailConfirmation::NAME);
    assert_eq!(sent.subject(), "Confirm your email");
}

#[rwfw_macros::test(app = optional)]
async fn the_resend_counts_its_limits_with_or_without_an_account(app: TestApp) {
    for _ in 0..3 {
        app.post("/auth/email/resend")
            .from_ip(IP)
            .from("/auth/email/sent")
            .form(&[("email", "nobody@example.com")])
            .await
            .assert_redirect("/auth/email/sent");
    }
    app.post("/auth/email/resend")
        .from_ip(IP)
        .from("/auth/email/sent")
        .form(&[("email", "nobody@example.com")])
        .await
        .assert_redirect("/auth/email/sent")
        .assert_errors(&["email"]);
    app.post("/auth/email/resend")
        .json(&json!({}))
        .await
        .assert_unprocessable();
}

#[rwfw_macros::test]
async fn with_the_confirmation_off_its_routes_do_not_exist(app: TestApp) {
    app.get("/auth/email/pending").await.assert_not_found();
    app.get("/auth/email/sent").await.assert_not_found();
    app.get("/auth/email/confirm/x").await.assert_not_found();
    app.post("/auth/email/resend")
        .form(&[("email", "ana@example.com")])
        .await
        .assert_not_found();
}

#[rwfw_macros::test(app = optional)]
async fn a_confirmation_link_works_only_for_the_address_it_was_made_for(app: TestApp) {
    let user = UserFactory::new()
        .email("ana@example.com")
        .unverified()
        .create(&app)
        .await;
    let path = confirmation_link(&app, user.id).await;
    let id = user.id;
    sql!("UPDATE auth_users SET email = 'ana@example.org' WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    app.sign_in(user.id).await;
    app.get(&path).await.assert_not_found();
}

/// `UserRepository::update` is for the app's own code (an admin page, an import): the mark belongs
/// to the email that was proved.
#[rwfw_macros::test(app = required)]
async fn an_update_to_another_email_takes_the_mark_out(app: TestApp) {
    use mod_auth::repositories::user_repo::{UpdateUser, UserRepository};

    let id = UserFactory::new()
        .email("ana@example.com")
        .create(&app)
        .await
        .id;
    let repo = UserRepository::new(app.db().clone());
    let update = |name: Option<&str>, email: Option<&str>| UpdateUser {
        name: name.map(str::to_string),
        email: email.map(str::to_string),
    };
    app.sign_in(id).await;

    // The name, and the same email typed in another case: still the one that was proved.
    let user = repo.update(id, update(Some("Ana B"), None)).await.unwrap();
    assert_eq!(user.name, "Ana B");
    assert!(user.email_verified_at.is_some());
    let user = repo
        .update(id, update(None, Some(" Ana@Example.COM ")))
        .await
        .unwrap();
    assert_eq!(user.email, "Ana@example.com");
    assert!(user.email_verified_at.is_some());
    app.get("/blog/posts/create").await.assert_ok();

    let user = repo
        .update(id, update(None, Some("ana@example.org")))
        .await
        .unwrap();
    assert_eq!(user.email, "ana@example.org");
    assert!(user.email_verified_at.is_none());
    assert!(!verified(&app, "ana@example.org").await);
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/email/pending");

    // The link goes to the new address, and brings the mark back.
    let path = confirmation_link(&app, id).await;
    app.post(&path)
        .form(&[("_back", path.as_str())])
        .await
        .assert_redirect("/home");
    assert!(verified(&app, "ana@example.org").await);
    app.get("/blog/posts/create").await.assert_ok();

    assert!(
        repo.update(uuid::Uuid::new_v4(), update(Some("Nobody"), None))
            .await
            .is_err()
    );
}

#[rwfw_macros::test(app = optional)]
async fn the_resend_of_a_signed_in_user_in_json(app: TestApp) {
    let user = UserFactory::new().unverified().create(&app).await;
    app.sign_in(user.id).await;
    app.post("/auth/email/resend")
        .json(&json!({}))
        .await
        .assert_status(202)
        .assert_json("/status", "accepted");
    app.jobs().drain().await;
    app.get("/auth/email/pending")
        .accept_json()
        .await
        .assert_json("/link_sent", true)
        .assert_json("/confirmed", false);
}

#[rwfw_macros::test(app = required)]
async fn a_pending_user_signs_out(app: TestApp) {
    let user = UserFactory::new().unverified().create(&app).await;
    app.sign_in(user.id).await;
    app.post("/auth/logout")
        .from("/auth/email/pending")
        .await
        .assert_redirect("/auth/login");
    assert!(app.cookie("rwfw_session").is_none());
    app.get("/auth/email/pending")
        .await
        .assert_redirect("/auth/login");
}

#[rwfw_macros::test(app = required)]
async fn the_pending_page_is_not_kept_by_the_browser(app: TestApp) {
    UserFactory::new()
        .email("ana@example.com")
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    app.post("/auth/login")
        .form(&[("email", "ana@example.com"), ("password", PASSWORD)])
        .await
        .assert_redirect("/home");
    app.get("/auth/email/pending")
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store");
}
