//! R21: the limits of mod-auth, on by default. Sign-in counts each attempt before the password is
//! checked: by address, by email and address together (the strict lock), and by email (the
//! ceiling of the account). Sign-up counts by address, and the live email check apart; the SSO
//! start, by address.
//!
//! SQLite by default (the limits count in memory, the `auto` driver); Postgres with
//! `RWFW_TEST_DATABASE_URL` (in the database).

use std::future::IntoFuture;

use rwfw_core::testing::{TestApp, TestAppBuilder, UserFactory};
use sea_orm::ConnectionTrait;

const PASSWORD: &str = "supersecret123";
const WRONG: &str = "wrongpassword-1f3a";
const ATTACKER: &str = "203.0.113.7";
const OWNER: &str = "198.51.100.4";

async fn seed_user(app: &TestApp, email: &str) {
    UserFactory::new()
        .email(email)
        .password(PASSWORD)
        .create(app)
        .await;
}

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    let app = builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await;
    app.freeze();
    app
}

async fn frozen() -> TestApp {
    boot_with(TestApp::builder()).await
}

/// A sign-in sent from the login page, from `ip`.
async fn sign_in(
    app: &TestApp,
    ip: &str,
    email: &str,
    password: &str,
) -> rwfw_core::testing::TestResponse {
    app.post("/auth/login")
        .from_ip(ip)
        .from("/auth/login")
        .form(&[("email", email), ("password", password)])
        .await
}

/// The error the login page shows after a sign-in that went back to it.
async fn error_shown(response: rwfw_core::testing::TestResponse) -> String {
    let response = response
        .assert_redirect("/auth/login")
        .assert_errors(&["email"]);
    let page = response.follow().await.text();
    for message in [
        "Invalid email or password",
        "Too many sign-in attempts",
        "Sign-in is temporarily unavailable",
    ] {
        if let Some(at) = page.find(message) {
            let end = page[at..].find('<').map_or(page.len(), |end| at + end);
            return page[at..end].trim().to_string();
        }
    }
    panic!("no sign-in error on the page");
}

#[rwfw_macros::test(app = frozen)]
async fn five_failures_lock_the_email_only_from_that_address(app: TestApp) {
    let email = "ana@example.com";
    seed_user(&app, email).await;
    for _ in 0..5 {
        let shown = error_shown(sign_in(&app, ATTACKER, email, WRONG).await).await;
        assert_eq!(shown, "Invalid email or password");
    }
    // From the attacker's address, not even the right password gets in: 3 minutes until one
    // slot of the 5 per 15 minutes comes back.
    let shown = error_shown(sign_in(&app, ATTACKER, email, PASSWORD).await).await;
    assert_eq!(shown, "Too many sign-in attempts. Try again in 3 minutes.");
    app.limits()
        .assert_limited("auth.login.email_ip", &format!("{email}|{ATTACKER}"))
        .await;
    // The owner, from another address, signs in.
    sign_in(&app, OWNER, email, PASSWORD)
        .await
        .assert_redirect("/home");
    app.travel(chrono::Duration::minutes(15));
    sign_in(&app, ATTACKER, email, PASSWORD)
        .await
        .assert_redirect("/home");
}

#[rwfw_macros::test(app = frozen)]
async fn the_email_counts_in_lowercase(app: TestApp) {
    seed_user(&app, "bia@example.com").await;
    for email in [
        "bia@example.com",
        "BIA@example.com",
        "Bia@Example.com",
        "bIa@example.com",
        "biA@example.com",
    ] {
        error_shown(sign_in(&app, ATTACKER, email, WRONG).await).await;
    }
    let shown = error_shown(sign_in(&app, ATTACKER, "BIA@EXAMPLE.COM", WRONG).await).await;
    assert!(shown.starts_with("Too many sign-in attempts"), "{shown}");
}

#[rwfw_macros::test(app = frozen)]
async fn the_right_password_starts_the_pair_over(app: TestApp) {
    let email = "caio@example.com";
    seed_user(&app, email).await;
    for _ in 0..4 {
        error_shown(sign_in(&app, ATTACKER, email, WRONG).await).await;
    }
    sign_in(&app, ATTACKER, email, PASSWORD)
        .await
        .assert_redirect("/home");
    // Five more tries: the success forgot the four before it.
    for _ in 0..5 {
        let shown = error_shown(sign_in(&app, ATTACKER, email, WRONG).await).await;
        assert_eq!(shown, "Invalid email or password");
    }
    let shown = error_shown(sign_in(&app, ATTACKER, email, WRONG).await).await;
    assert!(shown.starts_with("Too many sign-in attempts"), "{shown}");
}

/// The slot is taken before the password is checked: of 12 attempts at once on one email, 5 check
/// it.
#[rwfw_macros::test(app = frozen)]
async fn attempts_at_once_check_the_password_five_times_at_most(app: TestApp) {
    let email = "dora@example.com";
    seed_user(&app, email).await;
    let mut attempts = tokio::task::JoinSet::new();
    for _ in 0..12 {
        attempts.spawn(
            app.post("/auth/login")
                .from_ip(ATTACKER)
                .accept_json()
                .form(&[("email", email), ("password", WRONG)])
                .into_future(),
        );
    }
    let mut checked = 0;
    let mut refused = 0;
    while let Some(answer) = attempts.join_next().await {
        match answer.unwrap().status().as_u16() {
            422 => checked += 1,
            429 => refused += 1,
            other => panic!("status {other}"),
        }
    }
    assert_eq!((checked, refused), (5, 7));
}

async fn small_account_ceiling() -> TestApp {
    boot_with(TestApp::builder().config("limits.rates.auth.login.email.limit", 3)).await
}

/// From many addresses, the account's ceiling holds the guesses.
#[rwfw_macros::test(app = small_account_ceiling)]
async fn the_account_ceiling_counts_every_address(app: TestApp) {
    let email = "eva@example.com";
    seed_user(&app, email).await;
    for ip in ["203.0.113.1", "203.0.113.2", "203.0.113.3"] {
        let shown = error_shown(sign_in(&app, ip, email, WRONG).await).await;
        assert_eq!(shown, "Invalid email or password");
    }
    let shown = error_shown(sign_in(&app, "203.0.113.4", email, PASSWORD).await).await;
    assert_eq!(shown, "Too many sign-in attempts. Try again in 20 minutes.");
    // The refused attempt took nothing from the fourth address's pair.
    app.limits()
        .assert_not_limited("auth.login.email_ip", &format!("{email}|203.0.113.4"))
        .await;
}

async fn small_address_limit() -> TestApp {
    boot_with(TestApp::builder().config("limits.rates.auth.login.ip.limit", 2)).await
}

#[rwfw_macros::test(app = small_address_limit)]
async fn one_address_tries_few_emails(app: TestApp) {
    for email in ["a@example.com", "b@example.com"] {
        let shown = error_shown(sign_in(&app, ATTACKER, email, WRONG).await).await;
        assert_eq!(shown, "Invalid email or password");
    }
    let shown = error_shown(sign_in(&app, ATTACKER, "c@example.com", WRONG).await).await;
    assert_eq!(shown, "Too many sign-in attempts. Try again in 30 seconds.");
    // A request that is not a form gets the 429 in JSON, with Retry-After.
    let refused = app
        .post("/auth/login")
        .from_ip(ATTACKER)
        .accept_json()
        .form(&[("email", "d@example.com"), ("password", WRONG)])
        .await
        .assert_status(429)
        .assert_header("retry-after", "30");
    assert_eq!(
        refused.json_value()["errors"]["email"][0],
        "Too many sign-in attempts. Try again in 30 seconds."
    );
}

/// A failure of the database is not an attempt: the slots go back, and the answer is the 500.
#[rwfw_macros::test(app = frozen)]
async fn an_infrastructure_error_gives_the_slots_back(app: TestApp) {
    let email = "fabio@example.com";
    seed_user(&app, email).await;
    app.db()
        .execute_unprepared("ALTER TABLE auth_users RENAME TO auth_users_gone")
        .await
        .unwrap();
    for _ in 0..7 {
        sign_in(&app, ATTACKER, email, WRONG)
            .await
            .assert_status(500);
    }
    app.limits()
        .assert_not_limited("auth.login.email_ip", &format!("{email}|{ATTACKER}"))
        .await;
}

async fn database_limits() -> TestApp {
    boot_with(TestApp::builder().config("limits.driver", "database")).await
}

/// The strict lock fails closed: with its database failing, sign-in answers 503 rather than let
/// guesses through without counting.
#[rwfw_macros::test(app = database_limits)]
async fn sign_in_is_unavailable_while_the_limits_database_fails(app: TestApp) {
    let email = "gil@example.com";
    seed_user(&app, email).await;
    app.db()
        .execute_unprepared("DROP TABLE rwfw_rate_limits")
        .await
        .unwrap();
    let shown = error_shown(sign_in(&app, ATTACKER, email, PASSWORD).await).await;
    assert_eq!(
        shown,
        "Sign-in is temporarily unavailable. Try again in a moment."
    );
    app.post("/auth/login")
        .from_ip(ATTACKER)
        .accept_json()
        .form(&[("email", email), ("password", PASSWORD)])
        .await
        .assert_status(503)
        .assert_header("retry-after", "1");
}

fn sign_up_form(email: &str, confirmation: &str) -> Vec<(&'static str, String)> {
    vec![
        ("name", "New Person".to_string()),
        ("email", email.to_string()),
        ("password", PASSWORD.to_string()),
        ("password_confirmation", confirmation.to_string()),
    ]
}

async fn small_sign_up_limits() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("limits.rates.auth.register.ip.limit", 2)
            .config("limits.rates.auth.register.check.ip.limit", 2),
    )
    .await
}

/// Every sign-up sent counts, the one that does not validate included; a live check does not.
#[rwfw_macros::test(app = small_sign_up_limits)]
async fn sign_ups_count_by_address_with_the_forms_that_fail(app: TestApp) {
    seed_user(&app, "taken@example.com").await;
    let live = |email: &str| {
        app.post("/auth/register")
            .from_ip(ATTACKER)
            .header("precognition", "true")
            .header("precognition-validate-only", "email")
            .accept_json()
            .form(&sign_up_form(email, PASSWORD))
    };
    live("free@example.com").await.assert_status(204);
    // A form that does not validate, and a taken email: both count.
    app.post("/auth/register")
        .from_ip(ATTACKER)
        .from("/auth/register")
        .form(&sign_up_form("new@example.com", "other-password"))
        .await
        .assert_redirect("/auth/register")
        .assert_errors(&["password_confirmation"]);
    app.post("/auth/register")
        .from_ip(ATTACKER)
        .from("/auth/register")
        .form(&sign_up_form("taken@example.com", PASSWORD))
        .await
        .assert_redirect("/auth/register")
        .assert_errors(&["email"]);
    let page = app
        .post("/auth/register")
        .from_ip(ATTACKER)
        .from("/auth/register")
        .form(&sign_up_form("new@example.com", PASSWORD))
        .await
        .assert_redirect("/auth/register")
        .assert_errors(&["email"])
        .follow()
        .await;
    page.assert_see_text("Too many sign-up attempts. Try again in");
    // Another address signs up.
    app.post("/auth/register")
        .from_ip(OWNER)
        .from("/auth/register")
        .form(&sign_up_form("new@example.com", PASSWORD))
        .await
        .assert_redirect("/home");

    // The live check has its own limit: the first above, one more, then a 429.
    live("free@example.com").await.assert_status(204);
    let refused = live("free@example.com").await.assert_status(429);
    assert!(
        refused.json_value()["errors"]["email"][0]
            .as_str()
            .unwrap()
            .starts_with("Too many sign-up attempts"),
    );
}

async fn small_sso_limit() -> TestApp {
    boot_with(TestApp::builder().config("limits.rates.auth.sso.ip.limit", 1)).await
}

#[rwfw_macros::test(app = small_sso_limit)]
async fn the_sso_start_is_limited_by_address(app: TestApp) {
    app.get("/auth/sso/no-such-provider/start")
        .from_ip(ATTACKER)
        .await
        .assert_redirect("/auth/login")
        .follow()
        .await
        .assert_see_text("Unknown SSO provider");
    app.get("/auth/sso/no-such-provider/start")
        .from_ip(ATTACKER)
        .await
        .assert_redirect("/auth/login")
        .follow()
        .await
        .assert_see_text("Too many sign-in attempts. Try again in 1 minute.");
}

async fn limits_off() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("limits.rates.auth.login.email_ip.enabled", false)
            .config("limits.rates.auth.login.ip.enabled", false),
    )
    .await
}

/// An app turns a limit off in its config.
#[rwfw_macros::test(app = limits_off)]
async fn a_limit_turned_off_counts_nothing(app: TestApp) {
    let email = "hugo@example.com";
    seed_user(&app, email).await;
    for _ in 0..7 {
        let shown = error_shown(sign_in(&app, ATTACKER, email, WRONG).await).await;
        assert_eq!(shown, "Invalid email or password");
    }
}
