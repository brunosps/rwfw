//! R39: the second step of a sign-in, who has to have it, the confirmation before a sensitive
//! action, and the support that lets a person in. `/demo/projects/{id}/archive` is the sensitive
//! action of the demo.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

mod idp;

use axum::Router;
use axum::extract::State;
use axum::routing::post;
use chrono::Duration;
use idp::{Idp, key, with_idp};
use mod_auth::entry::{self, Method};
use mod_auth::second_factor::{self, Reset, ResetError};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::{Confirmed, SESSION_COOKIE, session_token_hash};
use rwfw_core::error::AppError;
use rwfw_core::module::Module;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, TestUser, UserFactory};
use sea_orm::TransactionTrait;
use serde_json::json;
use uuid::Uuid;

const EMAIL: &str = "ana@example.com";
const PASSWORD: &str = "supersecret123";
const CODE: &str = "/auth/second-factor/code";
const SETUP: &str = "/auth/second-factor/setup";
const PAGE: &str = "/auth/second-factor";
const IP: &str = "198.51.100.4";

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

fn builder() -> TestAppBuilder {
    TestApp::builder()
        .config("auth.second_factor.enabled", true)
        .config("auth.login_link", true)
        .config("auth.password_reset", true)
}

async fn on() -> TestApp {
    boot_with(builder()).await
}

fn admins_must() -> TestAppBuilder {
    builder().config("auth.second_factor.required_roles", vec!["admin"])
}

async fn required() -> TestApp {
    boot_with(admins_must()).await
}

async fn ana(app: &TestApp) -> TestUser {
    UserFactory::new()
        .name("Ana")
        .email(EMAIL)
        .password(PASSWORD)
        .create(app)
        .await
}

async fn admin(app: &TestApp) -> TestUser {
    UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .admin()
        .create(app)
        .await
}

async fn sign_in(app: &TestApp) -> TestResponse {
    app.post("/auth/login")
        .from_ip(IP)
        .form(&[("email", EMAIL), ("password", PASSWORD)])
        .await
}

async fn type_code(app: &TestApp, code: &str) -> TestResponse {
    app.post(CODE)
        .from_ip(IP)
        .from(CODE)
        .form(&[("one_time_code", code)])
        .await
}

async fn on_page(app: &TestApp, action: &str, code: &str) -> TestResponse {
    app.post(PAGE)
        .from_ip(IP)
        .from(PAGE)
        .form(&[("action", action), ("one_time_code", code)])
        .await
}

fn location(response: &TestResponse) -> &str {
    response.header("location").unwrap_or_default()
}

/// The session in the jar owes the code: no page and no JSON of a person opens.
async fn owes_the_code(app: &TestApp, door: &str) {
    let page = app.get("/home").await;
    assert_eq!(
        location(&page),
        "/auth/second-factor/code?return_to=%2Fhome",
        "{door}: {page:?}"
    );
    app.get("/home")
        .accept_json()
        .await
        .assert_status(403)
        .assert_see("second_factor_required");
}

/// The session in the jar is nobody's, not even half.
async fn signed_out(app: &TestApp) {
    let page = app.get("/demo/projects").await;
    assert!(location(&page).starts_with("/auth/login"), "{page:?}");
}

async fn sessions(app: &TestApp, user_id: Uuid) -> i64 {
    sql!("SELECT COUNT(*) AS n FROM auth_sessions WHERE user_id = {user_id}")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "n")
        .unwrap()
}

async fn events(app: &TestApp, user_id: Uuid) -> Vec<String> {
    sql!("SELECT event FROM auth_second_factor_events WHERE user_id = {user_id} ORDER BY id")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get("", "event").unwrap())
        .collect()
}

// --- the doors ----------------------------------------------------------------------------------

async fn by_provider(app: &TestApp, idp: &Idp) -> TestResponse {
    idp.signs_in(idp::Claims {
        email: EMAIL.into(),
        ..idp::Claims::default()
    });
    let state = idp::start(app, idp).await;
    idp::callback(app, &state).await
}

/// A provider with the address of the account is a new way in, which would outlive the
/// authenticator: only a session that gave the code links it.
#[rwfw_macros::test]
async fn a_new_provider_waits_for_the_code() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(with_idp(&idp, builder())).await;
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    let linked = async |n: u64| app.assert_database_count("auth_oauth_identities", n).await;
    // The way back to the provider goes with the refusal: password, code, and it is linked.
    let refused = by_provider(&app, &idp).await;
    assert!(
        location(&refused).starts_with("/auth/login?return_to="),
        "{refused:?}"
    );
    linked(0).await;
    // Nor with half a sign-in.
    sign_in(&app).await;
    by_provider(&app, &idp).await;
    linked(0).await;
    app.remove_cookie(SESSION_COOKIE);
    sign_in(&app).await;
    type_code(&app, &phone.code())
        .await
        .assert_redirect("/home");
    by_provider(&app, &idp).await;
    linked(1).await;
}

/// Every way in leaves a session that owes the code, an app's own and a bare INSERT included, and
/// the person finishes with the code.
#[rwfw_macros::test]
async fn no_door_skips_the_code() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(with_idp(&idp, builder())).await;
    let ana = ana(&app).await;
    // Her provider is there before: a new one waits for the code (the test below).
    by_provider(&app, &idp).await.assert_redirect("/home");
    let phone = app.second_factor(ana.id).await;
    for door in [
        "password",
        "link",
        "sso",
        "enter",
        "create_session",
        "insert",
    ] {
        app.remove_cookie(SESSION_COOKIE);
        app.travel(Duration::minutes(2));
        match door {
            "password" => {
                sign_in(&app).await.assert_redirect("/home");
            }
            "link" => app.sign_in_by_link(EMAIL).await,
            "sso" => {
                by_provider(&app, &idp).await.assert_redirect("/home");
            }
            "insert" => {
                let (id, hash) = (ana.id, session_token_hash("by-hand"));
                let expires = Sql::time(app.now() + Duration::days(1));
                let now = Sql::time(app.now());
                sql!(
                    "INSERT INTO auth_sessions (user_id, token, expires_at, authenticated_at) \
                     VALUES ({id}, {hash}, {expires}, {now})"
                )
                .execute(app.db())
                .await
                .unwrap();
                app.set_cookie(SESSION_COOKIE, "by-hand");
            }
            _ => {
                let token = app
                    .clock()
                    .scope(async {
                        match door {
                            "enter" => {
                                let method = Method::Password;
                                entry::enter(app.state(), app.db(), ana.id, method).await
                            }
                            _ => {
                                let db = app.db();
                                rwfw_core::auth::create_session(db, ana.id, 86_400, None, None)
                                    .await
                            }
                        }
                    })
                    .await
                    .unwrap();
                app.set_cookie(SESSION_COOKIE, &token);
            }
        }
        owes_the_code(&app, door).await;
        type_code(&app, &phone.code())
            .await
            .assert_redirect("/home");
        app.get("/home").await.assert_ok();
    }
}

#[rwfw_macros::test(app = on)]
async fn who_owes_the_code_is_nobody(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    sign_in(&app).await;
    let token = app.cookie(SESSION_COOKIE).unwrap();
    let found = rwfw_core::auth::find_current_user(app.db(), &token).await;
    assert!(found.unwrap().is_none());
    // The pages of the account stay closed, and so does the confirmation.
    for page in [PAGE, SETUP, "/auth/confirm"] {
        app.get(page).await.assert_redirect(CODE);
        app.post(page)
            .accept_json()
            .json(&json!({ "action": "off", "one_time_code": "000000", "password": PASSWORD }))
            .await
            .assert_status(403);
    }
    assert!(second_factor::is_on(app.db(), ana.id).await.unwrap());

    // The page comes back to what the person asked for, and no other site.
    app.get("/auth/second-factor/code?return_to=/demo/projects")
        .await
        .assert_ok()
        .assert_see_text("a***@example.com")
        .assert_select("input[name=one_time_code][autocomplete=one-time-code]");
    app.post(CODE)
        .form(&[
            ("one_time_code", phone.code().as_str()),
            ("return_to", "https://evil.example/"),
        ])
        .await
        .assert_redirect("/home");
    // The session has another value: a copy of the old one opens nothing.
    let complete = app.cookie(SESSION_COOKIE).unwrap();
    assert_ne!(complete, token);
    app.set_cookie(SESSION_COOKIE, &token);
    signed_out(&app).await;
}

#[rwfw_macros::test(app = on)]
async fn the_code_waits_ten_minutes(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    app.freeze();
    sign_in(&app).await;
    app.travel(Duration::minutes(9));
    owes_the_code(&app, "in time").await;
    app.travel(Duration::minutes(1));
    signed_out(&app).await;
    type_code(&app, &phone.code()).await;
    signed_out(&app).await;
}

// --- the code -----------------------------------------------------------------------------------

#[rwfw_macros::test(app = on)]
async fn a_code_works_once_whatever_it_is_for(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    app.freeze();
    sign_in(&app).await;
    let code = phone.code();
    type_code(&app, &code).await.assert_redirect("/home");
    // The same number again: to turn off, to confirm, to come in.
    on_page(&app, "off", &code)
        .await
        .assert_errors(&["one_time_code"]);
    app.post("/auth/confirm")
        .from("/auth/confirm")
        .form(&[("one_time_code", &code)])
        .await
        .assert_errors(&["one_time_code"]);
    app.remove_cookie(SESSION_COOKIE);
    sign_in(&app).await;
    type_code(&app, &code)
        .await
        .assert_errors(&["one_time_code"]);
    // It says so: a form sent twice is no wrong code.
    app.post(CODE)
        .accept_json()
        .json(&json!({ "one_time_code": code }))
        .await
        .assert_status(422)
        .assert_see("already used");
    // One of the past does not work either, and a new one does.
    let next = phone.code();
    type_code(&app, &next).await.assert_redirect("/home");
    assert!(second_factor::is_on(app.db(), ana.id).await.unwrap());
}

async fn on_without_the_limit() -> TestApp {
    boot_with(builder().config("limits.rates.auth.second_factor.ip.enabled", false)).await
}

/// Twenty browsers, each with a session of its own.
#[rwfw_macros::test(app = on_without_the_limit, flavor = "multi_thread")]
async fn of_twenty_requests_with_one_code_one_gets_in(app: TestApp) {
    use rwfw_core::csrf::{CSRF_COOKIE, CSRF_HEADER};
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    let code = phone.code();
    app.get("/auth/login").await;
    let csrf = app.cookie(CSRF_COOKIE).unwrap();
    let url = format!("{}{CODE}", app.serve().await);
    // Every session first: on SQLite the test writes through a connection of its own, and a write in
    // the middle of a request's transaction fails it (`SQLITE_BUSY_SNAPSHOT`). The app has only one.
    let mut sessions = Vec::new();
    for _ in 0..20 {
        let session = rwfw_core::auth::create_session(app.db(), ana.id, 86_400, None, None);
        sessions.push(app.clock().scope(session).await.unwrap());
    }
    let mut tasks = tokio::task::JoinSet::new();
    for session in sessions {
        let request = reqwest::Client::new()
            .post(&url)
            .header(
                "cookie",
                format!("{SESSION_COOKIE}={session}; {CSRF_COOKIE}={csrf}"),
            )
            .header(CSRF_HEADER, &csrf)
            .json(&json!({ "one_time_code": code }));
        tasks.spawn(async move { request.send().await.unwrap().status().as_u16() });
    }
    let answers = tasks.join_all().await;
    let entered = answers.iter().filter(|status| **status == 200).count();
    let refused = answers.iter().filter(|status| **status == 422).count();
    assert_eq!((entered, refused), (1, 19), "{answers:?}");
}

#[rwfw_macros::test(app = on)]
async fn wrong_codes_have_a_limit_and_a_mail(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    app.freeze();
    sign_in(&app).await;
    let attempt = |code: String, ip: &'static str| {
        app.post(CODE)
            .from_ip(ip)
            .accept_json()
            .json(&json!({ "one_time_code": code }))
    };
    let warnings = || {
        let sent = app.mail().sent();
        sent.iter()
            .filter(|mail| mail.subject() == "Wrong codes in your account")
            .count()
    };
    for n in 1..=5 {
        attempt("12345".into(), IP).await.assert_status(422);
        app.jobs().drain().await;
        assert_eq!(warnings(), usize::from(n == 5), "after {n}");
    }
    // The right one waits as well, and a recovery code: by this address.
    attempt(phone.code(), IP).await.assert_status(429);
    attempt(phone.recovery(), IP).await.assert_status(429);
    // Whoever owns the account comes in from another one.
    attempt(phone.recovery(), "203.0.113.9").await.assert_ok();
}

/// Thirty wrong codes in a day, from many addresses, close the authenticator for the day. A
/// recovery code still opens.
#[rwfw_macros::test(app = on)]
async fn a_day_of_wrong_codes_closes_the_authenticator(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    app.freeze();
    sign_in(&app).await;
    let attempt = |code: String, ip: String| {
        app.post(CODE)
            .from_ip(&ip)
            .accept_json()
            .json(&json!({ "one_time_code": code }))
    };
    for n in 0..30 {
        let ip = format!("203.0.113.{n}");
        attempt("000".into(), ip).await.assert_status(422);
    }
    let fresh = "198.51.100.77".to_string();
    attempt(phone.code(), fresh.clone())
        .await
        .assert_status(429);
    attempt(phone.recovery(), fresh).await.assert_ok();
}

#[rwfw_macros::test(app = on)]
async fn a_recovery_code_works_once_and_tells(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    let code = phone.recovery();
    sign_in(&app).await;
    app.get("/auth/second-factor/code?recovery=1")
        .await
        .assert_ok()
        .assert_dont_select("input[inputmode=numeric]");
    // As people type it.
    type_code(&app, &code.to_lowercase().replace('-', " "))
        .await
        .assert_redirect("/home");
    app.jobs().drain().await.assert_all_completed();
    let mail = app.mail().last_to(EMAIL);
    assert_eq!(mail.subject(), "A recovery code was used");
    assert!(mail.text().contains("You have 9 left"), "{}", mail.text());
    app.remove_cookie(SESSION_COOKIE);
    sign_in(&app).await;
    type_code(&app, &code)
        .await
        .assert_errors(&["one_time_code"]);
    // The codes in the database are hashes.
    let kept = sql!("SELECT code_hash FROM auth_recovery_codes")
        .all(app.db())
        .await
        .unwrap();
    for row in kept {
        let hash: String = row.try_get("", "code_hash").unwrap();
        assert!(!hash.contains(&code.replace('-', "")), "{hash}");
    }
}

/// `RWFW_SECRET_KEY` changed, or the row is another's: the code is no mistake of the person, and a
/// recovery code lets them in.
#[rwfw_macros::test(app = on)]
async fn a_secret_that_does_not_open_leaves_the_recovery_codes(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    let other = UserFactory::new().create(&app).await;
    let _other_phone = app.second_factor(other.id).await;
    let (ana_id, other_id) = (ana.id, other.id);
    sql!(
        "UPDATE auth_second_factors SET secret = \
         (SELECT secret FROM auth_second_factors WHERE user_id = {other_id}) \
         WHERE user_id = {ana_id}"
    )
    .execute(app.db())
    .await
    .unwrap();
    sign_in(&app).await;
    for _ in 0..6 {
        type_code(&app, &phone.shown())
            .await
            .follow()
            .await
            .assert_see_text("Use a recovery code");
    }
    type_code(&app, &phone.recovery())
        .await
        .assert_redirect("/home");
}

// --- set up, turn off, new codes ----------------------------------------------------------------

#[rwfw_macros::test(app = on)]
async fn setting_up_from_the_page(app: TestApp) {
    let ana = ana(&app).await;
    app.sign_in(ana.id).await;
    app.get(PAGE).await.assert_ok().assert_see_text("Off.");
    let page = app.get(SETUP).await.assert_ok();
    page.assert_header("cache-control", "no-store")
        .assert_select("svg[role=img] path")
        .assert_select("a[href^='otpauth://totp/']");
    let secret = |page: &TestResponse| page.json_value()["secret"].as_str().unwrap().to_string();
    let first = secret(&app.get(SETUP).accept_json().await);
    assert_eq!(first, secret(&app.get(SETUP).accept_json().await));
    // The cookie of the proposal does not say it, and is worth nothing in another session.
    let cookie = app.cookie("rwfw_second_factor").unwrap();
    assert!(!cookie.contains(&first.replace(' ', "")));
    app.sign_in(ana.id).await;
    assert_ne!(first, secret(&app.get(SETUP).accept_json().await));
    // Nothing turns it on but a code of the secret.
    app.post(SETUP)
        .from(SETUP)
        .form(&[("one_time_code", "000000")])
        .await
        .assert_errors(&["one_time_code"]);
    assert!(!second_factor::is_on(app.db(), ana.id).await.unwrap());
    assert!(events(&app, ana.id).await.is_empty());
}

#[rwfw_macros::test(app = on)]
async fn turning_on_signs_the_other_devices_out_and_tells(app: TestApp) {
    let ana = ana(&app).await;
    app.sign_in(ana.id).await;
    let other_device = app.cookie(SESSION_COOKIE).unwrap();
    app.second_factor(ana.id).await;
    assert_eq!(sessions(&app, ana.id).await, 1);
    app.set_cookie(SESSION_COOKIE, &other_device);
    signed_out(&app).await;
    app.jobs().drain().await.assert_all_completed();
    let mail = app.mail().last_to(EMAIL);
    assert_eq!(mail.subject(), "Two-step sign-in is on");
    // The account keeps its secret encrypted, bound to it.
    let id = ana.id;
    let row = sql!("SELECT secret FROM auth_second_factors WHERE user_id = {id}")
        .one(app.db())
        .await
        .unwrap();
    let secret: String = row.try_get("", "secret").unwrap();
    assert!(secret.starts_with("s1."), "{secret}");
    // It is on: no page proposes another.
    app.sign_in(ana.id).await;
    app.get(SETUP).await.assert_redirect(PAGE);
}

/// Someone with a copy of the cookie waits for the owner to confirm: the confirmation does not go to
/// the copy.
#[rwfw_macros::test(app = on)]
async fn a_confirmation_leaves_no_copy_of_the_session(app: TestApp) {
    ana(&app).await;
    sign_in(&app).await;
    app.travel(Duration::minutes(16));
    let copied = app.cookie(SESSION_COOKIE).unwrap();
    app.get("/home").await.assert_ok();
    app.post("/auth/confirm")
        .form(&[("password", PASSWORD), ("return_to", SETUP)])
        .await
        .assert_redirect(SETUP);
    app.get(SETUP).await.assert_ok();
    app.set_cookie(SESSION_COOKIE, &copied);
    signed_out(&app).await;
}

/// Whoever turns it on because someone is in the account may have the cookie copied: the session goes
/// on with another value, and the copy opens nothing.
#[rwfw_macros::test(app = on)]
async fn turning_it_on_and_off_leaves_no_copy_of_the_session(app: TestApp) {
    let ana = ana(&app).await;
    sign_in(&app).await;
    let copied = app.cookie(SESSION_COOKIE).unwrap();
    let page = app.get(SETUP).accept_json().await.assert_ok();
    let secret = page.json_value()["secret"].as_str().unwrap().to_string();
    let phone = app.authenticator(&secret);
    app.post(SETUP)
        .form(&[("one_time_code", phone.code())])
        .await
        .assert_ok();
    app.get("/home").await.assert_ok();
    let mine = app.cookie(SESSION_COOKIE).unwrap();
    app.set_cookie(SESSION_COOKIE, &copied);
    signed_out(&app).await;

    app.set_cookie(SESSION_COOKIE, &mine);
    on_page(&app, "off", &phone.code())
        .await
        .assert_redirect(PAGE);
    app.get("/home").await.assert_ok();
    app.set_cookie(SESSION_COOKIE, &mine);
    signed_out(&app).await;
    assert_eq!(sessions(&app, ana.id).await, 1);
}

#[rwfw_macros::test(app = on)]
async fn turning_off_and_new_codes_take_a_code(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    app.sign_in(ana.id).await;
    app.get(PAGE)
        .await
        .assert_ok()
        .assert_see_text("You have 10 recovery codes left.");
    for action in ["off", "codes"] {
        on_page(&app, action, "")
            .await
            .assert_errors(&["one_time_code"]);
        on_page(&app, action, "000 00")
            .await
            .assert_errors(&["one_time_code"]);
    }
    assert_eq!(events(&app, ana.id).await, ["on"]);

    let old = phone.recovery();
    let page = on_page(&app, "codes", &phone.code()).await.assert_ok();
    assert_eq!(page.select("ul li").len(), 10);
    on_page(&app, "off", &old)
        .await
        .assert_errors(&["one_time_code"]);

    app.travel(Duration::minutes(1));
    on_page(&app, "off", &phone.code())
        .await
        .assert_redirect(PAGE)
        .assert_flash("success", "Two-step sign-in is off.");
    assert_eq!(events(&app, ana.id).await, ["on", "codes", "off"]);
    app.get("/home").await.assert_ok();
    app.remove_cookie(SESSION_COOKIE);
    sign_in(&app).await;
    app.get("/home").await.assert_ok();
}

/// A stranger who signed up with the address of someone else does not lock them out.
#[rwfw_macros::test]
async fn an_app_that_confirms_the_email_asks_that_first() {
    let app = boot_with(builder().config("auth.email_confirmation", "optional")).await;
    let ana = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    app.sign_in(ana.id).await;
    app.get(SETUP).await.assert_redirect("/auth/email/pending");
    app.post(SETUP)
        .accept_json()
        .json(&json!({ "one_time_code": "000000" }))
        .await
        .assert_status(403)
        .assert_see("email_not_confirmed");
}

// --- who has to have one ------------------------------------------------------------------------

/// In `optional`, someone obliged who did not confirm the email yet: every page they are sent to
/// opens, and the last one is the setup.
#[rwfw_macros::test]
async fn who_has_to_and_did_not_confirm_the_email_gets_there() {
    let app = boot_with(
        builder()
            .config("auth.email_confirmation", "optional")
            .config("auth.second_factor.required_roles", vec!["*"]),
    )
    .await;
    let ana = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    sign_in(&app).await;
    let follow = async || {
        let mut path = "/home".to_string();
        for _ in 0..5 {
            let page = app.get(&path).await;
            match page.status().is_redirection() {
                true => path = location(&page).to_string(),
                false => return (path, page.assert_ok()),
            }
        }
        panic!("it goes around: {path}");
    };
    let (path, page) = follow().await;
    assert_eq!(path, "/auth/email/pending");
    // The way out is there, and the link that solves it goes to the session's address.
    page.assert_select("form[action='/auth/logout'] button");
    app.post("/auth/email/resend")
        .form(&[("email", "someone@example.com")])
        .await
        .assert_redirect("/auth/email/pending");
    app.jobs().drain().await.assert_all_completed();
    let link = app
        .mail()
        .last_to(EMAIL)
        .link_containing("/auth/email/confirm/")
        .unwrap();
    // Signed in: one button, no password.
    app.post(&link)
        .form(&[("_back", link.as_str())])
        .await
        .assert_redirect("/home");
    let found = rwfw_core::auth::find_user_by_id(app.db(), ana.id).await;
    assert!(found.unwrap().unwrap().email_verified);
    let (path, _) = follow().await;
    assert!(path.starts_with(SETUP), "{path}");
}

#[rwfw_macros::test(app = required)]
async fn an_admin_without_one_only_gets_to_the_setup(app: TestApp) {
    let admin = admin(&app).await;
    sign_in(&app).await;
    let page = app.get("/demo/projects").await;
    assert_eq!(
        location(&page),
        "/auth/second-factor/setup?return_to=%2Fdemo%2Fprojects"
    );
    app.get("/home")
        .accept_json()
        .await
        .assert_status(403)
        .assert_see("second_factor_setup_required");
    app.get(SETUP)
        .await
        .assert_ok()
        .assert_see_text("Your account has to have this");
    // Turned on, everything opens; turned off, the next page is the setup again.
    let phone = app.second_factor(admin.id).await;
    app.remove_cookie(SESSION_COOKIE);
    sign_in(&app).await;
    type_code(&app, &phone.code())
        .await
        .assert_redirect("/home");
    app.get("/home").await.assert_ok();
    app.travel(Duration::minutes(1));
    on_page(&app, "off", &phone.code()).await;
    assert!(location(&app.get("/home").await).starts_with(SETUP));
    // The sign-out always opens.
    app.post("/auth/logout").await;
    assert!(app.cookie(SESSION_COOKIE).is_none());
}

#[rwfw_macros::test(app = required)]
async fn the_role_asks_from_the_next_page_on(app: TestApp) {
    let ana = ana(&app).await;
    sign_in(&app).await;
    app.get("/home").await.assert_ok();
    rwfw_core::auth::ensure_role(app.db(), "admin", "")
        .await
        .unwrap();
    rwfw_core::auth::assign_role(app.db(), ana.id, "admin")
        .await
        .unwrap();
    assert!(location(&app.get("/home").await).starts_with(SETUP));
    // The harness signs in past it.
    app.sign_in(ana.id).await;
    app.get("/home").await.assert_ok();
}

#[rwfw_macros::test]
async fn off_nobody_has_to_and_who_has_one_still_gives_the_code() {
    let app = boot_with(admins_must().config("auth.second_factor.enabled", false)).await;
    let admin = admin(&app).await;
    sign_in(&app).await;
    app.get("/home").await.assert_ok();
    app.get(PAGE).await.assert_not_found();
    app.get(SETUP).await.assert_not_found();
    let (id, now) = (admin.id, Sql::time(app.now()));
    sql!("UPDATE auth_users SET second_factor_at = {now} WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    owes_the_code(&app, "off").await;
}

/// Turned off in the app, whoever has one still depends on the support and on the notices.
#[rwfw_macros::test]
async fn off_the_mails_still_go_to_who_has_one() {
    let app = boot_with(builder()).await;
    let ana = ana(&app).await;
    app.second_factor(ana.id).await;
    app.jobs().drain().await;
    let config = app
        .config()
        .clone()
        .with_override("auth.second_factor.enabled", false)
        .unwrap();
    assert!(mod_auth::config::second_factor_mail_on(&config));
    let mut out = Vec::new();
    let args = [
        "auth:reset-second-factor",
        EMAIL,
        "--by",
        "bruno",
        "--reason",
        "lost phone",
    ];
    app.clock()
        .scope(rwfw_core::command::run_with(
            &args.map(String::from),
            &config,
            rwfw_app::run_migrations,
            rwfw_app::registered_modules,
            &mut out,
        ))
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    let mail = app.mail().last_to(EMAIL);
    assert_eq!(mail.subject(), "Two-step sign-in was removed");
    assert!(mail.link_containing("/auth/password/reset/").is_some());
}

// --- the confirmation ---------------------------------------------------------------------------

async fn project(app: &TestApp, owner: Uuid) -> String {
    app.sign_in(owner).await;
    app.post("/demo/projects/sample").await;
    let id: i64 = sql!("SELECT MIN(id) AS id FROM demo_projects")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "id")
        .unwrap();
    format!("/demo/projects/{id}")
}

#[rwfw_macros::test(app = on)]
async fn a_sensitive_action_asks_again_after_fifteen_minutes(app: TestApp) {
    let ana = ana(&app).await;
    let project = project(&app, ana.id).await;
    let archive = format!("{project}/archive");
    app.freeze();
    app.remove_cookie(SESSION_COOKIE);
    sign_in(&app).await;
    app.travel(Duration::seconds(899));
    app.post(&archive)
        .from(&project)
        .await
        .assert_redirect(&project);
    let no = false;
    sql!("UPDATE demo_projects SET archived = {no}")
        .execute(app.db())
        .await
        .unwrap();
    app.travel(Duration::seconds(1));
    let asked = app.post(&archive).from(&project).await;
    let back = project.replace('/', "%2F");
    assert_eq!(location(&asked), format!("/auth/confirm?return_to={back}"));
    app.post(&archive)
        .accept_json()
        .json(&json!({}))
        .await
        .assert_status(403)
        .assert_see("confirmation_required");

    // The password, and back to the page: nothing is sent again.
    let page = asked.follow().await.assert_ok();
    page.assert_select("input[name=password]")
        .assert_dont_select("input[name=one_time_code]");
    app.post("/auth/confirm")
        .from("/auth/confirm")
        .form(&[("password", "wrong-password")])
        .await
        .assert_errors(&["password"]);
    app.post("/auth/confirm")
        .form(&[("password", PASSWORD), ("return_to", project.as_str())])
        .await
        .assert_redirect(&project);
    app.post(&archive)
        .from(&project)
        .await
        .assert_redirect(&project);
}

#[rwfw_macros::test(app = on)]
async fn each_account_confirms_with_what_it_has(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    app.sign_in(ana.id).await;
    let asks = async |app: &TestApp| {
        let page = app.get("/auth/confirm").accept_json().await;
        page.json_value()["asks"].as_str().unwrap().to_string()
    };
    assert_eq!(asks(&app).await, "code");
    // The password does not stand for the code.
    app.post("/auth/confirm")
        .from("/auth/confirm")
        .form(&[("password", PASSWORD)])
        .await
        .assert_errors(&["one_time_code"]);
    app.post("/auth/confirm")
        .form(&[("one_time_code", phone.code())])
        .await
        .assert_redirect("/home");

    // Whoever does not know the answer may leave.
    app.get("/auth/confirm")
        .await
        .assert_select("form[action='/auth/logout'] button");

    // An account of a link or of a provider only signs in again.
    let bia = UserFactory::new()
        .email("bia@example.com")
        .create(&app)
        .await;
    let id = bia.id;
    sql!("UPDATE auth_users SET password_hash = NULL WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    app.sign_in(bia.id).await;
    assert_eq!(asks(&app).await, "sign_in");
    app.post("/auth/confirm")
        .form(&[("return_to", "/demo/projects")])
        .await
        .assert_redirect("/auth/login?return_to=%2Fdemo%2Fprojects");
    assert!(app.cookie(SESSION_COOKIE).is_none());
    assert_eq!(sessions(&app, bia.id).await, 0);
}

// An app's own actions: one that wants a confirmation of the last five minutes, and one that uses it
// up.

struct Payments;

async fn pay_soon(confirmed: Confirmed) -> Result<&'static str, AppError> {
    confirmed.within(std::time::Duration::from_secs(300))?;
    Ok("paid")
}

async fn pay_each(
    confirmed: Confirmed,
    State(state): State<AppState>,
) -> Result<&'static str, AppError> {
    confirmed.spend(&state.db).await?;
    Ok("paid")
}

async fn pay_all(
    confirmed: Confirmed,
    State(state): State<AppState>,
) -> Result<&'static str, AppError> {
    let internal = |error: sea_orm::DbErr| AppError::Internal(error.into());
    let txn = state.db.begin().await.map_err(internal)?;
    confirmed.spend(&txn).await?;
    mod_auth::accounts::lock(&txn, confirmed.user().id)
        .await
        .map_err(internal)?;
    txn.commit().await.map_err(internal)?;
    Ok("paid")
}

impl Module for Payments {
    fn name(&self) -> &str {
        "payments"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/soon", post(pay_soon))
            .route("/each", post(pay_each))
            .route("/all", post(pay_all))
    }
}

async fn payments() -> TestApp {
    let build = async |config| {
        let mut app = RwfwApp::new(config)
            .web_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web"))
            .template_embed(rwfw_app::embed::template_embed())
            .asset_embed(rwfw_app::embed::asset_embed());
        for module in rwfw_app::registered_modules() {
            app = app.module(module);
        }
        app.module(Box::new(Payments)).build().await
    };
    builder().boot(build, rwfw_app::run_migrations).await
}

#[rwfw_macros::test(app = payments)]
async fn an_action_may_want_less_time(app: TestApp) {
    let ana = ana(&app).await;
    app.freeze();
    app.sign_in(ana.id).await;
    app.travel(Duration::seconds(299));
    app.post("/payments/soon").await.assert_ok();
    app.travel(Duration::seconds(1));
    let asked = app.post("/payments/soon").from("/home").await;
    assert_eq!(location(&asked), "/auth/confirm?return_to=%2Fhome");
    // The default of fifteen minutes still holds elsewhere.
    app.post("/payments/each").await.assert_ok();
}

/// An action that also locks the account, or deletes it, does not deadlock with its double.
#[rwfw_macros::test(app = payments, flavor = "multi_thread")]
async fn spending_and_locking_the_account_wait_in_line(app: TestApp) {
    let ana = ana(&app).await;
    app.sign_in(ana.id).await;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let app = app.clone();
        tasks.spawn(async move {
            let request = app.post("/payments/all").accept_json().json(&json!({}));
            request.await.status().as_u16()
        });
    }
    let mut answers = tasks.join_all().await;
    answers.sort();
    assert_eq!(answers, [200, 403, 403, 403, 403, 403, 403, 403]);
}

/// "Ask every time": of eight requests at once, one goes on.
#[rwfw_macros::test(app = payments, flavor = "multi_thread")]
async fn a_confirmation_is_spent_once(app: TestApp) {
    let ana = ana(&app).await;
    app.sign_in(ana.id).await;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let app = app.clone();
        tasks.spawn(async move {
            let request = app.post("/payments/each").accept_json().json(&json!({}));
            request.await.status().as_u16()
        });
    }
    let answers = tasks.join_all().await;
    let paid = answers.iter().filter(|status| **status == 200).count();
    assert_eq!(paid, 1, "{answers:?}");
    assert!(answers.iter().all(|status| matches!(status, 200 | 403)));
    // Confirmed again, it is worth one more.
    app.post("/auth/confirm")
        .form(&[("password", PASSWORD)])
        .await;
    app.post("/payments/each").await.assert_ok();
}

/// A session made by the app's own code did not prove who the person is.
#[rwfw_macros::test(app = on)]
async fn a_session_the_app_made_is_not_confirmed(app: TestApp) {
    let ana = ana(&app).await;
    let project = project(&app, ana.id).await;
    let token = app
        .clock()
        .scope(rwfw_core::auth::create_session(
            app.db(),
            ana.id,
            86_400,
            None,
            None,
        ))
        .await
        .unwrap();
    app.set_cookie(SESSION_COOKIE, &token);
    app.get("/home").await.assert_ok();
    let asked = app.post(&format!("{project}/archive")).from(&project).await;
    assert!(location(&asked).starts_with("/auth/confirm"));
}

// --- the account --------------------------------------------------------------------------------

/// The mailbox alone does not beat the two steps, in an account that never proved it either.
#[rwfw_macros::test(app = on)]
async fn a_new_password_does_not_turn_it_off(app: TestApp) {
    for verified in [true, false] {
        let email = format!("{verified}@example.com");
        let mut person = UserFactory::new().email(&email).password(PASSWORD);
        if !verified {
            person = person.unverified();
        }
        let person = person.create(&app).await;
        app.second_factor(person.id).await;
        app.remove_cookie(SESSION_COOKIE);
        app.post("/auth/password/forgot")
            .form(&[("email", &email)])
            .await;
        app.jobs().drain().await.assert_all_completed();
        let link = app.mail().last_to(&email);
        let link = link.link_containing("/auth/password/reset/").unwrap();
        let path = &link[link.find("/auth/").unwrap()..];
        app.post(path)
            .form(&[
                ("_back", path),
                ("password", "a-brand-new-one-42"),
                ("password_confirmation", "a-brand-new-one-42"),
            ])
            .await;
        app.post("/auth/login")
            .form(&[
                ("email", email.as_str()),
                ("password", "a-brand-new-one-42"),
            ])
            .await
            .assert_redirect("/home");
        owes_the_code(&app, &email).await;
    }
}

#[rwfw_macros::test(app = on)]
async fn the_support_lets_a_person_in(app: TestApp) {
    let ana = ana(&app).await;
    let release = async |reset: Reset| {
        let txn = app.db().begin().await.unwrap();
        let done = app
            .clock()
            .scope(second_factor::reset(app.state(), &txn, ana.id, reset))
            .await;
        if done.is_ok() {
            txn.commit().await.unwrap();
        }
        done
    };
    let by = || Reset::by("bruno@example.com", "lost the phone, checked by phone");
    assert!(matches!(release(by()).await, Err(ResetError::NotOn)));
    app.second_factor(ana.id).await;
    let nobody = Reset::by("bruno@example.com", " ");
    assert!(matches!(release(nobody).await, Err(ResetError::NoReason)));

    app.sign_in(ana.id).await;
    release(by()).await.unwrap();
    assert_eq!(sessions(&app, ana.id).await, 0);
    assert_eq!(events(&app, ana.id).await, ["on", "released"]);
    let id = ana.id;
    let row = sql!(
        "SELECT actor, reason FROM auth_second_factor_events \
         WHERE user_id = {id} AND event = 'released'"
    )
    .one(app.db())
    .await
    .unwrap();
    assert_eq!(
        row.try_get::<String>("", "actor").unwrap(),
        "bruno@example.com"
    );
    // Who found the password out does not get in: it stopped working.
    app.remove_cookie(SESSION_COOKIE);
    sign_in(&app).await.assert_errors(&["email"]);
    app.jobs().drain().await.assert_all_completed();
    let mail = app.mail().last_to(EMAIL);
    assert_eq!(mail.subject(), "Two-step sign-in was removed");
    assert!(mail.link_containing("/auth/password/reset/").is_some());
}

#[rwfw_macros::test(app = on)]
async fn a_release_may_keep_the_password(app: TestApp) {
    let ana = ana(&app).await;
    app.second_factor(ana.id).await;
    let txn = app.db().begin().await.unwrap();
    let reset = Reset::by("support", "checked by phone").keep_password();
    second_factor::reset(app.state(), &txn, ana.id, reset)
        .await
        .unwrap();
    txn.commit().await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    let mail = app.mail().last_to(EMAIL);
    assert!(mail.link_containing("/auth/password/reset/").is_none());
    sign_in(&app).await.assert_redirect("/home");
    app.get("/home").await.assert_ok();
}
