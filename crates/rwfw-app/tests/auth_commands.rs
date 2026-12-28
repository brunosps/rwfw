//! R22a: the support commands `rwfw auth send-reset` and `rwfw auth confirm-email`, and the
//! boot's count of the accounts the confirmation leaves out.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use mod_auth::mail::PasswordReset;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, UserFactory};

const EMAIL: &str = "ana@example.com";

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

async fn resets() -> TestApp {
    boot_with(TestApp::builder().config("auth.password_reset", true)).await
}

/// `<app> __rwfw <args>`, on the app's clock: what it printed, or the error with it.
async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let config = app.config().clone();
    let mut out = Vec::new();
    let result = app
        .clock()
        .scope(rwfw_core::command::run_with(
            &args,
            &config,
            rwfw_app::run_migrations,
            rwfw_app::registered_modules,
            &mut out,
        ))
        .await;
    let text = String::from_utf8(out).unwrap();
    match result {
        Ok(()) => Ok(text),
        Err(error) => Err(format!("{text}{error:#}")),
    }
}

async fn without_password(app: &TestApp, user_id: uuid::Uuid) {
    sql!("UPDATE auth_users SET password_hash = NULL WHERE id = {user_id}")
        .execute(app.db())
        .await
        .unwrap();
}

async fn add_identity(app: &TestApp, user_id: uuid::Uuid, verified: bool) {
    let id = uuid::Uuid::new_v4();
    let subject = format!("sub-{id}");
    sql!(
        "INSERT INTO auth_oauth_identities (id, user_id, provider, issuer, subject, email, \
         email_verified) VALUES ({id}, {user_id}, 'google', 'https://google.example.com', \
         {subject}, 'ana@example.com', {verified})"
    )
    .execute(app.db())
    .await
    .unwrap();
}

#[rwfw_macros::test(app = resets)]
async fn send_reset_queues_the_support_request(app: TestApp) {
    UserFactory::new().email(EMAIL).create(&app).await;
    let printed = command(&app, &["auth:send-reset", "ANA@example.com"])
        .await
        .unwrap();
    assert!(
        printed.starts_with("Queued a reset link for a***@example.com (job "),
        "{printed}"
    );
    assert!(printed.ends_with("); the worker sends it.\n"), "{printed}");
    app.jobs().run_due().await;
    app.mail()
        .assert_queued::<PasswordReset>(|mail| mail.to.email() == EMAIL)
        .await;
    // Nobody saw a password: the link goes to the account's mailbox only.
    app.jobs().drain().await.assert_all_completed();
    assert!(
        app.mail()
            .last_to(EMAIL)
            .link_containing("/auth/password/reset/")
            .is_some()
    );
}

#[rwfw_macros::test(app = resets)]
async fn send_reset_refuses_what_it_cannot_send(app: TestApp) {
    let unknown = command(&app, &["auth:send-reset", "nobody@example.com"])
        .await
        .unwrap_err();
    assert!(
        unknown.contains("no account uses nobody@example.com"),
        "{unknown}"
    );
    let usage = command(&app, &["auth:send-reset"]).await.unwrap_err();
    assert!(
        usage.contains("usage: rwfw auth send-reset <email>"),
        "{usage}"
    );
    let user = UserFactory::new().email(EMAIL).create(&app).await;
    without_password(&app, user.id).await;
    add_identity(&app, user.id, true).await;
    let sso = command(&app, &["auth:send-reset", EMAIL])
        .await
        .unwrap_err();
    assert!(
        sso.contains("a***@example.com signs in only through SSO (Google)"),
        "{sso}"
    );
}

#[rwfw_macros::test]
async fn send_reset_needs_the_reset_on(app: TestApp) {
    UserFactory::new().email(EMAIL).create(&app).await;
    let off = command(&app, &["auth:send-reset", EMAIL])
        .await
        .unwrap_err();
    assert!(off.contains("auth.password_reset is off"), "{off}");
}

#[rwfw_macros::test]
async fn confirm_email_marks_and_signs_out(app: TestApp) {
    let user = UserFactory::new()
        .email(EMAIL)
        .unverified()
        .create(&app)
        .await;
    app.sign_in(user.id).await;
    let printed = command(&app, &["auth:confirm-email", EMAIL]).await.unwrap();
    assert_eq!(
        printed,
        "Confirmed the email of a***@example.com; its sessions were signed out.\n"
    );
    let found = rwfw_core::auth::find_user_by_id(app.db(), user.id)
        .await
        .unwrap()
        .unwrap();
    assert!(found.email_verified);
    app.assert_database_count("auth_sessions", 0).await;
    assert!(
        rwfw_core::auth::credentials_changed_at(app.db(), user.id)
            .await
            .unwrap()
            .is_some()
    );
    let again = command(&app, &["auth:confirm-email", EMAIL]).await.unwrap();
    assert_eq!(
        again,
        "a***@example.com is already confirmed; nothing changed.\n"
    );
}

#[rwfw_macros::test]
async fn confirm_email_keeps_the_only_way_in_and_confirms_it(app: TestApp) {
    let user = UserFactory::new()
        .email(EMAIL)
        .unverified()
        .create(&app)
        .await;
    without_password(&app, user.id).await;
    add_identity(&app, user.id, false).await;
    command(&app, &["auth:confirm-email", EMAIL]).await.unwrap();
    let identities = mod_auth::accounts::identities(app.db(), user.id)
        .await
        .unwrap();
    assert_eq!(identities.len(), 1);
    assert!(identities[0].email_verified);
}

async fn two_steps() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.second_factor.enabled", true)
            .config("auth.password_reset", true),
    )
    .await
}

#[rwfw_macros::test(app = two_steps)]
async fn reset_second_factor_lets_the_person_in(app: TestApp) {
    let user = UserFactory::new().email(EMAIL).create(&app).await;
    let reset = async |more: &[&str]| {
        let mut args = vec!["auth:reset-second-factor", "ANA@example.com"];
        args.extend(more);
        command(&app, &args).await
    };
    let who = ["--by", "bruno", "--reason", "lost the phone"];
    let off = reset(&who).await.unwrap_err();
    assert!(off.contains("a***@example.com"), "{off}");
    app.second_factor(user.id).await;
    app.sign_in(user.id).await;
    // Without who or why, nothing happens.
    for missing in [&who[..2], &who[2..], &["--by", "bruno", "--reason", " "]] {
        reset(missing).await.unwrap_err();
    }
    app.assert_database_count("auth_second_factors", 1).await;

    let printed = reset(&who).await.unwrap();
    assert_eq!(
        printed,
        "Took the second factor of a***@example.com out; its sessions and API tokens stopped. Its \
         password stopped working, and the mail has the link to a new one.\n"
    );
    for table in [
        "auth_second_factors",
        "auth_recovery_codes",
        "auth_sessions",
    ] {
        app.assert_database_count(table, 0).await;
    }
    app.jobs().drain().await.assert_all_completed();
    let mail = app.mail().last_to(EMAIL);
    assert!(mail.link_containing("/auth/password/reset/").is_some());
}

/// No mail goes to a blocked account, and the command does not promise one.
#[rwfw_macros::test(app = two_steps)]
async fn reset_second_factor_of_a_blocked_account_promises_no_mail(app: TestApp) {
    let user = UserFactory::new().email(EMAIL).create(&app).await;
    app.second_factor(user.id).await;
    app.jobs().drain().await.assert_all_completed();
    let before = app.mail().sent().len();
    let who = ["--by", "bruno", "--reason", "lost the phone"];
    let args = [&["auth:block", EMAIL][..], &who].concat();
    command(&app, &args).await.unwrap();
    let args = [&["auth:reset-second-factor", EMAIL][..], &who].concat();
    let printed = command(&app, &args).await.unwrap();
    assert!(printed.contains("no mail goes"), "{printed}");
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(app.mail().sent().len(), before);
}

/// The change of email has the page of a new password, and nobody to send another link to it.
async fn two_steps_alone() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.second_factor.enabled", true)
            .config("auth.email_change", true),
    )
    .await
}

/// An app that sends no link to a new password has to say that the old one stays.
#[rwfw_macros::test(app = two_steps_alone)]
async fn reset_second_factor_without_the_page_of_a_password(app: TestApp) {
    let user = UserFactory::new().email(EMAIL).create(&app).await;
    app.second_factor(user.id).await;
    let who = ["--by", "bruno", "--reason", "lost the phone"];
    let args = [&["auth:reset-second-factor", EMAIL][..], &who].concat();
    let refused = command(&app, &args).await.unwrap_err();
    assert!(refused.contains("--keep-password"), "{refused}");
    app.assert_database_count("auth_second_factors", 1).await;
    command(&app, &[&args[..], &["--keep-password"]].concat())
        .await
        .unwrap();
    app.assert_database_count("auth_second_factors", 0).await;
    app.post("/auth/login")
        .form(&[("email", EMAIL), ("password", "password")])
        .await
        .assert_redirect("/home");
}

#[rwfw_macros::test]
async fn the_boot_counts_the_accounts_the_confirmation_leaves_out(app: TestApp) {
    // Two with a password and no mark, one of them with a live link; one SSO-only account whose
    // provider did not confirm; one confirmed.
    UserFactory::new()
        .email("a@example.com")
        .unverified()
        .create(&app)
        .await;
    let linked = UserFactory::new()
        .email("b@example.com")
        .unverified()
        .create(&app)
        .await;
    mod_auth::tokens::issue(
        app.db(),
        mod_auth::tokens::Purpose::EmailConfirmation,
        Some(linked.id),
        "b@example.com",
        None,
        3600,
    )
    .await
    .unwrap();
    let sso = UserFactory::new()
        .email("c@example.com")
        .unverified()
        .create(&app)
        .await;
    without_password(&app, sso.id).await;
    add_identity(&app, sso.id, false).await;
    UserFactory::new().email("d@example.com").create(&app).await;
    let counts = app
        .clock()
        .scope(mod_auth::commands::unconfirmed_accounts(app.db()))
        .await
        .unwrap();
    assert_eq!(counts, (1, 1));
}

#[rwfw_macros::test(app = resets)]
async fn send_reset_sets_a_password_and_passes_the_spent_slots(app: TestApp) {
    let user = UserFactory::new().email(EMAIL).create(&app).await;
    without_password(&app, user.id).await;
    let key = rwfw_core::auth::email_key(EMAIL);
    for _ in 0..5 {
        app.state()
            .limits
            .rate("auth.mail.to")
            .hit(&key)
            .await
            .unwrap();
    }
    command(&app, &["auth:send-reset", EMAIL]).await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(app.mail().last_to(EMAIL).subject(), "Set your password");
}

#[rwfw_macros::test]
async fn block_and_unblock(app: TestApp) {
    UserFactory::new().email(EMAIL).create(&app).await;
    let sign_in = async || {
        app.post("/auth/login")
            .form(&[("email", EMAIL), ("password", "password")])
            .await;
        app.get("/home").await.status()
    };
    assert_eq!(sign_in().await, 200);
    let block = ["auth:block", "ANA@example.com", "--by", "bruno"];
    // Without the reason, or for nobody, nothing happens.
    let usage = command(&app, &block).await.unwrap_err();
    assert!(usage.contains("--reason <why>"), "{usage}");
    let why = ["--reason", "a disputed charge"];
    let blank = [&block[..], &["--reason", " "]].concat();
    command(&app, &blank).await.unwrap_err();
    let nobody = [&["auth:block", "x@example.com"], &block[2..], &why[..]].concat();
    command(&app, &nobody).await.unwrap_err();
    assert_eq!(app.get("/home").await.status(), 200);

    let block = [&block[..], &why].concat();
    assert_eq!(
        command(&app, &block).await.unwrap(),
        "Blocked a***@example.com; its sessions, links and personal API tokens stopped.\n"
    );
    assert_eq!(
        command(&app, &block).await.unwrap(),
        "a***@example.com is blocked already; nothing changed.\n"
    );
    assert_eq!(sign_in().await, 303);
    let unblock = ["auth:unblock", EMAIL, "--by", "bruno"];
    command(&app, &unblock[..2]).await.unwrap_err();
    assert_eq!(
        command(&app, &unblock).await.unwrap(),
        "Let a***@example.com back; it signs in as before.\n"
    );
    assert_eq!(
        command(&app, &unblock).await.unwrap(),
        "a***@example.com is not blocked; nothing changed.\n"
    );
    app.remove_cookie(rwfw_core::auth::SESSION_COOKIE);
    assert_eq!(sign_in().await, 200);
}

/// The support does not mail a link to a blocked account.
#[rwfw_macros::test(app = resets)]
async fn send_reset_refuses_a_blocked_account(app: TestApp) {
    UserFactory::new().email(EMAIL).create(&app).await;
    let block = ["auth:block", EMAIL, "--by", "bruno", "--reason", "fraud"];
    command(&app, &block).await.unwrap();
    let refused = command(&app, &["auth:send-reset", EMAIL])
        .await
        .unwrap_err();
    assert!(refused.contains("is blocked"), "{refused}");
    app.jobs().drain().await.assert_all_completed();
    app.mail().assert_nothing_sent();
}
