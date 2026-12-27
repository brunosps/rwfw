//! R22a: the change of an account's email and its undo. The change asks for the mark and the
//! current password, goes through the worker, and happens when the owner opens the link to the
//! new address. The old address gets a notice with a 7-day undo, which gives the account back to
//! it and asks for a new password.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use mod_auth::mail::{AccountExists, EmailChange, EmailChangeRequested, EmailChanged};
use rwfw_core::mail::Mailable;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, TestUser, UserFactory};
use serde_json::json;

const PASSWORD: &str = "supersecret123";
const NEW_PASSWORD: &str = "a-brand-new-one-42";
const IP: &str = "198.51.100.4";
const OLD: &str = "ana@example.com";
const NEW: &str = "ana.new@example.org";

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

async fn changes() -> TestApp {
    boot_with(TestApp::builder().config("auth.email_change", true)).await
}

async fn changes_and_resets() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.email_change", true)
            .config("auth.password_reset", true),
    )
    .await
}

async fn ana(app: &TestApp) -> TestUser {
    UserFactory::new()
        .name("Ana")
        .email(OLD)
        .password(PASSWORD)
        .create(app)
        .await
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

async fn ask(app: &TestApp, email: &str, password: &str) -> TestResponse {
    app.post("/auth/email/change")
        .from_ip(IP)
        .from("/auth/email/change")
        .form(&[("email", email), ("password", password)])
        .await
}

async fn sign_in(app: &TestApp, email: &str, password: &str) -> TestResponse {
    app.post("/auth/login")
        .from_ip(IP)
        .from("/auth/login")
        .form(&[("email", email), ("password", password)])
        .await
}

async fn email_of(app: &TestApp, user_id: uuid::Uuid) -> String {
    rwfw_core::auth::find_user_by_id(app.db(), user_id)
        .await
        .unwrap()
        .unwrap()
        .email
}

/// Ask for the change to `new` as `user` (signed in), and return the path of the link.
async fn change_link(app: &TestApp, user: &TestUser, new: &str) -> String {
    app.sign_in(user.id).await;
    ask(app, new, PASSWORD)
        .await
        .assert_redirect("/auth/email/change");
    app.jobs().drain().await.assert_all_completed();
    link_in(app, new, "/auth/email/change/")
}

#[rwfw_macros::test(app = changes)]
async fn a_change_from_the_request_to_the_link(app: TestApp) {
    let user = ana(&app).await;
    let elsewhere = rwfw_core::auth::create_session(app.db(), user.id, 3600, None, None)
        .await
        .unwrap();
    app.sign_in(user.id).await;
    let bus = app.bus().await;
    app.get("/auth/email/change")
        .await
        .assert_ok()
        .assert_select(r#"input[name="email"]"#)
        .assert_select(r#"input[name="password"][autocomplete="current-password"]"#);
    // A wrong password, and the same address in another form.
    ask(&app, NEW, "not-the-one-1")
        .await
        .assert_redirect("/auth/email/change")
        .assert_errors(&["password"]);
    ask(&app, "ANA@example.com", PASSWORD)
        .await
        .assert_redirect("/auth/email/change")
        .assert_errors(&["email"]);
    ask(&app, NEW, PASSWORD)
        .await
        .assert_redirect("/auth/email/change")
        .assert_flash(
            "success",
            "We sent a link to the new address. The change happens when you open it.",
        );
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<EmailChange>(|mail| mail.to.email() == NEW)
        .await;
    app.mail()
        .assert_queued::<EmailChangeRequested>(|mail| {
            mail.to.email() == OLD && mail.new_email == "a***@example.org"
        })
        .await;
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(app.mail().last_to(NEW).subject(), "Confirm your new email");
    let path = link_in(&app, NEW, "/auth/email/change/");
    // Nothing changed yet.
    assert_eq!(email_of(&app, user.id).await, OLD);

    app.get(&path)
        .await
        .assert_ok()
        .assert_header("referrer-policy", "no-referrer")
        .assert_see_text("Use a***@example.org");
    app.post(&path)
        .await
        .assert_redirect("/home")
        .assert_flash("success", &format!("Your email is now {NEW}."));
    assert_eq!(email_of(&app, user.id).await, NEW);
    // The other session went; this one stays; the event went out.
    assert!(
        rwfw_core::auth::find_current_user(app.db(), &elsewhere)
            .await
            .unwrap()
            .is_none()
    );
    app.get("/blog/posts/create").await.assert_ok();
    bus.wait_for("auth.sessions_revoked").await;
    // The link is spent; the old address no longer signs in, the new one does.
    app.get(&path).await.assert_not_found();
    app.sign_out().await;
    sign_in(&app, OLD, PASSWORD)
        .await
        .assert_redirect("/auth/login");
    sign_in(&app, NEW, PASSWORD).await.assert_redirect("/home");
    // The old address got the notice with the undo.
    app.jobs().drain().await;
    let notice = app.mail().last_to(OLD);
    assert_eq!(notice.mailable(), EmailChanged::NAME);
    assert!(notice.link_containing("/auth/email/revert/").is_some());
}

#[rwfw_macros::test(app = changes)]
async fn a_new_address_in_use_gets_a_notice_instead_of_a_link(app: TestApp) {
    let user = ana(&app).await;
    UserFactory::new().email(NEW).create(&app).await;
    app.sign_in(user.id).await;
    ask(&app, NEW, PASSWORD).await.assert_flash(
        "success",
        "We sent a link to the new address. The change happens when you open it.",
    );
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<AccountExists>(|mail| mail.to.email() == NEW)
        .await;
    app.mail().assert_not_queued::<EmailChange>().await;
    app.jobs().drain().await;
    assert_eq!(
        app.mail().last_to(OLD).mailable(),
        EmailChangeRequested::NAME
    );
}

#[rwfw_macros::test(app = changes)]
async fn an_address_taken_before_the_link_is_used_is_refused(app: TestApp) {
    let user = ana(&app).await;
    let path = change_link(&app, &user, NEW).await;
    UserFactory::new().email(NEW).create(&app).await;
    app.post(&path)
        .await
        .assert_status(409)
        .assert_see_text("This email is already in use");
    assert_eq!(email_of(&app, user.id).await, OLD);
}

#[rwfw_macros::test(app = changes)]
async fn the_link_asks_for_the_owner_session(app: TestApp) {
    let user = ana(&app).await;
    let path = change_link(&app, &user, NEW).await;
    app.sign_out().await;
    app.get(&path)
        .await
        .assert_ok()
        .assert_see_text("Sign in, then open the link again.")
        .assert_dont_select(r#"a[href*="return_to"]"#);
    app.post(&path)
        .await
        .assert_redirect(&path)
        .assert_flash("info", "Sign in, then open the link again.");
    app.post(&path)
        .json(&json!({}))
        .await
        .assert_status(401)
        .assert_json("/error", "sign_in_first");
    let bea = UserFactory::new()
        .email("bea@example.com")
        .create(&app)
        .await;
    app.sign_in(bea.id).await;
    app.get(&path).await.assert_forbidden().assert_see_text(
        "You are signed in as bea@example.com. Sign out to change the other account's email.",
    );
    app.post(&path).await.assert_forbidden();
    assert_eq!(email_of(&app, user.id).await, OLD);
    // The owner still uses it.
    app.sign_in(user.id).await;
    app.post(&path).await.assert_redirect("/home");
}

#[rwfw_macros::test(app = changes)]
async fn an_account_without_the_mark_confirms_first(app: TestApp) {
    let user = UserFactory::new()
        .email(OLD)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    app.sign_in(user.id).await;
    app.get("/auth/email/change")
        .await
        .assert_see_text("Confirm your email first")
        .assert_dont_select(r#"input[name="password"]"#);
    app.post("/auth/email/change")
        .json(&json!({ "email": NEW, "password": PASSWORD }))
        .await
        .assert_forbidden()
        .assert_json("/error", "email_not_confirmed");
    app.jobs().drain().await;
    app.mail().assert_nothing_sent();
}

#[rwfw_macros::test(app = changes)]
async fn an_sso_account_and_an_invite_cannot_change(app: TestApp) {
    let user = ana(&app).await;
    let id = user.id;
    sql!("UPDATE auth_users SET password_hash = NULL WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    app.sign_in(user.id).await;
    app.get("/auth/email/change")
        .await
        .assert_see_text("Set your password first");
    let identity = uuid::Uuid::new_v4();
    let yes = true;
    sql!(
        "INSERT INTO auth_oauth_identities (id, user_id, provider, issuer, subject, email, \
         email_verified) VALUES ({identity}, {id}, 'google', 'https://google.example.com', \
         'g-1', 'ana@example.com', {yes})"
    )
    .execute(app.db())
    .await
    .unwrap();
    app.get("/auth/email/change")
        .await
        .assert_see_text("Your account signs in with SSO; its email comes from the provider.");
    app.post("/auth/email/change")
        .json(&json!({ "email": NEW, "password": "anything" }))
        .await
        .assert_forbidden()
        .assert_json("/error", "no_password");
}

#[rwfw_macros::test(app = changes)]
async fn the_requests_are_limited_by_user(app: TestApp) {
    let user = ana(&app).await;
    app.sign_in(user.id).await;
    for n in 0..5 {
        ask(&app, &format!("new{n}@example.org"), PASSWORD)
            .await
            .assert_redirect("/auth/email/change")
            .assert_no_errors();
    }
    ask(&app, "new5@example.org", PASSWORD)
        .await
        .assert_redirect("/auth/email/change")
        .assert_errors(&["email"]);
}

#[rwfw_macros::test(app = changes)]
async fn the_json_of_a_change_and_of_its_undo(app: TestApp) {
    let user = ana(&app).await;
    app.sign_in(user.id).await;
    app.post("/auth/email/change")
        .json(&json!({ "email": NEW, "password": "not-the-one-1" }))
        .await
        .assert_status(401);
    app.post("/auth/email/change")
        .json(&json!({ "email": NEW, "password": PASSWORD }))
        .await
        .assert_status(202)
        .assert_json("/status", "accepted");
    app.jobs().drain().await;
    let path = link_in(&app, NEW, "/auth/email/change/");
    app.get(&path)
        .accept_json()
        .await
        .assert_ok()
        .assert_json("/new_email", "a***@example.org");
    app.post(&path)
        .json(&json!({}))
        .await
        .assert_ok()
        .assert_json("/status", "changed")
        .assert_json("/email", NEW);
    app.jobs().drain().await;
    let undo = link_in(&app, OLD, "/auth/email/revert/");
    app.sign_out().await;
    app.get(&undo)
        .accept_json()
        .await
        .assert_ok()
        .assert_json("/new_email", "a***@example.org");
    let reverted = app
        .post(&undo)
        .json(&json!({}))
        .await
        .assert_ok()
        .assert_json("/status", "reverted")
        .json_value();
    let set_password = reverted["set_password"].as_str().unwrap();
    assert!(
        set_password.starts_with("/auth/password/reset/"),
        "{set_password}"
    );
    app.get("/auth/email/revert/not-a-token")
        .accept_json()
        .await
        .assert_not_found()
        .assert_json("/error", "invalid_token");
}

// --- the undo ----------------------------------------------------------------------------------

async fn changed(app: &TestApp, user: &TestUser) -> String {
    let path = change_link(app, user, NEW).await;
    app.post(&path).await.assert_redirect("/home");
    app.jobs().drain().await;
    link_in(app, OLD, "/auth/email/revert/")
}

async fn changes_and_codes() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.email_change", true)
            .config("auth.second_factor.enabled", true),
    )
    .await
}

/// R39: an authenticator turned on after the change may be of whoever changed the email.
#[rwfw_macros::test(app = changes_and_codes)]
async fn the_undo_takes_out_a_second_factor_turned_on_after_the_change(app: TestApp) {
    let user = ana(&app).await;
    let undo = changed(&app, &user).await;
    app.travel(chrono::Duration::minutes(1));
    app.second_factor(user.id).await;
    app.post(&undo).await;
    let on = mod_auth::second_factor::is_on(app.db(), user.id).await;
    assert!(!on.unwrap());
}

#[rwfw_macros::test(app = changes_and_codes)]
async fn the_undo_leaves_a_second_factor_of_before_the_change(app: TestApp) {
    let user = ana(&app).await;
    app.second_factor(user.id).await;
    app.travel(chrono::Duration::minutes(1));
    let undo = changed(&app, &user).await;
    app.post(&undo).await;
    let on = mod_auth::second_factor::is_on(app.db(), user.id).await;
    assert!(on.unwrap());
}

#[rwfw_macros::test(app = changes)]
async fn the_undo_gives_the_account_back_and_asks_for_a_password(app: TestApp) {
    let user = ana(&app).await;
    let undo = changed(&app, &user).await;
    let id = user.id;
    let identity = uuid::Uuid::new_v4();
    let yes = true;
    sql!(
        "INSERT INTO auth_oauth_identities (id, user_id, provider, issuer, subject, email, \
         email_verified) VALUES ({identity}, {id}, 'google', 'https://google.example.com', \
         'planted', 'ana.new@example.org', {yes})"
    )
    .execute(app.db())
    .await
    .unwrap();
    let bus = app.bus().await;
    // Without a session, from the old address.
    app.sign_out().await;
    app.get(&undo)
        .await
        .assert_ok()
        .assert_header("referrer-policy", "no-referrer")
        .assert_see_text(
            "Undo the change of your account's email to a***@example.org? This signs out every \
             device and asks for a new password.",
        );
    let response = app.post(&undo).from_ip(IP).await;
    assert!(response.status().is_redirection());
    let set_password = response.header("location").unwrap().to_string();
    assert!(
        set_password.starts_with("/auth/password/reset/"),
        "{set_password}"
    );
    assert_eq!(email_of(&app, user.id).await, OLD);
    let found = rwfw_core::auth::find_user_by_id(app.db(), user.id)
        .await
        .unwrap()
        .unwrap();
    assert!(found.email_verified);
    app.assert_database_count("auth_sessions", 0).await;
    app.assert_database_count("auth_oauth_identities", 0).await;
    bus.wait_for("auth.sessions_revoked").await;
    // Nobody signs in until the password is set; the undo is spent.
    sign_in(&app, NEW, PASSWORD)
        .await
        .assert_redirect("/auth/login");
    sign_in(&app, OLD, PASSWORD)
        .await
        .assert_redirect("/auth/login");
    app.get(&undo).await.assert_not_found();
    app.get(&set_password)
        .await
        .assert_ok()
        .assert_see_text("Set your password");
    app.post(&set_password)
        .form(&[
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/auth/login");
    sign_in(&app, OLD, NEW_PASSWORD)
        .await
        .assert_redirect("/home");
}

#[rwfw_macros::test(app = changes)]
async fn a_second_change_keeps_the_first_undo(app: TestApp) {
    let user = ana(&app).await;
    let undo = changed(&app, &user).await;
    // A second change, from the new address to a third one.
    let third = "ana.third@example.net";
    app.sign_in(user.id).await;
    ask(&app, third, PASSWORD).await.assert_no_errors();
    app.jobs().drain().await;
    let path = link_in(&app, third, "/auth/email/change/");
    app.post(&path).await.assert_redirect("/home");
    app.jobs().drain().await;
    // The notice to the second address carries no undo of its own.
    let notice = app.mail().last_to(NEW);
    assert_eq!(notice.mailable(), EmailChanged::NAME);
    assert!(notice.link_containing("/auth/email/revert/").is_none());
    assert_eq!(email_of(&app, user.id).await, third);
    // The first undo gives the account back to the first address.
    app.sign_out().await;
    app.post(&undo).await;
    assert_eq!(email_of(&app, user.id).await, OLD);
}

#[rwfw_macros::test(app = changes)]
async fn the_old_address_stays_reserved_while_the_undo_lives(app: TestApp) {
    let user = ana(&app).await;
    let undo = changed(&app, &user).await;
    app.sign_out().await;
    app.post("/auth/register")
        .from("/auth/register")
        .form(&[
            ("name", "Mallory"),
            ("email", OLD),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ])
        .await
        .assert_redirect("/auth/register")
        .assert_errors(&["email"]);
    assert!(matches!(
        mod_auth::accounts::create_without_password(app.db(), "Mallory", OLD).await,
        Err(mod_auth::accounts::AccountError::EmailTaken)
    ));
    // Seven days later the undo is gone, and so is the reservation.
    app.travel(chrono::Duration::days(7) + chrono::Duration::minutes(1));
    app.get(&undo).await.assert_not_found();
    mod_auth::accounts::create_without_password(app.db(), "Bea", OLD)
        .await
        .unwrap();
}

#[rwfw_macros::test(app = changes_and_resets)]
async fn a_reset_cancels_a_pending_change_but_not_the_undo(app: TestApp) {
    let user = ana(&app).await;
    let undo = changed(&app, &user).await;
    // A pending change to a third address.
    let third = "ana.third@example.net";
    app.sign_in(user.id).await;
    ask(&app, third, PASSWORD).await;
    app.jobs().drain().await;
    let pending = link_in(&app, third, "/auth/email/change/");
    // A reset by the current address.
    app.post("/auth/password/forgot")
        .from("/auth/password/forgot")
        .form(&[("email", NEW)])
        .await;
    app.jobs().drain().await;
    let reset = link_in(&app, NEW, "/auth/password/reset/");
    app.post(&reset)
        .form(&[
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_redirect("/auth/login");
    app.sign_in(user.id).await;
    app.get(&pending).await.assert_not_found();
    app.sign_out().await;
    app.get(&undo).await.assert_ok();
    // After two changes and a reset by the new address, the undo gives back the first one.
    app.post(&undo).await;
    assert_eq!(email_of(&app, user.id).await, OLD);
}

#[rwfw_macros::test]
async fn with_the_change_off_its_routes_do_not_exist(app: TestApp) {
    let user = ana(&app).await;
    app.sign_in(user.id).await;
    app.get("/auth/email/change").await.assert_not_found();
    app.post("/auth/email/change")
        .form(&[("email", NEW), ("password", PASSWORD)])
        .await
        .assert_not_found();
    app.get("/auth/email/change/x").await.assert_not_found();
    app.get("/auth/email/revert/x").await.assert_not_found();
}

#[rwfw_macros::test(app = changes)]
async fn a_wrong_password_counts_in_the_limit(app: TestApp) {
    let user = ana(&app).await;
    app.sign_in(user.id).await;
    for _ in 0..5 {
        ask(&app, NEW, "not-the-one-1")
            .await
            .assert_errors(&["password"]);
    }
    ask(&app, NEW, PASSWORD)
        .await
        .assert_redirect("/auth/email/change")
        .assert_errors(&["email"]);
    app.jobs().drain().await;
    app.mail().assert_nothing_sent();
}

#[rwfw_macros::test(app = changes)]
async fn the_notice_to_the_current_address_is_not_limited(app: TestApp) {
    let user = ana(&app).await;
    let key = rwfw_core::auth::email_key(OLD);
    for _ in 0..5 {
        app.state()
            .limits
            .rate("auth.mail.to")
            .hit(&key)
            .await
            .unwrap();
    }
    app.sign_in(user.id).await;
    ask(&app, NEW, PASSWORD).await.assert_no_errors();
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<EmailChangeRequested>(|mail| mail.to.email() == OLD)
        .await;
}

#[rwfw_macros::test(app = changes)]
async fn an_address_the_undo_reserves_is_no_destination(app: TestApp) {
    let user = ana(&app).await;
    changed(&app, &user).await;
    let to_old = |app: &TestApp| {
        app.mail()
            .sent()
            .iter()
            .filter(|mail| mail.is_to(OLD))
            .count()
    };
    let before = to_old(&app);
    let bea = UserFactory::new()
        .email("bea@example.com")
        .password(PASSWORD)
        .create(&app)
        .await;
    app.sign_in(bea.id).await;
    ask(&app, OLD, PASSWORD).await.assert_no_errors();
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(to_old(&app), before, "nothing goes to the reserved address");
    assert_eq!(
        app.mail().last_to("bea@example.com").mailable(),
        EmailChangeRequested::NAME
    );
}

#[rwfw_macros::test(app = changes)]
async fn the_change_page_is_not_kept_by_the_browser(app: TestApp) {
    let user = ana(&app).await;
    app.sign_in(user.id).await;
    // It shows the account's data: the browser must not show it again on Back after a sign-out.
    app.get("/auth/email/change")
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store");
}
