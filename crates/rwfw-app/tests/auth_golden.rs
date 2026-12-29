//! R38, C0: the golden files of everything the user of mod-auth (and the core's error answers)
//! reads, written with the code as it was before the message catalog. After the migration an
//! app with no `app.locale` must give the same bytes, so this test stays and the files do not
//! change. The one exception so far is in `core.txt`: the CSRF refusal of a request that wants
//! JSON is JSON since the R38.
//!
//! `RWFW_GOLDEN=record cargo test -p rwfw-app --test auth_golden` writes the files in
//! `tests/golden/`; without it the test compares byte by byte and a difference names the file
//! and the first lines that differ. A recorded file that is no longer produced is not removed:
//! delete it by hand.
//!
//! What is recorded, and where:
//! - `golden/mail/<name>[.<variant>].{html,txt,subject}`: the nine Mailables of mod-auth in
//!   every variant their templates have, rendered as the worker does (`app.mail().render`),
//!   with the clock frozen at 2026-03-14 09:30:00 UTC, so `works_for` and the dates are stable.
//! - `golden/pages/<name>.html`: the HTML of every page of mod-auth that answers a GET, in the
//!   variants the templates have, and of pages a POST answers with HTML (the 409 of an email
//!   already in use).
//! - `golden/json/<route>.json`: the answer of each form route to an invalid submission, with
//!   `Accept: application/json`, one object by case: `{"status": .., "body": ..}`; the keys are
//!   sorted so a `HashMap` of errors does not change the file.
//! - `golden/flash.txt`: `<flow>.<kind>: <text>`, the flash each flow leaves after its redirect.
//! - `golden/core.txt`: the status, the `Content-Type` and the body of each variant of
//!   `AppError`, of the CSRF 403, of the router's 404 and 405, of the `method_override` 413 and of
//!   the body the extractor cannot read.
//!
//! What is normalized in the pages (the markers are fixed text; nothing else is touched):
//! - the tokens of the links (`{token}`): the test knows the raw token it issued, and the
//!   reset, confirmation and change links carry it in the URL and in the form's `action`;
//! - the CSRF token (`{csrf}`) in `<meta name="csrf-token">` and in every `_csrf` field: it
//!   is drawn for each app;
//! - the CSP nonces and hashes (`{nonce}`, `{hash}`), when the page has them: they change on
//!   each request;
//! - the version of the assets (`{version}`), when the URL has one;
//! - the `lang` of the page (`{lang}`): the base layout had `pt-br` fixed over English texts, and
//!   now says the locale. The texts are what must not change.
//!
//! The mails need no normalization: the clock is frozen and the IDs of the mail are not in the
//! text. The JSON of an error loses its `code`, which came with the catalog and is not a text: the
//! `error` and the `errors` beside it are what must not change.
//!
//! The flashes of mod-auth (29 calls of `with_error`, `with_info` and `with_success`) that no
//! flow here reaches, with the reason:
//! - `routes/sso/[provider]/start.rs:67`: "Failed to start SSO login" when the row of the
//!   state cannot be saved: only a database that fails reaches it.
//! - `routes/sso/[provider]/callback.rs:86`: "Invalid SSO login state" when the row cannot be
//!   read: the same.
//! - `routes/sso/[provider]/callback.rs:130`: "SSO user is not allowed" when `resolve` fails
//!   (a database error); the same text comes from a refusal (`NotVerified`), which is recorded.
//! - `routes/sso/[provider]/callback.rs:147`: "Failed to create session": the same.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`. The files are the same in both.

#[allow(dead_code)]
mod idp;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use axum::http::Method;
use axum::response::IntoResponse as _;
use chrono::{DateTime, Utc};
use idp::{Claims, Idp, PROVIDER, callback, key, start, with_idp};
use mod_auth::mail::{
    AccountExists, EmailChange, EmailChangeRequested, EmailChanged, EmailConfirmation, Exists,
    Invite, PasswordChanged, PasswordReset, SsoOnly,
};
use mod_auth::tokens::{self, Purpose};
use rwfw_core::error::AppError;
use rwfw_core::mail::Address;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, TestUser, UserFactory};
use serde_json::{Value, json};

const PASSWORD: &str = "supersecret123";
const NAME: &str = "Ana";
const IP: &str = "198.51.100.4";
/// The instant the clock of every app of this file stops at.
const FROZEN_AT: &str = "2026-03-14T09:30:00Z";

// --- the files ---------------------------------------------------------------------------------

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn recording() -> bool {
    std::env::var("RWFW_GOLDEN").is_ok_and(|value| value == "record")
}

/// The files of a test: each `check` records or compares; `finish` fails with every difference.
#[derive(Default)]
struct Golden {
    failures: Vec<String>,
}

impl Golden {
    fn check(&mut self, rel: &str, actual: &str) {
        let path = golden_dir().join(rel);
        if recording() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, actual).unwrap();
            return;
        }
        match std::fs::read(&path) {
            Err(_) => self.failures.push(format!(
                "{rel}: the file is missing (RWFW_GOLDEN=record writes it)"
            )),
            Ok(expected) if expected == actual.as_bytes() => {}
            Ok(expected) => self.failures.push(format!(
                "{rel}: differs\n{}",
                first_difference(&String::from_utf8_lossy(&expected), actual)
            )),
        }
    }

    fn finish(self) {
        assert!(
            self.failures.is_empty(),
            "{} golden file(s) differ:\n\n{}",
            self.failures.len(),
            self.failures.join("\n\n")
        );
    }
}

/// The first lines that differ: the line number, what the file has, what the code gave.
fn first_difference(expected: &str, actual: &str) -> String {
    let (left, right): (Vec<_>, Vec<_>) = (expected.lines().collect(), actual.lines().collect());
    let at = (0..left.len().max(right.len()))
        .find(|&i| left.get(i) != right.get(i))
        .unwrap_or(0);
    let show = |lines: &[&str]| {
        lines
            .iter()
            .skip(at)
            .take(3)
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let trailing = if left.len() == right.len() && (at == 0 && left == right) {
        "\n  (the lines are the same: the line ends or the final newline differ)"
    } else {
        ""
    };
    format!(
        "  from line {}:\n  the file has:\n{}\n  the code gave:\n{}{trailing}",
        at + 1,
        show(&left),
        show(&right)
    )
}

/// A JSON value with the keys of every object sorted.
fn canonical(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<_, _> = map.into_iter().map(|(k, v)| (k, canonical(v))).collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        other => other,
    }
}

/// The JSON of an error without its `code`: see the top of the file.
fn without_code(mut value: Value) -> Value {
    if let Value::Object(map) = &mut value
        && (map.contains_key("error") || map.contains_key("errors"))
    {
        map.remove("code");
    }
    value
}

// --- the apps ----------------------------------------------------------------------------------

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    let app = builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await;
    // Stopped before the first request: the mails, the tokens and the sessions of the app have
    // times that do not move.
    app.freeze();
    app.travel_to(FROZEN_AT.parse::<DateTime<Utc>>().unwrap());
    app
}

/// Every feature that sends mail on, and the confirmation in `required`.
fn all_on() -> TestAppBuilder {
    TestApp::builder()
        .config("auth.password_reset", true)
        .config("auth.invites", true)
        .config("auth.email_change", true)
        .config("auth.email_confirmation", "required")
}

async fn everything() -> TestApp {
    boot_with(all_on()).await
}

/// The change of email with the reset off and the confirmation `optional`: the variants of the
/// mails that depend on `auth.password_reset`.
async fn without_reset() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.email_change", true)
            .config("auth.email_confirmation", "optional"),
    )
    .await
}

async fn plain() -> TestApp {
    boot_with(TestApp::builder()).await
}

async fn ana(app: &TestApp) -> TestUser {
    UserFactory::new()
        .name(NAME)
        .email("ana@example.com")
        .password(PASSWORD)
        .create(app)
        .await
}

async fn unconfirmed(app: &TestApp, email: &str) -> TestUser {
    UserFactory::new()
        .name(NAME)
        .email(email)
        .password(PASSWORD)
        .unverified()
        .create(app)
        .await
}

/// A raw token of `purpose` for `user`, as the worker would have mailed it.
async fn token(app: &TestApp, purpose: Purpose, user: Option<&TestUser>, email: &str) -> String {
    token_with(app, purpose, user, email, None).await
}

async fn token_with(
    app: &TestApp,
    purpose: Purpose,
    user: Option<&TestUser>,
    email: &str,
    data: Option<Value>,
) -> String {
    app.clock()
        .scope(tokens::issue(
            app.db(),
            purpose,
            user.map(|user| user.id),
            email,
            data,
            86_400,
        ))
        .await
        .unwrap()
        .token
}

/// Nobody signed in.
fn signed_out(app: &TestApp) {
    app.remove_cookie("rwfw_session");
}

fn text_of(response: &TestResponse) -> String {
    response.text()
}

// --- the mails ---------------------------------------------------------------------------------

fn to() -> Address {
    Address::parse("ana@example.com").unwrap()
}

/// The three files of a rendered mail.
async fn mail<T: rwfw_core::mail::Mailable>(g: &mut Golden, app: &TestApp, name: &str, value: T) {
    let sent = app.mail().render(value).await;
    g.check(
        &format!("mail/{name}.html"),
        sent.html().expect("a mail of mod-auth has an HTML part"),
    );
    g.check(&format!("mail/{name}.txt"), sent.text());
    g.check(&format!("mail/{name}.subject"), sent.subject());
}

#[rwfw_macros::test(app = everything)]
async fn the_mails_with_the_reset_on(app: TestApp) {
    let mut g = Golden::default();
    let in_secs = |seconds: i64| app.now() + chrono::Duration::seconds(seconds);
    let token = || "preview-token-not-a-real-one".to_string();

    for (variant, set) in [("reset", false), ("set", true)] {
        let value = PasswordReset {
            to: to(),
            token: token(),
            expires_at: in_secs(3_600),
            set,
        };
        mail(&mut g, &app, &format!("password_reset.{variant}"), value).await;
    }
    mail(
        &mut g,
        &app,
        "sso_only.one",
        SsoOnly {
            to: to(),
            providers: vec!["Google".into()],
            link: false,
        },
    )
    .await;
    mail(
        &mut g,
        &app,
        "sso_only.two",
        SsoOnly {
            to: to(),
            providers: vec!["Google".into(), "GitHub".into()],
            link: false,
        },
    )
    .await;
    mail(
        &mut g,
        &app,
        "password_changed.reset",
        PasswordChanged {
            to: to(),
            at: app.now(),
        },
    )
    .await;
    mail(
        &mut g,
        &app,
        "invite",
        Invite {
            to: to(),
            name: NAME.into(),
            token: token(),
            expires_at: in_secs(259_200),
            signs_in: false,
            from: None,
        },
    )
    .await;
    for (variant, signup) in [("signup", true), ("confirm", false)] {
        let value = EmailConfirmation {
            to: to(),
            token: token(),
            expires_at: in_secs(86_400),
            signup,
        };
        mail(
            &mut g,
            &app,
            &format!("email_confirmation.{variant}"),
            value,
        )
        .await;
    }
    // What the mail says follows `reset` (on here), `has_password`, the providers and the reason.
    let exists = |reason, has_password, providers: &[&str]| AccountExists {
        to: to(),
        reason,
        has_password,
        providers: providers.iter().map(|name| name.to_string()).collect(),
    };
    for (variant, value) in [
        ("signup.password", exists(Exists::Signup, true, &[])),
        ("change.password", exists(Exists::EmailChange, true, &[])),
        ("signup.sso", exists(Exists::Signup, false, &["Google"])),
        (
            "change.sso",
            exists(Exists::EmailChange, false, &["Google", "GitHub"]),
        ),
        ("signup.nothing", exists(Exists::Signup, false, &[])),
        (
            "signup.password_and_sso",
            exists(Exists::Signup, true, &["Google"]),
        ),
    ] {
        mail(&mut g, &app, &format!("account_exists.{variant}"), value).await;
    }
    mail(
        &mut g,
        &app,
        "email_change",
        EmailChange {
            to: to(),
            token: token(),
            expires_at: in_secs(86_400),
        },
    )
    .await;
    mail(
        &mut g,
        &app,
        "email_change_requested.reset",
        EmailChangeRequested {
            to: to(),
            new_email: "n***@example.org".into(),
        },
    )
    .await;
    mail(
        &mut g,
        &app,
        "email_changed.undo",
        EmailChanged {
            to: to(),
            new_email: "n***@example.org".into(),
            token: Some(token()),
            expires_at: Some(in_secs(7 * 86_400)),
        },
    )
    .await;
    mail(
        &mut g,
        &app,
        "email_changed.no_undo",
        EmailChanged {
            to: to(),
            new_email: "n***@example.org".into(),
            token: None,
            expires_at: None,
        },
    )
    .await;
    g.finish();
}

#[rwfw_macros::test(app = without_reset)]
async fn the_mails_with_the_reset_off(app: TestApp) {
    let mut g = Golden::default();
    mail(
        &mut g,
        &app,
        "password_changed.no_reset",
        PasswordChanged {
            to: to(),
            at: app.now(),
        },
    )
    .await;
    mail(
        &mut g,
        &app,
        "account_exists.signup.password.no_reset",
        AccountExists {
            to: to(),
            reason: Exists::Signup,
            has_password: true,
            providers: Vec::new(),
        },
    )
    .await;
    mail(
        &mut g,
        &app,
        "email_change_requested.no_reset",
        EmailChangeRequested {
            to: to(),
            new_email: "n***@example.org".into(),
        },
    )
    .await;
    g.finish();
}

// --- the pages ---------------------------------------------------------------------------------

/// The text between `before` and the next `after`, every time `before` shows up, becomes `marker`.
fn mask_between(text: &str, before: &str, after: &str, marker: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(before) {
        let value_at = at + before.len();
        out.push_str(&rest[..value_at]);
        let tail = &rest[value_at..];
        match tail.find(after) {
            Some(end) => {
                out.push_str(marker);
                rest = &tail[end..];
            }
            None => {
                rest = tail;
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A page as the golden file has it: see the top of the file for what changes.
fn normalize(html: &str, secrets: &[&str]) -> String {
    let mut out = html.to_string();
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        out = out.replace(secret, "{token}");
    }
    out = mask_between(&out, r#"name="csrf-token" content=""#, "\"", "{csrf}");
    out = mask_between(&out, r#"content="" name="csrf-token""#, "\"", "{csrf}");
    out = mask_between(&out, r#"name="_csrf" value=""#, "\"", "{csrf}");
    out = mask_between(&out, r#"nonce=""#, "\"", "{nonce}");
    out = mask_between(&out, "'nonce-", "'", "{nonce}");
    out = mask_between(&out, "'sha256-", "'", "{hash}");
    out = mask_between(&out, "'sha384-", "'", "{hash}");
    out = mask_between(&out, "?v=", "\"", "{version}");
    out = mask_between(&out, r#"<html lang=""#, "\"", "{lang}");
    out
}

/// A page: the status is asserted, the HTML is normalized and checked.
async fn page(g: &mut Golden, name: &str, response: TestResponse, status: u16, secrets: &[&str]) {
    assert_eq!(response.status().as_u16(), status, "{name}: {response:?}");
    g.check(
        &format!("pages/{name}.html"),
        &normalize(&text_of(&response), secrets),
    );
}

#[rwfw_macros::test(app = plain)]
async fn the_pages_of_the_default_config(app: TestApp) {
    let mut g = Golden::default();
    page(&mut g, "login", app.get("/auth/login").await, 200, &[]).await;
    page(
        &mut g,
        "login.return_to",
        app.get("/auth/login?return_to=%2Fblog%2Fposts").await,
        200,
        &[],
    )
    .await;
    page(
        &mut g,
        "register",
        app.get("/auth/register").await,
        200,
        &[],
    )
    .await;
    page(
        &mut g,
        "register.prefilled",
        app.get("/auth/register?email=ana%40example.com&return_to=%2Fblog%2Fposts")
            .await,
        200,
        &[],
    )
    .await;

    // The pages after an invalid submission: the errors and the old input come back by the
    // redirect, and are shown once.
    ana(&app).await;
    let wrong = app
        .post("/auth/login")
        .from("/auth/login")
        .form(&[
            ("email", "ana@example.com"),
            ("password", "not-the-password"),
        ])
        .await;
    page(
        &mut g,
        "login.wrong_password",
        wrong.follow().await,
        200,
        &[],
    )
    .await;
    let invalid = app
        .post("/auth/register")
        .from("/auth/register")
        .form(&[
            ("name", ""),
            ("email", "not-an-email"),
            ("password", "short"),
            ("password_confirmation", "different"),
        ])
        .await;
    page(&mut g, "register.invalid", invalid.follow().await, 200, &[]).await;
    let taken = app
        .post("/auth/register")
        .from("/auth/register")
        .form(&[
            ("name", "Other"),
            ("email", "ana@example.com"),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ])
        .await;
    page(
        &mut g,
        "register.email_taken",
        taken.follow().await,
        200,
        &[],
    )
    .await;
    g.finish();
}

#[rwfw_macros::test(app = plain)]
async fn the_pages_of_the_closed_and_sso_configs(_app: TestApp) {
    let mut g = Golden::default();
    // Sign-up closed.
    let closed = boot_with(TestApp::builder().config("auth.registration", false)).await;
    page(
        &mut g,
        "login.closed",
        closed.get("/auth/login").await,
        200,
        &[],
    )
    .await;
    page(
        &mut g,
        "register.closed",
        closed.get("/auth/register").await,
        200,
        &[],
    )
    .await;
    // The provider of the test IdP, with the password form and without it.
    let idp = Idp::spawn(key("a")).await;
    let sso = boot_with(with_idp(&idp, TestApp::builder())).await;
    page(&mut g, "login.sso", sso.get("/auth/login").await, 200, &[]).await;
    let only = boot_with(with_idp(
        &idp,
        TestApp::builder().config("auth.password_login", false),
    ))
    .await;
    page(
        &mut g,
        "login.sso_only",
        only.get("/auth/login").await,
        200,
        &[],
    )
    .await;
    // No way to sign in at all.
    let none = boot_with(TestApp::builder().config("auth.password_login", false)).await;
    page(
        &mut g,
        "login.nothing",
        none.get("/auth/login").await,
        200,
        &[],
    )
    .await;
    g.finish();
}

#[rwfw_macros::test(app = everything)]
async fn the_pages_of_the_links(app: TestApp) {
    let mut g = Golden::default();

    // Login, with the reset on: the link to "Forgot your password?".
    page(
        &mut g,
        "login.reset_on",
        app.get("/auth/login").await,
        200,
        &[],
    )
    .await;

    // The reset and the invite.
    page(
        &mut g,
        "password_forgot",
        app.get("/auth/password/forgot").await,
        200,
        &[],
    )
    .await;
    page(
        &mut g,
        "password_forgot.prefilled",
        app.get("/auth/password/forgot?email=ana%40example.com")
            .await,
        200,
        &[],
    )
    .await;
    let user = ana(&app).await;
    let reset = token(&app, Purpose::PasswordReset, Some(&user), &user.email).await;
    page(
        &mut g,
        "password_reset",
        app.get(&format!("/auth/password/reset/{reset}")).await,
        200,
        &[&reset],
    )
    .await;
    // A new password that does not pass: the page comes back with the errors (its `_back`).
    let short = app
        .post(&format!("/auth/password/reset/{reset}"))
        .form(&[
            ("password", "short"),
            ("password_confirmation", "different"),
            ("_back", &format!("/auth/password/reset/{reset}")),
        ])
        .await;
    page(
        &mut g,
        "password_reset.invalid",
        short.follow().await,
        200,
        &[&reset],
    )
    .await;
    let invited = mod_auth::accounts::create_without_password(app.db(), "Bia", "bia@example.com")
        .await
        .unwrap();
    let invite = app
        .clock()
        .scope(tokens::issue(
            app.db(),
            Purpose::Invite,
            Some(invited),
            "bia@example.com",
            None,
            86_400,
        ))
        .await
        .unwrap()
        .token;
    page(
        &mut g,
        "password_reset.set",
        app.get(&format!("/auth/password/reset/{invite}")).await,
        200,
        &[&invite],
    )
    .await;
    page(
        &mut g,
        "link_invalid.reset",
        app.get("/auth/password/reset/not-a-live-token").await,
        404,
        &["not-a-live-token"],
    )
    .await;

    // The confirmation, link by link.
    page(
        &mut g,
        "link_invalid.confirmation",
        app.get("/auth/email/confirm/not-a-live-token").await,
        404,
        &["not-a-live-token"],
    )
    .await;
    let new_hash = rwfw_core::auth::hash_password_async(PASSWORD)
        .await
        .unwrap();
    let signup = token_with(
        &app,
        Purpose::Signup,
        None,
        "new@example.com",
        Some(json!({ "password_hash": new_hash, "name": "New" })),
    )
    .await;
    let path = format!("/auth/email/confirm/{signup}");
    page(
        &mut g,
        "email_confirm.signup",
        app.get(&path).await,
        200,
        &[&signup],
    )
    .await;
    let bad = app
        .post(&path)
        .form(&[("password", "not-the-password"), ("_back", &path)])
        .await;
    page(
        &mut g,
        "email_confirm.signup.wrong_password",
        bad.follow().await,
        200,
        &[&signup],
    )
    .await;

    let pending = unconfirmed(&app, "carlos@example.com").await;
    let confirm = token(
        &app,
        Purpose::EmailConfirmation,
        Some(&pending),
        &pending.email,
    )
    .await;
    let path = format!("/auth/email/confirm/{confirm}");
    page(
        &mut g,
        "email_confirm.password",
        app.get(&path).await,
        200,
        &[&confirm],
    )
    .await;
    app.sign_in(pending.id).await;
    page(
        &mut g,
        "email_confirm.confirm",
        app.get(&path).await,
        200,
        &[&confirm],
    )
    .await;
    signed_out(&app);
    app.sign_in(user.id).await;
    page(
        &mut g,
        "email_confirm.other",
        app.get(&path).await,
        403,
        &[&confirm],
    )
    .await;
    signed_out(&app);
    let nameless =
        mod_auth::accounts::create_without_password(app.db(), "Dani", "dani@example.com")
            .await
            .unwrap();
    let nameless = TestUser {
        id: nameless,
        name: "Dani".into(),
        email: "dani@example.com".into(),
        password: String::new(),
    };
    let no_password = token(
        &app,
        Purpose::EmailConfirmation,
        Some(&nameless),
        &nameless.email,
    )
    .await;
    page(
        &mut g,
        "email_confirm.sign_in",
        app.get(&format!("/auth/email/confirm/{no_password}")).await,
        200,
        &[&no_password],
    )
    .await;
    let done = token(&app, Purpose::EmailConfirmation, Some(&user), &user.email).await;
    page(
        &mut g,
        "email_confirm.confirmed",
        app.get(&format!("/auth/email/confirm/{done}")).await,
        200,
        &[&done],
    )
    .await;

    // "Check your email", and the page of a user who has not confirmed.
    page(
        &mut g,
        "email_sent",
        app.get("/auth/email/sent").await,
        200,
        &[],
    )
    .await;
    app.sign_in(pending.id).await;
    page(
        &mut g,
        "email_pending.link_sent",
        app.get("/auth/email/pending").await,
        200,
        &[],
    )
    .await;
    signed_out(&app);
    let lonely = unconfirmed(&app, "edu@example.com").await;
    app.sign_in(lonely.id).await;
    page(
        &mut g,
        "email_pending",
        app.get("/auth/email/pending").await,
        200,
        &[],
    )
    .await;
    signed_out(&app);
    app.sign_in(user.id).await;
    page(
        &mut g,
        "email_pending.confirmed",
        app.get("/auth/email/pending").await,
        200,
        &[],
    )
    .await;

    // The change of email: what the page offers to each kind of account.
    page(
        &mut g,
        "email_change.form",
        app.get("/auth/email/change").await,
        200,
        &[],
    )
    .await;
    let wrong = app
        .post("/auth/email/change")
        .from("/auth/email/change")
        .form(&[
            ("email", "ana@example.com"),
            ("password", "not-the-password"),
        ])
        .await;
    page(
        &mut g,
        "email_change.wrong_password",
        wrong.follow().await,
        200,
        &[],
    )
    .await;
    signed_out(&app);
    app.sign_in(lonely.id).await;
    page(
        &mut g,
        "email_change.confirm_first",
        app.get("/auth/email/change").await,
        200,
        &[],
    )
    .await;
    signed_out(&app);
    app.sign_in(nameless.id).await;
    page(
        &mut g,
        "email_change.password_first",
        app.get("/auth/email/change").await,
        200,
        &[],
    )
    .await;
    signed_out(&app);

    // The link to the new address.
    let change = token_with(
        &app,
        Purpose::EmailChange,
        Some(&user),
        &user.email,
        Some(json!({ "new_email": "ana.new@example.org" })),
    )
    .await;
    let path = format!("/auth/email/change/{change}");
    page(
        &mut g,
        "email_change_link.sign_in",
        app.get(&path).await,
        200,
        &[&change],
    )
    .await;
    app.sign_in(user.id).await;
    page(
        &mut g,
        "email_change_link.confirm",
        app.get(&path).await,
        200,
        &[&change],
    )
    .await;
    signed_out(&app);
    app.sign_in(pending.id).await;
    page(
        &mut g,
        "email_change_link.other",
        app.get(&path).await,
        403,
        &[&change],
    )
    .await;
    signed_out(&app);
    page(
        &mut g,
        "link_invalid.nothing",
        app.get("/auth/email/change/not-a-live-token").await,
        404,
        &["not-a-live-token"],
    )
    .await;
    // The new address is in use when the owner opens the link.
    app.sign_in(user.id).await;
    let taken = token_with(
        &app,
        Purpose::EmailChange,
        Some(&user),
        &user.email,
        Some(json!({ "new_email": pending.email })),
    )
    .await;
    page(
        &mut g,
        "email_change_link.taken",
        app.post(&format!("/auth/email/change/{taken}")).await,
        409,
        &[&taken],
    )
    .await;
    signed_out(&app);

    // The undo.
    let revert = token_with(
        &app,
        Purpose::EmailRevert,
        Some(&user),
        &user.email,
        Some(json!({ "old_email": user.email, "new_email": "ana.new@example.org" })),
    )
    .await;
    page(
        &mut g,
        "email_revert",
        app.get(&format!("/auth/email/revert/{revert}")).await,
        200,
        &[&revert],
    )
    .await;
    // An undo whose address another account holds now.
    let held = token_with(
        &app,
        Purpose::EmailRevert,
        Some(&user),
        &pending.email,
        Some(json!({ "old_email": pending.email, "new_email": "ana.new@example.org" })),
    )
    .await;
    page(
        &mut g,
        "email_revert.taken",
        app.post(&format!("/auth/email/revert/{held}")).await,
        409,
        &[&held],
    )
    .await;
    g.finish();
}

// --- the answers of the forms in JSON ----------------------------------------------------------

/// One route's file: the cases by name.
#[derive(Default)]
struct Cases(BTreeMap<String, Value>);

impl Cases {
    async fn add(&mut self, name: &str, response: TestResponse) {
        let body = serde_json::from_slice::<Value>(response.bytes())
            .unwrap_or_else(|_| Value::String(response.text()));
        self.0.insert(
            name.to_string(),
            json!({
                "status": response.status().as_u16(),
                "body": canonical(without_code(body)),
            }),
        );
    }

    fn check(self, g: &mut Golden, route: &str) {
        let value = Value::Object(self.0.into_iter().collect());
        let mut text = serde_json::to_string_pretty(&canonical(value)).unwrap();
        text.push('\n');
        g.check(&format!("json/{route}.json"), &text);
    }
}

/// A form, as the page posts it, asking for JSON.
async fn post_json(app: &TestApp, path: &str, fields: &[(&str, &str)]) -> TestResponse {
    app.post(path)
        .from_ip(IP)
        .from(path)
        .accept_json()
        .form(fields)
        .await
}

#[rwfw_macros::test(app = everything)]
async fn the_errors_of_the_forms(app: TestApp) {
    let mut g = Golden::default();
    let user = ana(&app).await;
    let other = unconfirmed(&app, "carlos@example.com").await;

    // login
    let mut cases = Cases::default();
    cases
        .add("no_fields", post_json(&app, "/auth/login", &[]).await)
        .await;
    cases
        .add(
            "wrong_password",
            post_json(
                &app,
                "/auth/login",
                &[
                    ("email", "ana@example.com"),
                    ("password", "not-the-password"),
                ],
            )
            .await,
        )
        .await;
    cases
        .add(
            "unknown_email",
            post_json(
                &app,
                "/auth/login",
                &[("email", "nobody@example.com"), ("password", PASSWORD)],
            )
            .await,
        )
        .await;
    cases
        .add(
            "invalid_email_and_empty_password",
            post_json(
                &app,
                "/auth/login",
                &[("email", "not-an-email"), ("password", "")],
            )
            .await,
        )
        .await;
    cases
        .add(
            "return_to_of_the_wrong_type",
            app.post("/auth/login")
                .from_ip(IP)
                .accept_json()
                .json(&json!({ "email": 3, "password": PASSWORD }))
                .await,
        )
        .await;
    cases.check(&mut g, "auth_login");

    // register (the confirmation is `required` here: the answer is the same for any email)
    let mut cases = Cases::default();
    cases
        .add("no_fields", post_json(&app, "/auth/register", &[]).await)
        .await;
    cases
        .add(
            "invalid_fields",
            post_json(
                &app,
                "/auth/register",
                &[
                    ("name", ""),
                    ("email", "not-an-email"),
                    ("password", "short"),
                    ("password_confirmation", "different"),
                ],
            )
            .await,
        )
        .await;
    cases
        .add(
            "short_password",
            post_json(
                &app,
                "/auth/register",
                &[
                    ("name", "New"),
                    ("email", "new@example.com"),
                    ("password", "short"),
                    ("password_confirmation", "short"),
                ],
            )
            .await,
        )
        .await;
    cases
        .add(
            "passwords_differ",
            post_json(
                &app,
                "/auth/register",
                &[
                    ("name", "New"),
                    ("email", "new@example.com"),
                    ("password", PASSWORD),
                    ("password_confirmation", "another-password-1"),
                ],
            )
            .await,
        )
        .await;
    cases
        .add(
            "missing_name",
            post_json(
                &app,
                "/auth/register",
                &[
                    ("email", "new@example.com"),
                    ("password", PASSWORD),
                    ("password_confirmation", PASSWORD),
                ],
            )
            .await,
        )
        .await;
    cases.check(&mut g, "auth_register.confirmation_on");

    // register with the confirmation off: the email already in use is a field error
    let plain = plain().await;
    ana(&plain).await;
    let mut cases = Cases::default();
    cases
        .add(
            "email_taken",
            post_json(
                &plain,
                "/auth/register",
                &[
                    ("name", "Other"),
                    ("email", "ana@example.com"),
                    ("password", PASSWORD),
                    ("password_confirmation", PASSWORD),
                ],
            )
            .await,
        )
        .await;
    cases
        .add(
            "email_taken_in_other_case",
            post_json(
                &plain,
                "/auth/register",
                &[
                    ("name", "Other"),
                    ("email", "ANA@Example.com"),
                    ("password", PASSWORD),
                    ("password_confirmation", PASSWORD),
                ],
            )
            .await,
        )
        .await;
    cases
        .add(
            "short_password",
            post_json(
                &plain,
                "/auth/register",
                &[
                    ("name", "New"),
                    ("email", "new@example.com"),
                    ("password", "short"),
                    ("password_confirmation", "short"),
                ],
            )
            .await,
        )
        .await;
    cases
        .add("no_fields", post_json(&plain, "/auth/register", &[]).await)
        .await;
    cases.check(&mut g, "auth_register");

    // forgot
    let mut cases = Cases::default();
    cases
        .add(
            "invalid_email",
            post_json(&app, "/auth/password/forgot", &[("email", "not-an-email")]).await,
        )
        .await;
    cases
        .add(
            "no_fields",
            post_json(&app, "/auth/password/forgot", &[]).await,
        )
        .await;
    cases.check(&mut g, "auth_password_forgot");

    // the new password
    let reset = token(&app, Purpose::PasswordReset, Some(&user), &user.email).await;
    let path = format!("/auth/password/reset/{reset}");
    let mut cases = Cases::default();
    cases
        .add(
            "short_password",
            post_json(
                &app,
                &path,
                &[("password", "short"), ("password_confirmation", "short")],
            )
            .await,
        )
        .await;
    cases
        .add(
            "passwords_differ",
            post_json(
                &app,
                &path,
                &[
                    ("password", "a-brand-new-one-42"),
                    ("password_confirmation", "another-password-1"),
                ],
            )
            .await,
        )
        .await;
    cases
        .add("no_fields", post_json(&app, &path, &[]).await)
        .await;
    cases
        .add(
            "invalid_link",
            post_json(
                &app,
                "/auth/password/reset/not-a-live-token",
                &[
                    ("password", "a-brand-new-one-42"),
                    ("password_confirmation", "a-brand-new-one-42"),
                ],
            )
            .await,
        )
        .await;
    cases
        .add(
            "invalid_link_on_get",
            app.get("/auth/password/reset/not-a-live-token")
                .accept_json()
                .await,
        )
        .await;
    cases.check(&mut g, "auth_password_reset_token");

    // "Send me a link"
    let mut cases = Cases::default();
    cases
        .add(
            "no_email_signed_out",
            post_json(&app, "/auth/email/resend", &[]).await,
        )
        .await;
    cases
        .add(
            "invalid_email",
            post_json(&app, "/auth/email/resend", &[("email", "not-an-email")]).await,
        )
        .await;
    cases.check(&mut g, "auth_email_resend");

    // the confirmation by its link
    let confirm = token(&app, Purpose::EmailConfirmation, Some(&other), &other.email).await;
    let path = format!("/auth/email/confirm/{confirm}");
    let mut cases = Cases::default();
    cases
        .add(
            "wrong_password",
            post_json(&app, &path, &[("password", "not-the-password")]).await,
        )
        .await;
    cases
        .add("no_password", post_json(&app, &path, &[]).await)
        .await;
    cases
        .add(
            "invalid_link",
            post_json(&app, "/auth/email/confirm/not-a-live-token", &[]).await,
        )
        .await;
    cases
        .add(
            "invalid_link_on_get",
            app.get("/auth/email/confirm/not-a-live-token")
                .accept_json()
                .await,
        )
        .await;
    app.sign_in(user.id).await;
    cases
        .add("other_session", post_json(&app, &path, &[]).await)
        .await;
    signed_out(&app);
    let nameless =
        mod_auth::accounts::create_without_password(app.db(), "Dani", "dani@example.com")
            .await
            .unwrap();
    let nameless = TestUser {
        id: nameless,
        name: "Dani".into(),
        email: "dani@example.com".into(),
        password: String::new(),
    };
    let sign_in_first = token(
        &app,
        Purpose::EmailConfirmation,
        Some(&nameless),
        &nameless.email,
    )
    .await;
    cases
        .add(
            "sign_in_first",
            post_json(&app, &format!("/auth/email/confirm/{sign_in_first}"), &[]).await,
        )
        .await;
    cases.check(&mut g, "auth_email_confirm_token");

    // the change of email
    app.sign_in(user.id).await;
    let mut cases = Cases::default();
    cases
        .add(
            "no_fields",
            post_json(&app, "/auth/email/change", &[]).await,
        )
        .await;
    cases
        .add(
            "invalid_email_and_empty_password",
            post_json(
                &app,
                "/auth/email/change",
                &[("email", "not-an-email"), ("password", "")],
            )
            .await,
        )
        .await;
    cases
        .add(
            "wrong_password",
            post_json(
                &app,
                "/auth/email/change",
                &[
                    ("email", "ana.new@example.org"),
                    ("password", "not-the-password"),
                ],
            )
            .await,
        )
        .await;
    cases
        .add(
            "same_email",
            post_json(
                &app,
                "/auth/email/change",
                &[("email", "ANA@example.com"), ("password", PASSWORD)],
            )
            .await,
        )
        .await;
    signed_out(&app);
    cases
        .add(
            "signed_out",
            post_json(
                &app,
                "/auth/email/change",
                &[("email", "ana.new@example.org"), ("password", PASSWORD)],
            )
            .await,
        )
        .await;
    app.sign_in(other.id).await;
    cases
        .add(
            "not_confirmed",
            post_json(
                &app,
                "/auth/email/change",
                &[("email", "carlos.new@example.org"), ("password", PASSWORD)],
            )
            .await,
        )
        .await;
    signed_out(&app);
    cases
        .add(
            "get_signed_out",
            app.get("/auth/email/change").accept_json().await,
        )
        .await;
    cases.check(&mut g, "auth_email_change");

    // the link to the new address
    let change = token_with(
        &app,
        Purpose::EmailChange,
        Some(&user),
        &user.email,
        Some(json!({ "new_email": "ana.new@example.org" })),
    )
    .await;
    let path = format!("/auth/email/change/{change}");
    let mut cases = Cases::default();
    cases
        .add(
            "invalid_link",
            post_json(&app, "/auth/email/change/not-a-live-token", &[]).await,
        )
        .await;
    cases
        .add("sign_in_first", post_json(&app, &path, &[]).await)
        .await;
    cases
        .add("sign_in_first_on_get", app.get(&path).accept_json().await)
        .await;
    app.sign_in(other.id).await;
    cases
        .add("other_session", post_json(&app, &path, &[]).await)
        .await;
    signed_out(&app);
    let taken = token_with(
        &app,
        Purpose::EmailChange,
        Some(&user),
        &user.email,
        Some(json!({ "new_email": other.email })),
    )
    .await;
    app.sign_in(user.id).await;
    cases
        .add(
            "email_taken",
            post_json(&app, &format!("/auth/email/change/{taken}"), &[]).await,
        )
        .await;
    signed_out(&app);
    cases.check(&mut g, "auth_email_change_token");

    // the undo
    let held = token_with(
        &app,
        Purpose::EmailRevert,
        Some(&user),
        &other.email,
        Some(json!({ "old_email": other.email, "new_email": "ana.new@example.org" })),
    )
    .await;
    let mut cases = Cases::default();
    cases
        .add(
            "invalid_link",
            post_json(&app, "/auth/email/revert/not-a-live-token", &[]).await,
        )
        .await;
    cases
        .add(
            "invalid_link_on_get",
            app.get("/auth/email/revert/not-a-live-token")
                .accept_json()
                .await,
        )
        .await;
    cases
        .add(
            "email_taken",
            post_json(&app, &format!("/auth/email/revert/{held}"), &[]).await,
        )
        .await;
    cases.check(&mut g, "auth_email_revert_token");
    g.finish();
}

/// Past the limit of each route: the message `limits::too_many` says, by kind. The clock is
/// frozen, so the time to wait is the same each run.
#[rwfw_macros::test(app = everything)]
async fn the_limits_of_the_forms(app: TestApp) {
    let mut g = Golden::default();
    let user = ana(&app).await;
    let other = unconfirmed(&app, "carlos@example.com").await;

    // sign-in: 5 by email and address
    let mut cases = Cases::default();
    let mut last = None;
    for _ in 0..6 {
        last = Some(
            post_json(
                &app,
                "/auth/login",
                &[
                    ("email", "ana@example.com"),
                    ("password", "not-the-password"),
                ],
            )
            .await,
        );
    }
    cases.add("sign_in", last.unwrap()).await;
    cases.check(&mut g, "limits.auth_login");

    // sign-up: 5 by email with the confirmation on
    let mut cases = Cases::default();
    let mut last = None;
    for _ in 0..6 {
        last = Some(
            post_json(
                &app,
                "/auth/register",
                &[
                    ("name", "New"),
                    ("email", "new@example.com"),
                    ("password", PASSWORD),
                    ("password_confirmation", PASSWORD),
                ],
            )
            .await,
        );
    }
    cases.add("sign_up", last.unwrap()).await;
    cases.check(&mut g, "limits.auth_register");

    // reset requests: 5 an hour by email
    let mut cases = Cases::default();
    let mut last = None;
    for _ in 0..6 {
        last = Some(
            post_json(
                &app,
                "/auth/password/forgot",
                &[("email", "ana@example.com")],
            )
            .await,
        );
    }
    cases.add("reset_requests", last.unwrap()).await;
    cases.check(&mut g, "limits.auth_password_forgot");

    // new password attempts: 20 by address
    let mut cases = Cases::default();
    let mut last = None;
    for _ in 0..21 {
        last = Some(
            post_json(
                &app,
                "/auth/password/reset/not-a-live-token",
                &[
                    ("password", "a-brand-new-one-42"),
                    ("password_confirmation", "a-brand-new-one-42"),
                ],
            )
            .await,
        );
    }
    cases.add("new_password_attempts", last.unwrap()).await;
    cases.check(&mut g, "limits.auth_password_reset_token");

    // confirmation attempts: 30 a minute by address
    let mut cases = Cases::default();
    let mut last = None;
    for _ in 0..31 {
        last = Some(post_json(&app, "/auth/email/confirm/not-a-live-token", &[]).await);
    }
    cases.add("confirmation_attempts", last.unwrap()).await;
    cases.check(&mut g, "limits.auth_email_confirm_token");

    // link requests: 3 an hour by email
    let mut cases = Cases::default();
    let mut last = None;
    for _ in 0..4 {
        last = Some(
            post_json(
                &app,
                "/auth/email/resend",
                &[("email", "carlos@example.com")],
            )
            .await,
        );
    }
    cases.add("link_requests", last.unwrap()).await;
    cases.check(&mut g, "limits.auth_email_resend");

    // email change requests: 5 an hour by user
    app.sign_in(user.id).await;
    let mut cases = Cases::default();
    let mut last = None;
    for _ in 0..6 {
        last = Some(
            post_json(
                &app,
                "/auth/email/change",
                &[
                    ("email", "ana.new@example.org"),
                    ("password", "not-the-password"),
                ],
            )
            .await,
        );
    }
    cases.add("email_change_requests", last.unwrap()).await;
    cases.check(&mut g, "limits.auth_email_change");
    signed_out(&app);

    // undo attempts: 10 by address
    let mut cases = Cases::default();
    let mut last = None;
    for _ in 0..11 {
        last = Some(post_json(&app, "/auth/email/revert/not-a-live-token", &[]).await);
    }
    cases.add("undo_attempts", last.unwrap()).await;
    cases.check(&mut g, "limits.auth_email_revert_token");
    let _ = other;
    g.finish();
}

// --- the flashes -------------------------------------------------------------------------------

/// `<kind>: <text>` of the flash the response left; the response has to have left one.
fn flash(response: &TestResponse) -> String {
    let carried = response
        .carried()
        .unwrap_or_else(|| panic!("the response left nothing: {response:?}"));
    let flash = carried
        .flash
        .as_ref()
        .unwrap_or_else(|| panic!("the response left no flash: {response:?}"));
    [
        ("success", &flash.success),
        ("error", &flash.error),
        ("info", &flash.info),
    ]
    .into_iter()
    .find_map(|(kind, text)| text.as_deref().map(|text| format!("{kind}: {text}")))
    .unwrap_or_else(|| panic!("an empty flash: {response:?}"))
}

#[derive(Default)]
struct Flashes(Vec<String>);

impl Flashes {
    /// `flow.kind: text`
    fn add(&mut self, flow: &str, response: &TestResponse) {
        let (kind, text) = flash(response)
            .split_once(": ")
            .map(|(k, t)| (k.to_string(), t.to_string()))
            .unwrap();
        assert!(!text.contains('\n'), "{flow}: the flash has a line break");
        self.0.push(format!("{flow}.{kind}: {text}"));
    }
}

#[rwfw_macros::test(app = everything)]
async fn the_flashes_of_the_flows(app: TestApp) {
    let mut g = Golden::default();
    let mut flashes = Flashes::default();
    let user = ana(&app).await;
    let pending = unconfirmed(&app, "carlos@example.com").await;

    // Forgot your password?
    let sent = post_html(
        &app,
        "/auth/password/forgot",
        &[("email", "ana@example.com")],
    )
    .await;
    flashes.add("password_forgot", &sent);

    // The new password, of an account with a password and of one without.
    let reset = token(&app, Purpose::PasswordReset, Some(&user), &user.email).await;
    let changed = post_html(
        &app,
        &format!("/auth/password/reset/{reset}"),
        &[
            ("password", "a-brand-new-one-42"),
            ("password_confirmation", "a-brand-new-one-42"),
        ],
    )
    .await;
    flashes.add("password_reset.had_a_password", &changed);
    let invited = mod_auth::accounts::create_without_password(app.db(), "Bia", "bia@example.com")
        .await
        .unwrap();
    let invite = app
        .clock()
        .scope(tokens::issue(
            app.db(),
            Purpose::Invite,
            Some(invited),
            "bia@example.com",
            None,
            86_400,
        ))
        .await
        .unwrap()
        .token;
    let set = post_html(
        &app,
        &format!("/auth/password/reset/{invite}"),
        &[
            ("password", "a-brand-new-one-42"),
            ("password_confirmation", "a-brand-new-one-42"),
        ],
    )
    .await;
    flashes.add("password_reset.had_no_password", &set);

    // Sign-up with the confirmation on, and "Send me a link".
    let registered = post_html(
        &app,
        "/auth/register",
        &[
            ("name", "New"),
            ("email", "new@example.com"),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ],
    )
    .await;
    flashes.add("register.confirmation_on", &registered);
    let resent = post_html(
        &app,
        "/auth/email/resend",
        &[("email", "carlos@example.com")],
    )
    .await;
    flashes.add("email_resend.signed_out", &resent);
    app.sign_in(pending.id).await;
    let resent = post_html(&app, "/auth/email/resend", &[]).await;
    flashes.add("email_resend.signed_in", &resent);
    signed_out(&app);

    // The confirmation by its link.
    let hash = rwfw_core::auth::hash_password_async(PASSWORD)
        .await
        .unwrap();
    let signup = |name: &'static str| json!({ "password_hash": hash, "name": name });
    let ready = token_with(
        &app,
        Purpose::Signup,
        None,
        "fresh@example.com",
        Some(signup("Fresh")),
    )
    .await;
    let done = post_html(
        &app,
        &format!("/auth/email/confirm/{ready}"),
        &[("password", PASSWORD)],
    )
    .await;
    flashes.add("email_confirm.signup", &done);
    signed_out(&app);
    let again = token_with(
        &app,
        Purpose::Signup,
        None,
        "ana@example.com",
        Some(signup("Ana")),
    )
    .await;
    let exists = post_html(
        &app,
        &format!("/auth/email/confirm/{again}"),
        &[("password", PASSWORD)],
    )
    .await;
    flashes.add("email_confirm.signup_account_exists", &exists);
    let nameless =
        mod_auth::accounts::create_without_password(app.db(), "Dani", "dani@example.com")
            .await
            .unwrap();
    let nameless = TestUser {
        id: nameless,
        name: "Dani".into(),
        email: "dani@example.com".into(),
        password: String::new(),
    };
    let first = token(
        &app,
        Purpose::EmailConfirmation,
        Some(&nameless),
        &nameless.email,
    )
    .await;
    let sign_in = post_html(&app, &format!("/auth/email/confirm/{first}"), &[]).await;
    flashes.add("email_confirm.sign_in_first", &sign_in);
    let confirm = token(
        &app,
        Purpose::EmailConfirmation,
        Some(&pending),
        &pending.email,
    )
    .await;
    app.sign_in(pending.id).await;
    let confirmed = post_html(&app, &format!("/auth/email/confirm/{confirm}"), &[]).await;
    flashes.add("email_confirm.confirm", &confirmed);
    signed_out(&app);
    let known = token(&app, Purpose::EmailConfirmation, Some(&user), &user.email).await;
    let already = post_html(&app, &format!("/auth/email/confirm/{known}"), &[]).await;
    flashes.add("email_confirm.already_confirmed", &already);

    // The change of email.
    app.sign_in(user.id).await;
    let asked = post_html(
        &app,
        "/auth/email/change",
        // The password the reset above left.
        &[
            ("email", "ana.new@example.org"),
            ("password", "a-brand-new-one-42"),
        ],
    )
    .await;
    flashes.add("email_change.asked", &asked);
    signed_out(&app);
    let change = token_with(
        &app,
        Purpose::EmailChange,
        Some(&user),
        &user.email,
        Some(json!({ "new_email": "ana.new@example.org" })),
    )
    .await;
    let path = format!("/auth/email/change/{change}");
    let no_session = post_html(&app, &path, &[]).await;
    flashes.add("email_change_link.sign_in_first", &no_session);
    app.sign_in(user.id).await;
    let changed = post_html(&app, &path, &[]).await;
    flashes.add("email_change_link.changed", &changed);
    signed_out(&app);
    let revert = token_with(
        &app,
        Purpose::EmailRevert,
        Some(&user),
        "ana@example.com",
        Some(json!({ "old_email": "ana@example.com", "new_email": "ana.new@example.org" })),
    )
    .await;
    let undone = post_html(&app, &format!("/auth/email/revert/{revert}"), &[]).await;
    flashes.add("email_revert.undone", &undone);

    // The start and the callback of the SSO, with the IdP of the tests.
    let idp = Idp::spawn(key("a")).await;
    let sso = boot_with(with_idp(&idp, TestApp::builder())).await;
    let unknown = sso.get("/auth/sso/nowhere/start").await;
    flashes.add("sso_start.unknown_provider", &unknown);
    for (flow, query, provider) in [
        ("sso_callback.denied", "error=access_denied", PROVIDER),
        ("sso_callback.no_code", "state=abc", PROVIDER),
        ("sso_callback.no_state", "code=abc", PROVIDER),
        (
            "sso_callback.unknown_provider",
            "code=abc&state=abc",
            "nowhere",
        ),
        (
            "sso_callback.state_not_ours",
            "code=abc&state=abc",
            PROVIDER,
        ),
    ] {
        let response = sso
            .get(&format!("/auth/sso/{provider}/callback?{query}"))
            .await;
        flashes.add(flow, &response);
    }
    // The state cookie is right and no row of the state exists.
    sso.set_cookie("rwfw_sso_state", "abc");
    let unsaved = sso
        .get(&format!("/auth/sso/{PROVIDER}/callback?code=abc&state=abc"))
        .await;
    flashes.add("sso_callback.state_not_saved", &unsaved);
    sso.remove_cookie("rwfw_sso_state");
    // The IdP answers with another nonce: the code does not exchange.
    let state = start(&sso, &idp).await;
    idp.published.lock().unwrap().nonce = "another-nonce".to_string();
    let failed = callback(&sso, &state).await;
    flashes.add("sso_callback.exchange_failed", &failed);
    // A sign-in that works.
    let signed_in = {
        let state = start(&sso, &idp).await;
        callback(&sso, &state).await
    };
    flashes.add("sso_callback.signed_in", &signed_in);
    // The refusals of `resolve`.
    for (flow, claims) in [(
        "sso_callback.not_verified",
        Claims {
            subject: "sso-user-2".into(),
            email: "unverified@example.com".into(),
            verified: false,
            ..Claims::default()
        },
    )] {
        idp.signs_in(claims);
        let state = start(&sso, &idp).await;
        flashes.add(flow, &callback(&sso, &state).await);
    }
    // An account with the email, whose provider did not confirm it.
    UserFactory::new()
        .email("usual@example.com")
        .password(PASSWORD)
        .create(&sso)
        .await;
    idp.signs_in(Claims {
        subject: "sso-user-3".into(),
        email: "usual@example.com".into(),
        verified: false,
        ..Claims::default()
    });
    let state = start(&sso, &idp).await;
    flashes.add("sso_callback.usual_method", &callback(&sso, &state).await);
    // An account with a password and no mark: sign in with it first.
    UserFactory::new()
        .email("password-first@example.com")
        .password(PASSWORD)
        .unverified()
        .create(&sso)
        .await;
    idp.signs_in(Claims {
        subject: "sso-user-4".into(),
        email: "password-first@example.com".into(),
        verified: true,
        ..Claims::default()
    });
    let state = start(&sso, &idp).await;
    flashes.add("sso_callback.password_first", &callback(&sso, &state).await);
    // The same, in an app without the password sign-in.
    let admin = boot_with(with_idp(
        &idp,
        TestApp::builder().config("auth.password_login", false),
    ))
    .await;
    UserFactory::new()
        .email("password-first@example.com")
        .password(PASSWORD)
        .unverified()
        .create(&admin)
        .await;
    let state = start(&admin, &idp).await;
    flashes.add("sso_callback.ask_admin", &callback(&admin, &state).await);
    // The start of the SSO past its limit.
    let mut limited = None;
    for _ in 0..31 {
        limited = Some(
            sso.get(&format!("/auth/sso/{PROVIDER}/start"))
                .from_ip("198.51.100.9")
                .await,
        );
    }
    flashes.add("sso_start.rate_limited", &limited.unwrap());
    // The IdP is down: the start cannot build the URL.
    let down = Idp::spawn(key("b")).await;
    down.down(true);
    let broken = boot_with(with_idp(&down, TestApp::builder())).await;
    flashes.add(
        "sso_start.idp_down",
        &broken.get(&format!("/auth/sso/{PROVIDER}/start")).await,
    );

    let mut text = flashes.0.join("\n");
    text.push('\n');
    g.check("flash.txt", &text);
    g.finish();
}

/// A form posted from a page, for HTML: the answer is a redirect that leaves a flash.
async fn post_html(app: &TestApp, path: &str, fields: &[(&str, &str)]) -> TestResponse {
    app.post(path).from_ip(IP).from(path).form(fields).await
}

// --- the answers of the core -------------------------------------------------------------------

/// One case of `core.txt`.
async fn answer(lines: &mut Vec<String>, case: &str, response: axum::response::Response) {
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    describe(
        lines,
        case,
        parts.status.as_u16(),
        parts
            .headers
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        parts
            .headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        &String::from_utf8_lossy(&bytes),
    );
}

fn describe(
    lines: &mut Vec<String>,
    case: &str,
    status: u16,
    content_type: Option<&str>,
    retry_after: Option<&str>,
    body: &str,
) {
    lines.push(format!("## {case}"));
    lines.push(format!("status: {status}"));
    lines.push(format!("content-type: {}", content_type.unwrap_or("-")));
    if let Some(wait) = retry_after {
        lines.push(format!("retry-after: {wait}"));
    }
    let body = match serde_json::from_str::<Value>(body) {
        Ok(json) => without_code(json).to_string(),
        Err(_) => normalize(body, &[]),
    };
    lines.push(format!("body: {body:?}"));
    lines.push(String::new());
}

fn described(lines: &mut Vec<String>, case: &str, response: &TestResponse) {
    describe(
        lines,
        case,
        response.status().as_u16(),
        response.header("content-type"),
        response.header("retry-after"),
        &response.text(),
    );
}

#[rwfw_macros::test(app = plain)]
async fn the_answers_of_the_core(app: TestApp) {
    let mut g = Golden::default();
    let mut lines = Vec::new();

    // Each variant of `AppError`, as the response of a handler that returns it.
    let one = |field: &str, text: &str| {
        std::collections::HashMap::from([(field.to_string(), vec![text.to_string()])])
    };
    let errors: Vec<(&str, AppError)> = vec![
        ("app_error.not_found", AppError::NotFound("Post".into())),
        (
            "app_error.unauthorized",
            AppError::Unauthorized("who are you".into()),
        ),
        (
            "app_error.forbidden",
            AppError::Forbidden("not yours".into()),
        ),
        (
            "app_error.validation",
            AppError::Validation(one("title", "Title is required")),
        ),
        (
            "app_error.bad_request",
            AppError::BadRequest("a bad one".into()),
        ),
        ("app_error.conflict", AppError::Conflict("key taken".into())),
        (
            "app_error.bad_gateway",
            AppError::BadGateway("the s3 said no".into()),
        ),
        (
            "app_error.payload_too_large",
            AppError::PayloadTooLarge("the file is over 10 MB".into()),
        ),
        (
            "app_error.internal",
            AppError::Internal(anyhow::anyhow!("a secret detail")),
        ),
        (
            "app_error.too_many_requests.no_wait",
            AppError::too_many_requests(None),
        ),
        (
            "app_error.too_many_requests.wait",
            AppError::too_many_requests(Some(Duration::from_millis(1500))),
        ),
        (
            "app_error.too_many_requests.errors",
            AppError::TooManyRequests {
                retry_after: Some(Duration::from_secs(90)),
                errors: one(
                    "email",
                    "Too many sign-in attempts. Try again in 2 minutes.",
                ),
            },
        ),
        (
            "app_error.unavailable.no_wait",
            AppError::Unavailable { retry_after: None },
        ),
        (
            "app_error.unavailable.wait",
            AppError::Unavailable {
                retry_after: Some(Duration::from_secs(7)),
            },
        ),
    ];
    for (case, error) in errors {
        answer(&mut lines, case, error.into_response()).await;
    }

    // The router and the layers, with a request.
    described(
        &mut lines,
        "router.not_found.html",
        &app.get("/no/such/page").await,
    );
    described(
        &mut lines,
        "router.not_found.json",
        &app.get("/no/such/page").accept_json().await,
    );
    described(
        &mut lines,
        "router.method_not_allowed",
        &app.request(Method::PUT, "/auth/login").await,
    );
    described(
        &mut lines,
        "router.method_not_allowed.json",
        &app.request(Method::PUT, "/auth/login").accept_json().await,
    );
    described(
        &mut lines,
        "csrf.missing_token",
        &app.post("/auth/login")
            .without_csrf()
            .form(&[("email", "ana@example.com"), ("password", PASSWORD)])
            .await,
    );
    described(
        &mut lines,
        "csrf.missing_token.json",
        &app.post("/auth/login")
            .without_csrf()
            .accept_json()
            .form(&[("email", "ana@example.com"), ("password", PASSWORD)])
            .await,
    );
    let huge = vec![b'a'; 2 * 1024 * 1024 + 1];
    described(
        &mut lines,
        "method_override.too_large",
        &app.post("/auth/login")
            .body(huge, "application/x-www-form-urlencoded")
            .await,
    );

    // What the extractor of a form says about a body it cannot read.
    described(
        &mut lines,
        "input.unsupported_media_type",
        &app.post("/auth/login")
            .accept_json()
            .body("email=a", "text/plain")
            .await,
    );
    described(
        &mut lines,
        "input.malformed_json",
        &app.post("/auth/login")
            .accept_json()
            .body("{\"email\":", "application/json")
            .await,
    );
    described(
        &mut lines,
        "input.json_of_the_wrong_type",
        &app.post("/auth/login")
            .accept_json()
            .body("{\"email\": 3, \"password\": \"x\"}", "application/json")
            .await,
    );
    described(
        &mut lines,
        "input.json_missing_field",
        &app.post("/auth/login")
            .accept_json()
            .body("{\"email\": \"a@example.com\"}", "application/json")
            .await,
    );

    // A protected page and a refused action, signed out and without the permission.
    described(
        &mut lines,
        "guard.signed_out.html",
        &app.get("/blog/posts/create").await,
    );
    described(
        &mut lines,
        "guard.signed_out.json",
        &app.get("/blog/posts/create").accept_json().await,
    );
    let editor = UserFactory::new().role("editor").create(&app).await;
    app.sign_in(editor.id).await;
    let post = [
        ("title", "By a role"),
        ("body", "A body long enough for the rules."),
    ];
    described(
        &mut lines,
        "guard.forbidden.html",
        &app.post("/blog/posts").form(&post).await,
    );
    described(
        &mut lines,
        "guard.forbidden.json",
        &app.post("/blog/posts").accept_json().form(&post).await,
    );

    let mut text = lines.join("\n");
    text.push('\n');
    g.check("core.txt", &text);
    g.finish();
}
