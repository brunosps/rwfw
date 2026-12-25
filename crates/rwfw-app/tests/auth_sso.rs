//! R22a: the SSO sign-in links an identity to an account with the same email only when the
//! account cannot be someone else's, the state cookie ties a sign-in to the browser that started
//! it, and an account proved by its provider gets the mark.
//!
//! The IdP is the local one of `tests/idp`. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.

mod idp;
#[path = "common/race.rs"]
mod race;

use idp::{Claims, Idp, PROVIDER, callback, key, start, with_idp};
use mod_auth::accounts;
use mod_auth::repositories::oauth_repo::ExternalIdentity;
use mod_auth::sso::{self as rules, Outcome, Refusal};
use mod_auth::tokens::{self, Purpose};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, UserFactory};
use sea_orm::TransactionTrait;

const PASSWORD: &str = "supersecret123";
const EMAIL: &str = "sso@example.com";

async fn boot_with(idp: &Idp, builder: TestAppBuilder) -> TestApp {
    with_idp(idp, builder)
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

async fn sso() -> (Idp, TestApp) {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(&idp, TestApp::builder()).await;
    (idp, app)
}

/// A provider that does not require a confirmed email.
async fn lenient() -> (Idp, TestApp) {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(
        &idp,
        TestApp::builder().config(
            &format!("auth.oidc.providers.{PROVIDER}.require_verified_email"),
            false,
        ),
    )
    .await;
    (idp, app)
}

async fn sign_in_with_sso(app: &TestApp, idp: &Idp) -> TestResponse {
    let state = start(app, idp).await;
    callback(app, &state).await
}

fn unconfirmed() -> Claims {
    Claims {
        verified: false,
        ..Claims::default()
    }
}

async fn account(app: &TestApp) -> Option<rwfw_core::auth::CurrentUser> {
    let id = rwfw_core::auth::find_user_id_by_email_key(app.db(), EMAIL)
        .await
        .unwrap()?;
    rwfw_core::auth::find_user_by_id(app.db(), id)
        .await
        .unwrap()
}

async fn identities(app: &TestApp) -> usize {
    let row = sql!("SELECT COUNT(*) AS n FROM auth_oauth_identities")
        .one(app.db())
        .await
        .unwrap();
    row.try_get::<i64>("", "n").unwrap() as usize
}

// --- the state cookie --------------------------------------------------------------------------

#[rwfw_macros::test]
async fn the_state_cookie_ties_the_sign_in_to_its_browser() {
    let (idp, app) = sso().await;
    let response = app.get(&format!("/auth/sso/{PROVIDER}/start")).await;
    let cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap().to_string())
        .find(|value| value.starts_with("rwfw_sso_state="))
        .expect("the state cookie");
    for part in ["Path=/auth/sso", "HttpOnly", "SameSite=Lax", "Max-Age=600"] {
        assert!(cookie.contains(part), "{cookie}");
    }
    // Another browser (no cookie) cannot finish a sign-in someone else started.
    let state = start(&app, &idp).await;
    app.remove_cookie("rwfw_sso_state");
    callback(&app, &state)
        .await
        .assert_redirect("/auth/login")
        .assert_flash("error", "Expired or invalid SSO login state");
    assert!(app.cookie("rwfw_session").is_none());
    assert!(account(&app).await.is_none());
    // The browser that started it does, and the cookie goes.
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    assert!(app.cookie("rwfw_sso_state").is_none());
}

// --- no account with the email -----------------------------------------------------------------

#[rwfw_macros::test]
async fn a_new_account_from_a_confirmed_email_has_the_mark() {
    let (idp, app) = sso().await;
    idp.signs_in(Claims {
        email: "SSO@Example.COM".into(),
        ..Claims::default()
    });
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    let user = account(&app).await.expect("an account");
    assert!(user.email_verified);
    // The domain in the canonical form.
    assert_eq!(user.email, "SSO@example.com");
}

#[rwfw_macros::test]
async fn an_unconfirmed_email_makes_an_account_without_the_mark_or_none() {
    let (idp, app) = lenient().await;
    idp.signs_in(unconfirmed());
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    assert!(!account(&app).await.unwrap().email_verified);

    let (idp, strict) = sso().await;
    idp.signs_in(unconfirmed());
    sign_in_with_sso(&strict, &idp)
        .await
        .assert_redirect("/auth/login")
        .assert_flash("error", "SSO user is not allowed");
    assert!(account(&strict).await.is_none());
}

#[rwfw_macros::test]
async fn an_address_an_undo_reserves_makes_no_account() {
    let (idp, app) = sso().await;
    let other = UserFactory::new()
        .email("other@example.com")
        .create(&app)
        .await;
    tokens::issue(
        app.db(),
        Purpose::EmailRevert,
        Some(other.id),
        EMAIL,
        None,
        86_400,
    )
    .await
    .unwrap();
    sign_in_with_sso(&app, &idp)
        .await
        .assert_redirect("/auth/login")
        .assert_flash(
            "error",
            "An account already uses this email. Sign in with your usual method.",
        );
    assert!(account(&app).await.is_none());
}

// --- an account with the email -----------------------------------------------------------------

#[rwfw_macros::test]
async fn an_account_with_the_mark_gets_the_identity() {
    let (idp, app) = sso().await;
    let user = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .create(&app)
        .await;
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    assert_eq!(identities(&app).await, 1);
    assert_eq!(account(&app).await.unwrap().id, user.id);
}

#[rwfw_macros::test]
async fn an_account_without_a_password_gets_the_identity_and_the_mark() {
    let (idp, app) = sso().await;
    let user_id = mod_auth::accounts::create_without_password(app.db(), "Ana", EMAIL)
        .await
        .unwrap();
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    let user = account(&app).await.unwrap();
    assert_eq!(user.id, user_id);
    assert!(user.email_verified);
}

#[rwfw_macros::test]
async fn an_account_with_a_password_and_no_mark_signs_in_with_it_first() {
    let (idp, app) = sso().await;
    let user = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    let login = format!("/auth/login?return_to=%2Fauth%2Fsso%2F{PROVIDER}%2Fstart");
    let refused = sign_in_with_sso(&app, &idp).await;
    let location = refused.header("location").unwrap().to_string();
    assert!(
        location == login
            || location == format!("/auth/login?return_to=/auth/sso/{PROVIDER}/start"),
        "{location}"
    );
    refused.assert_flash(
        "error",
        "An account already uses this email. Sign in with its password, then use Rotating IdP \
         again.",
    );
    assert_eq!(identities(&app).await, 0);
    assert!(app.cookie("rwfw_session").is_none());
    app.get(&location).await.assert_select(&format!(
        r#"input[name="return_to"][value="/auth/sso/{PROVIDER}/start"]"#
    ));

    // Signed in with the password, the same browser links the provider, and the account gets
    // the mark: whoever is there has the password and the provider.
    let elsewhere = rwfw_core::auth::create_session(app.db(), user.id, 3600, None, None)
        .await
        .unwrap();
    app.post("/auth/login")
        .from("/auth/login")
        .form(&[
            ("email", EMAIL),
            ("password", PASSWORD),
            ("return_to", &format!("/auth/sso/{PROVIDER}/start")),
        ])
        .await
        .assert_redirect(&format!("/auth/sso/{PROVIDER}/start"));
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    assert_eq!(identities(&app).await, 1);
    assert!(account(&app).await.unwrap().email_verified);
    // The other sessions went with the mark.
    assert!(
        rwfw_core::auth::find_current_user(app.db(), &elsewhere)
            .await
            .unwrap()
            .is_none()
    );
}

#[rwfw_macros::test]
async fn without_the_password_sign_in_an_administrator_resolves_it() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(
        &idp,
        TestApp::builder().config("auth.password_login", false),
    )
    .await;
    UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    sign_in_with_sso(&app, &idp)
        .await
        .assert_redirect("/auth/login")
        .assert_flash(
            "error",
            "An account already uses this email. Ask an administrator.",
        );
}

#[rwfw_macros::test]
async fn an_unconfirmed_email_links_only_in_a_browser_signed_in_to_the_account() {
    let (idp, app) = lenient().await;
    idp.signs_in(unconfirmed());
    let user = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .create(&app)
        .await;
    sign_in_with_sso(&app, &idp)
        .await
        .assert_redirect("/auth/login")
        .assert_flash(
            "error",
            "An account already uses this email. Sign in with your usual method.",
        );
    assert_eq!(identities(&app).await, 0);
    app.sign_in(user.id).await;
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    assert_eq!(identities(&app).await, 1);
}

fn external(email_verified: bool) -> ExternalIdentity {
    ExternalIdentity {
        provider: PROVIDER.into(),
        issuer: "https://idp.example.com".into(),
        subject: "another".into(),
        email: EMAIL.into(),
        email_verified,
        name: "Ana".into(),
        claims: serde_json::json!({}),
    }
}

/// A link or a reset may sign the browser out while the provider answers: the session of the
/// callback counts as the database has it then.
#[rwfw_macros::test]
async fn a_session_that_ended_meanwhile_links_no_unconfirmed_identity() {
    let (_idp, app) = lenient().await;
    let user = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .create(&app)
        .await;
    let identity = external(false);
    let session = rwfw_core::auth::create_session(app.db(), user.id, 3600, None, None)
        .await
        .unwrap();
    rwfw_core::auth::revoke_sessions(app.db(), user.id, None)
        .await
        .unwrap();
    let outcome = rules::resolve(app.state(), &identity, false, Some(&session))
        .await
        .unwrap();
    assert!(
        matches!(outcome, Outcome::Refused(Refusal::UsualMethod)),
        "{outcome:?}"
    );
    assert_eq!(identities(&app).await, 0);

    let session = rwfw_core::auth::create_session(app.db(), user.id, 3600, None, None)
        .await
        .unwrap();
    let outcome = rules::resolve(app.state(), &identity, false, Some(&session))
        .await
        .unwrap();
    assert!(matches!(outcome, Outcome::SignIn(id) if id == user.id));
}

#[rwfw_macros::test]
async fn on_postgres_a_session_that_ends_while_the_account_is_locked_links_nothing() {
    let (_idp, app) = lenient().await;
    if !race::postgres(&app) {
        return;
    }
    let user = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .create(&app)
        .await;
    let session = rwfw_core::auth::create_session(app.db(), user.id, 3600, None, None)
        .await
        .unwrap();
    let txn = app.state().db.begin().await.unwrap();
    accounts::lock(&txn, user.id).await.unwrap();
    rwfw_core::auth::revoke_sessions(&txn, user.id, None)
        .await
        .unwrap();
    let ending = async {
        race::someone_waits(&app).await;
        txn.commit().await.unwrap();
    };
    let identity = external(false);
    let callback = rules::resolve(app.state(), &identity, false, Some(&session));
    let (outcome, ()) = tokio::join!(callback, ending);
    let outcome = outcome.unwrap();
    assert!(
        matches!(outcome, Outcome::Refused(Refusal::UsualMethod)),
        "{outcome:?}"
    );
    assert_eq!(identities(&app).await, 0);
}

/// Whoever has the old address does not enter the account that is leaving it.
#[rwfw_macros::test]
async fn on_postgres_an_account_that_is_changing_its_email_is_not_linked_by_the_old_one() {
    let (_idp, app) = sso().await;
    if !race::postgres(&app) {
        return;
    }
    let user = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .create(&app)
        .await;
    let txn = app.state().db.begin().await.unwrap();
    accounts::lock(&txn, user.id).await.unwrap();
    accounts::set_email(&txn, user.id, "new@example.com")
        .await
        .unwrap();
    let changing = async {
        race::someone_waits(&app).await;
        txn.commit().await.unwrap();
    };
    let identity = external(true);
    let callback = rules::resolve(app.state(), &identity, true, None);
    let (outcome, ()) = tokio::join!(callback, changing);
    let outcome = outcome.unwrap();
    assert!(
        matches!(outcome, Outcome::Refused(Refusal::UsualMethod)),
        "{outcome:?}"
    );
    assert_eq!(identities(&app).await, 0);
}

#[rwfw_macros::test]
async fn the_mark_takes_out_an_unconfirmed_identity_of_the_same_provider() {
    let (idp, app) = lenient().await;
    let planted = || Claims {
        subject: "planted".into(),
        ..unconfirmed()
    };
    idp.signs_in(planted());
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    app.sign_out().await;

    idp.signs_in(Claims::default());
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    assert!(account(&app).await.unwrap().email_verified);
    assert_eq!(identities(&app).await, 1);
    app.sign_out().await;

    idp.signs_in(planted());
    sign_in_with_sso(&app, &idp)
        .await
        .assert_redirect("/auth/login")
        .assert_flash(
            "error",
            "An account already uses this email. Sign in with your usual method.",
        );
}

#[rwfw_macros::test]
async fn the_mark_takes_out_the_identities_that_did_not_confirm_the_email() {
    let (idp, app) = sso().await;
    let user = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    let id = user.id;
    let planted = uuid::Uuid::new_v4();
    let no = false;
    sql!(
        "INSERT INTO auth_oauth_identities (id, user_id, provider, issuer, subject, email, \
         email_verified) VALUES ({planted}, {id}, 'other', 'https://other.example.com', \
         'planted', 'sso@example.com', {no})"
    )
    .execute(app.db())
    .await
    .unwrap();
    app.sign_in(user.id).await;
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    let providers = mod_auth::accounts::identities(app.db(), user.id)
        .await
        .unwrap()
        .into_iter()
        .map(|identity| identity.provider)
        .collect::<Vec<_>>();
    assert_eq!(providers, [PROVIDER]);
}

#[rwfw_macros::test]
async fn a_known_identity_marks_an_sso_only_account_of_its_email() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(
        &idp,
        TestApp::builder().config("auth.email_confirmation", "required"),
    )
    .await;
    // An SSO-only account from before the mark existed.
    let user_id = mod_auth::accounts::create_without_password(app.db(), "Ana", EMAIL)
        .await
        .unwrap();
    let identity = uuid::Uuid::new_v4();
    let yes = true;
    sql!(
        "INSERT INTO auth_oauth_identities (id, user_id, provider, issuer, subject, email, \
         email_verified) VALUES ({identity}, {user_id}, 'rotating', 'https://rotating.example.com', \
         'sso-user-1', 'sso@example.com', {yes})"
    )
    .execute(app.db())
    .await
    .unwrap();
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    assert!(account(&app).await.unwrap().email_verified);
    // In `required`, it is not stuck on the pending page.
    app.get("/blog/posts/create").await.assert_ok();
}

#[rwfw_macros::test]
async fn two_accounts_in_the_key_make_no_link() {
    let (idp, app) = sso().await;
    UserFactory::new().email(EMAIL).create(&app).await;
    // A duplicate from before the canonical form.
    let id = uuid::Uuid::new_v4();
    let now = rwfw_core::sql::Sql::now();
    sql!(
        "INSERT INTO auth_users (id, name, email, email_verified_at, created_at, updated_at) \
         VALUES ({id}, 'Old', 'SSO@example.com', {now}, {now}, {now})"
    )
    .execute(app.db())
    .await
    .unwrap();
    sign_in_with_sso(&app, &idp)
        .await
        .assert_redirect("/auth/login")
        .assert_flash(
            "error",
            "An account already uses this email. Sign in with your usual method.",
        );
    assert_eq!(identities(&app).await, 0);
}

#[rwfw_macros::test]
async fn in_required_a_pending_user_signed_in_links_the_provider() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(
        &idp,
        TestApp::builder().config("auth.email_confirmation", "required"),
    )
    .await;
    UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    app.post("/auth/login")
        .from("/auth/login")
        .form(&[("email", EMAIL), ("password", PASSWORD)])
        .await
        .assert_redirect("/home");
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/email/pending");
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    assert_eq!(identities(&app).await, 1);
    assert!(account(&app).await.unwrap().email_verified);
    app.get("/blog/posts/create").await.assert_ok();
}

/// `<app> __rwfw <args>`, on the app's clock.
async fn command(app: &TestApp, args: &[&str]) -> anyhow::Result<()> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let config = app.config().clone();
    app.clock()
        .scope(rwfw_core::command::run_with(
            &args,
            &config,
            rwfw_app::run_migrations,
            rwfw_app::registered_modules,
            &mut Vec::new(),
        ))
        .await
}

#[rwfw_macros::test]
async fn in_an_sso_only_app_confirm_email_lets_a_stuck_account_in() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(
        &idp,
        TestApp::builder()
            .config("auth.password_login", false)
            .config("auth.email_confirmation", "required")
            .config(
                &format!("auth.oidc.providers.{PROVIDER}.require_verified_email"),
                false,
            ),
    )
    .await;
    idp.signs_in(unconfirmed());
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/email/pending");
    command(&app, &["auth:confirm-email", EMAIL]).await.unwrap();
    // Its sessions went; the provider signs it in again, now confirmed.
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/login");
    sign_in_with_sso(&app, &idp).await.assert_redirect("/home");
    app.get("/blog/posts/create").await.assert_ok();
}
