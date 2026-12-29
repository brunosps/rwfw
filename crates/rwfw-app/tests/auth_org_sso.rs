//! R36: each organization of the app signs its people in by its own provider, which speaks only
//! for the domains confirmed for it.
//!
//! The IdPs are the local ones of `tests/idp`, one for each company. SQLite by default; Postgres
//! with `RWFW_TEST_DATABASE_URL`.

#[path = "common/race.rs"]
mod race;

mod idp;

use std::sync::Arc;

use idp::{Claims, Idp, at_the_idp, key};
use mod_auth::accounts;
use mod_auth::org_sso::{self, Connection, OnSignIn, OrgConnection, OrgSignIn, OrgSsoError};
use mod_auth::tokens::{self, Purpose};
use rwfw_core::auth::{CurrentUser, SESSION_COOKIE};
use rwfw_core::error::AppError;
use rwfw_core::sql::{get_bool, sql};
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, UserFactory};
use sea_orm::{ConnectionTrait, TransactionTrait};
use uuid::Uuid;

const EMAIL: &str = "ana@acme.com";
const PASSWORD: &str = "supersecret123";
/// The client id the tokens of `tests/idp` are for.
const CLIENT: &str = env!("CARGO_PKG_NAME");
/// The cookie that ties a sign-in under way to its browser.
const STATE: &str = "rwfw_sso_state";
const SECRET: &str = "the-secret-of-the-client";
const WHO: &str = "marina@example.test";
const TOLD: &str = "An account already uses this email.";

/// The function of the app: it keeps who came, and the names of two organizations say what it does.
async fn arrived(person: OrgSignIn<'_>) -> Result<bool, AppError> {
    let (org, user, created) = (person.org, person.user_id, person.created);
    let (email, name) = (person.email, person.name);
    let groups = person.claims["groups"].to_string();
    sql!(
        "INSERT INTO test_arrivals (org, user_id, email, name, person_groups, created) \
         VALUES ({org}, {user}, {email}, {name}, {groups}, {created})"
    )
    .execute(person.tx)
    .await?;
    match org {
        "refuses" => Ok(false),
        "breaks" => Err(AppError::Internal(std::io::Error::other("broken").into())),
        _ => Ok(true),
    }
}

fn builder() -> TestAppBuilder {
    TestApp::builder()
        .config("auth.org_sso", true)
        .config("auth.oidc.redirect_base_url", "http://localhost:3000")
        .config("auth.password_reset", true)
        .config("auth.login_link", true)
        .config("auth.second_factor.enabled", true)
        .provide(OnSignIn::new(arrived))
}

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    let app = builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await;
    app.db()
        .execute_unprepared(
            "CREATE TABLE test_arrivals (org TEXT, user_id UUID, email TEXT, name TEXT, \
             person_groups TEXT, created BOOLEAN)",
        )
        .await
        .unwrap();
    app
}

async fn on() -> TestApp {
    boot_with(builder()).await
}

fn at(idp: &Idp) -> Connection {
    Connection::new("Acme", idp.base_url.as_str(), CLIENT, SECRET)
}

async fn confirm(app: &TestApp, org: &str, domain: &str, idp: &Idp) -> Result<(), OrgSsoError> {
    let txn = app.db().begin().await.unwrap();
    org_sso::confirm_domain(&txn, org, domain, &idp.base_url, WHO).await?;
    txn.commit().await.unwrap();
    Ok(())
}

/// `org` with its provider and `domain` confirmed.
async fn company(app: &TestApp, org: &str, domain: &str) -> (Idp, OrgConnection) {
    let idp = Idp::spawn(key(org)).await;
    let connection = org_sso::connect(app.state(), org, at(&idp)).await.unwrap();
    confirm(app, org, domain, &idp).await.unwrap();
    idp.signs_in(who(&format!("{org}-1"), &format!("ana@{domain}")));
    (idp, connection)
}

/// An app where the Acme has its provider, for `acme.com`.
async fn acme() -> (Idp, TestApp) {
    let app = on().await;
    let (idp, _) = company(&app, "acme", "acme.com").await;
    (idp, app)
}

fn who(subject: &str, email: &str) -> Claims {
    Claims {
        subject: subject.into(),
        email: email.into(),
        ..Claims::default()
    }
}

async fn ask(app: &TestApp, email: &str) -> TestResponse {
    app.post("/auth/sso")
        .from("/auth/sso")
        .form(&[("email", email)])
        .await
}

/// Where the provider sends the browser back to, with the `code` it gave.
async fn begin(app: &TestApp, idp: &Idp, email: &str) -> String {
    let started = ask(app, email).await.assert_status(303);
    let param = at_the_idp(idp, started.header("location").unwrap());
    let back = param("redirect_uri").unwrap();
    let back = back
        .strip_prefix("http://localhost:3000")
        .expect("the app's address");
    format!("{back}?code=the-code&state={}", param("state").unwrap())
}

async fn sign_in(app: &TestApp, idp: &Idp, email: &str) -> TestResponse {
    let back = begin(app, idp, email).await;
    app.get(&back).await
}

async fn account(app: &TestApp, email: &str) -> Option<CurrentUser> {
    let id = rwfw_core::auth::find_user_id_by_email_key(app.db(), email)
        .await
        .unwrap()?;
    rwfw_core::auth::find_user_by_id(app.db(), id)
        .await
        .unwrap()
}

/// Nothing of a sign-in was kept.
async fn nothing_kept(app: &TestApp, response: TestResponse) {
    let response = response.assert_redirect("/auth/login");
    assert!(app.cookie(SESSION_COOKIE).is_none(), "{response:?}");
    for table in ["auth_oauth_identities", "auth_sessions", "test_arrivals"] {
        app.assert_database_count(table, 0).await;
    }
}

fn denied(response: TestResponse) -> TestResponse {
    response.assert_flash(
        "error",
        "The sign-in of Acme answered with an account that is not the company's. Use your work \
         account, or ask whoever runs the sign-in there.",
    )
}

// --- each company by its own provider ----------------------------------------------------------

#[rwfw_macros::test]
async fn two_companies_sign_in_each_by_its_provider() {
    let app = on().await;
    let (acme, a) = company(&app, "acme", "acme.com").await;
    let (beta, b) = company(&app, "beta", "beta.com").await;
    assert_ne!(a.id, b.id);
    let groups = serde_json::json!({ "groups": ["design", "legal"] });
    acme.signs_in(Claims {
        name: Some("Ana Souza".into()),
        extra: groups.as_object().unwrap().clone(),
        ..who("1", EMAIL)
    });

    let started = ask(&app, "ANA@Acme.com").await.assert_status(303);
    let param = at_the_idp(&acme, started.header("location").unwrap());
    // Nobody types the email again.
    assert_eq!(param("login_hint").as_deref(), Some("ANA@Acme.com"));
    assert_eq!(param("client_id").as_deref(), Some(CLIENT));
    assert_eq!(param("redirect_uri").as_deref(), Some(&*a.callback_url));

    sign_in(&app, &acme, EMAIL)
        .await
        .assert_redirect("/home")
        .assert_flash("success", "Signed in with SSO");
    let ana = account(&app, EMAIL).await.expect("an account");
    assert!(ana.email_verified);
    assert_eq!(ana.name, "Ana Souza");
    // The first account of the app, and still not its administrator: the Acme is a customer.
    assert!(!ana.roles.iter().any(|role| role == "admin"), "{ana:?}");
    // The app heard of her, with every field of the id_token.
    let row = sql!("SELECT org, user_id, email, name, person_groups, created FROM test_arrivals")
        .one(app.db())
        .await
        .unwrap();
    let text = |column: &str| row.try_get::<String>("", column).unwrap();
    assert_eq!(row.try_get::<Uuid>("", "user_id").unwrap(), ana.id);
    assert_eq!(
        (text("org").as_str(), text("email").as_str()),
        ("acme", EMAIL)
    );
    assert_eq!(text("person_groups"), r#"["design","legal"]"#);
    assert!(get_bool(&row, "created").unwrap());
    // The secret went to the Acme's provider, and to no text of the app.
    let (authorization, body) = acme.published.lock().unwrap().exchanged.clone().unwrap();
    assert!(authorization.starts_with("Basic "), "{authorization}");
    assert!(body.contains("code_verifier="), "{body}");
    let row = sql!("SELECT client_secret FROM auth_org_connections WHERE org = 'acme'")
        .one(app.db())
        .await
        .unwrap();
    let kept: String = row.try_get("", "client_secret").unwrap();
    assert!(!kept.contains(SECRET), "{kept}");

    // The session is of the connection, without the token of a logout there.
    let session =
        serde_json::json!({ "oidc_provider": a.id.to_string(), "auth_method": "org_sso" });
    app.assert_database_has("auth_sessions", session).await;
    app.post("/auth/logout")
        .await
        .assert_redirect("/auth/login");

    // The same person again: the account of before.
    sign_in(&app, &acme, EMAIL).await.assert_redirect("/home");
    assert_eq!(account(&app, EMAIL).await.unwrap().id, ana.id);
    app.assert_database_count("auth_oauth_identities", 1).await;
    app.sign_out().await;

    sign_in(&app, &beta, "ana@beta.com")
        .await
        .assert_redirect("/home");
    assert_ne!(account(&app, "ana@beta.com").await.unwrap().id, ana.id);
}

#[rwfw_macros::test]
async fn the_page_starts_only_by_its_form() {
    let (idp, app) = acme().await;
    app.get("/auth/login")
        .await
        .assert_select(r#"a[href="/auth/sso"]"#);
    app.get("/auth/sso?return_to=/blog/posts/create")
        .await
        .assert_ok()
        .assert_select(r#"form[action="/auth/sso"][data-turbo="false"]"#)
        .assert_select(r#"input[name="return_to"][value="/blog/posts/create"]"#);
    // Another site's address is not kept.
    app.get("/auth/sso?return_to=https://evil.example")
        .await
        .assert_dont_see("evil.example");
    // By a link, nothing starts: another site would sign the reader in to an account of its own.
    let connection = org_sso::find(app.state(), "acme").await.unwrap().unwrap();
    app.get(&format!("/auth/sso/{}/start", connection.id))
        .await
        .assert_redirect("/auth/login")
        .assert_flash("error", "Unknown SSO provider");
    app.assert_database_count("auth_oauth_login_states", 0)
        .await;
    // A form without the token of the page does not either.
    app.post("/auth/sso")
        .without_csrf()
        .form(&[("email", EMAIL)])
        .await
        .assert_forbidden();

    let started = app
        .post("/auth/sso")
        .from("/auth/sso")
        .form(&[("email", EMAIL), ("return_to", "/blog/posts/create")])
        .await;
    let param = at_the_idp(&idp, started.header("location").unwrap());
    let id = connection.id;
    let state = param("state").unwrap();
    app.get(&format!("/auth/sso/{id}/callback?code=c&state={state}"))
        .await
        .assert_redirect("/blog/posts/create");
    // Whoever is signed in finds their email there.
    app.get("/auth/sso")
        .await
        .assert_select(&format!(r#"input[name="email"][value="{EMAIL}"]"#));
}

#[rwfw_macros::test]
async fn an_email_of_no_company_says_so() {
    let (_idp, app) = acme().await;
    for email in ["ana@other.com", "ana@branch.acme.com", "ana@gmail.com"] {
        ask(&app, email).await.assert_redirect("/auth/sso");
        app.get("/auth/sso")
            .await
            .assert_see_text("No company with this email uses this sign-in");
    }
    app.assert_database_count("auth_oauth_login_states", 0)
        .await;
}

// --- the central rule: a provider speaks only for its domains -----------------------------------

#[rwfw_macros::test]
async fn a_provider_opens_no_account_outside_its_domains() {
    let app = on().await;
    let (acme, _) = company(&app, "acme", "acme.com").await;
    company(&app, "beta", "beta.com").await;
    let boss = UserFactory::new().email("boss@beta.com").create(&app).await;
    let refused = [
        who("1", "boss@beta.com"),
        who("2", "boss@branch.acme.com"),
        who("3", "boss@acme.com.evil.com"),
        who("4", "boss@notacme.com"),
        who("5", "\"boss@beta.com\"@evil.com"),
        who("6", "boss@beta.com,ana@acme.com"),
        who("7", ""),
        Claims {
            verified: false,
            ..who("8", EMAIL)
        },
    ];
    for claims in refused {
        let email = claims.email.clone();
        acme.signs_in(claims);
        let response = denied(sign_in(&app, &acme, EMAIL).await);
        nothing_kept(&app, response).await;
        app.assert_database_count("auth_users", 1).await;
        assert!(account(&app, &email).await.is_none_or(|a| a.id == boss.id));
    }
    // A provider that does not say whether it confirmed the email, as Microsoft Entra: the domain
    // was confirmed for it.
    acme.signs_in(Claims {
        silent: true,
        ..who("9", EMAIL)
    });
    sign_in(&app, &acme, EMAIL).await.assert_redirect("/home");
}

#[rwfw_macros::test]
async fn a_domain_is_confirmed_for_one_issuer_of_one_company() {
    let app = on().await;
    let (acme, connection) = company(&app, "acme", "acme.com").await;
    let (beta, _) = company(&app, "beta", "beta.com").await;
    let refused = confirm(&app, "beta", "ACME.com", &beta).await.unwrap_err();
    assert!(matches!(refused, OrgSsoError::DomainTaken), "{refused}");
    // Again for the same one: it is there.
    confirm(&app, "acme", "acme.com", &acme).await.unwrap();
    // Whoever confirms looked at another issuer.
    let refused = confirm(&app, "acme", "acme.org", &beta).await.unwrap_err();
    assert!(matches!(refused, OrgSsoError::OtherIssuer), "{refused}");
    let refused = confirm(&app, "nobody", "acme.org", &acme)
        .await
        .unwrap_err();
    assert!(matches!(refused, OrgSsoError::NotConnected), "{refused}");
    for (domain, public) in [("gmail.com", true), ("acme", false), ("*.acme.com", false)] {
        let refused = confirm(&app, "acme", domain, &acme).await.unwrap_err();
        match public {
            true => assert!(matches!(refused, OrgSsoError::PublicDomain), "{refused}"),
            false => assert!(matches!(refused, OrgSsoError::Domain), "{refused}"),
        }
    }

    // Connecting again changes the name, the client and the secret, and keeps the domains.
    let again = Connection::new("Acme Inc", acme.base_url.as_str(), CLIENT, "another");
    let again = org_sso::connect(app.state(), "acme", again).await.unwrap();
    assert_eq!((again.id, again.name.as_str()), (connection.id, "Acme Inc"));
    assert_eq!(again.domains.len(), 1);
    assert_eq!(again.domains[0].confirmed_by, WHO);

    // Another issuer does not get the domains of the one before.
    let other = Idp::spawn(key("other")).await;
    let refused = org_sso::connect(app.state(), "acme", at(&other)).await;
    assert!(matches!(refused, Err(OrgSsoError::OtherIssuer)));
    disconnect(&app, "acme").await;
    let new = org_sso::connect(app.state(), "acme", at(&other))
        .await
        .unwrap();
    assert_ne!(new.id, connection.id);
    assert!(new.domains.is_empty());
    ask(&app, EMAIL).await.assert_redirect("/auth/sso");
}

async fn disconnect(app: &TestApp, org: &str) {
    let txn = app.db().begin().await.unwrap();
    assert!(org_sso::disconnect(app.state(), &txn, org).await.unwrap());
    txn.commit().await.unwrap();
}

async fn remove_domain(app: &TestApp, org: &str, domain: &str) {
    let txn = app.db().begin().await.unwrap();
    let removed = org_sso::remove_domain(app.state(), &txn, org, domain).await;
    assert!(removed.unwrap());
    txn.commit().await.unwrap();
}

// --- the account it opens ----------------------------------------------------------------------

#[rwfw_macros::test]
async fn an_account_there_gets_the_company_as_a_way_in() {
    let (idp, app) = acme().await;
    // With the mark.
    let ana = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .create(&app)
        .await;
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    assert_eq!(account(&app, EMAIL).await.unwrap().id, ana.id);
    app.sign_out().await;
    // Without a password nor the mark: it gets the mark.
    let bia = accounts::create_without_password(app.db(), "Bia", "bia@acme.com")
        .await
        .unwrap();
    idp.signs_in(who("bia", "bia@acme.com"));
    sign_in(&app, &idp, "bia@acme.com")
        .await
        .assert_redirect("/home");
    let found = account(&app, "bia@acme.com").await.unwrap();
    assert!(found.id == bia && found.email_verified);
}

#[rwfw_macros::test]
async fn a_password_without_the_mark_comes_first() {
    let (idp, app) = acme().await;
    UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    let refused = sign_in(&app, &idp, EMAIL).await;
    let location = refused.header("location").unwrap().to_string();
    refused.assert_flash(
        "error",
        &format!("{TOLD} Sign in with its password, then use Acme again."),
    );
    app.assert_database_count("auth_oauth_identities", 0).await;
    app.get(&location)
        .await
        .assert_select(r#"input[name="return_to"][value="/auth/sso"]"#);
    app.post("/auth/login")
        .from("/auth/login")
        .form(&[
            ("email", EMAIL),
            ("password", PASSWORD),
            ("return_to", "/auth/sso"),
        ])
        .await
        .assert_redirect("/auth/sso");
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    assert!(account(&app, EMAIL).await.unwrap().email_verified);
}

#[rwfw_macros::test]
async fn a_second_factor_waits_for_its_code() {
    let (idp, app) = acme().await;
    let ana = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .create(&app)
        .await;
    app.second_factor(ana.id).await;
    let refused = sign_in(&app, &idp, EMAIL).await;
    assert!(
        refused
            .header("location")
            .unwrap()
            .starts_with("/auth/login?return_to="),
        "{refused:?}"
    );
    app.assert_database_count("auth_oauth_identities", 0).await;
    app.assert_database_count("test_arrivals", 0).await;
    // From a session that gave it, the company is linked; and from then on it is a first step.
    app.sign_in(ana.id).await;
    sign_in(&app, &idp, EMAIL).await.assert_status(303);
    app.assert_database_count("auth_oauth_identities", 1).await;
    app.sign_out().await;
    sign_in(&app, &idp, EMAIL).await.assert_status(303);
    let asked = app.get("/home").await;
    let to = asked.header("location").unwrap_or_default();
    assert!(to.starts_with("/auth/second-factor"), "{asked:?}");
}

/// Without the password sign-in, whoever has a password nobody proved asks an administrator; and
/// an email two accounts use opens neither.
#[rwfw_macros::test]
async fn what_the_company_cannot_resolve_it_says() {
    let app = boot_with(builder().config("auth.password_login", false)).await;
    let (idp, _) = company(&app, "acme", "acme.com").await;
    UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .unverified()
        .create(&app)
        .await;
    let told = format!("{TOLD} Ask an administrator.");
    let refused = sign_in(&app, &idp, EMAIL).await;
    nothing_kept(&app, refused.assert_flash("error", &told)).await;

    let id = Uuid::new_v4();
    let now = rwfw_core::sql::Sql::now();
    // A duplicate from before the canonical form.
    sql!(
        "INSERT INTO auth_users (id, name, email, email_verified_at, created_at, updated_at) \
         VALUES ({id}, 'Old', 'ANA@acme.com', {now}, {now}, {now})"
    )
    .execute(app.db())
    .await
    .unwrap();
    let told = format!("{TOLD} Sign in with your usual method.");
    let refused = sign_in(&app, &idp, EMAIL).await;
    nothing_kept(&app, refused.assert_flash("error", &told)).await;
}

#[rwfw_macros::test]
async fn an_address_an_undo_reserves_makes_no_account() {
    let (idp, app) = acme().await;
    let other = UserFactory::new().email("ana@new.com").create(&app).await;
    let undo = Purpose::EmailRevert;
    tokens::issue(app.db(), undo, Some(other.id), EMAIL, None, 86_400)
        .await
        .unwrap();
    let refused = sign_in(&app, &idp, EMAIL).await;
    let told = format!("{TOLD} Sign in with your usual method.");
    nothing_kept(&app, refused.assert_flash("error", &told)).await;
}

/// Ana left the Acme and took her account to a personal address: its provider still knows her
/// `subject`, and does not open the account any more.
#[rwfw_macros::test]
async fn an_account_that_left_the_domain_is_not_the_companys() {
    let (idp, app) = acme().await;
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    let ana = account(&app, EMAIL).await.unwrap().id;
    app.sign_out().await;
    let txn = app.db().begin().await.unwrap();
    accounts::set_email(&txn, ana, "ana@personal.com")
        .await
        .unwrap();
    txn.commit().await.unwrap();

    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    // Another account, for whoever has the address at the company now.
    assert_ne!(account(&app, EMAIL).await.unwrap().id, ana);
    let left = accounts::identities(app.db(), ana).await.unwrap();
    assert!(left.is_empty());
}

/// The same Ana, and nobody at the Acme signs in with her `subject` again: she is not told to go
/// in by a company that does not open her account any more.
#[rwfw_macros::test]
async fn an_account_that_left_the_domain_gets_a_password_by_mail() {
    let (idp, app) = acme().await;
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    let ana = account(&app, EMAIL).await.unwrap().id;
    app.sign_out().await;
    let personal = "ana@personal.com";
    let txn = app.db().begin().await.unwrap();
    accounts::set_email(&txn, ana, personal).await.unwrap();
    txn.commit().await.unwrap();
    for (form, link) in [
        ("/auth/password/forgot", "/auth/password/reset/"),
        ("/auth/link", "/auth/link/"),
    ] {
        app.post(form)
            .from(form)
            .form(&[("email", personal)])
            .await
            .assert_status(303);
        app.jobs().drain().await.assert_all_completed();
        let mail = app.mail().last_to(personal);
        assert!(mail.link_containing(link).is_some(), "{form}");
    }
    command(&app, &["auth:send-reset", personal]).await.unwrap();
}

#[rwfw_macros::test]
async fn a_blocked_account_that_came_before_only_sees_the_block() {
    let (idp, app) = acme().await;
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    let ana = account(&app, EMAIL).await.unwrap().id;
    app.sign_out().await;
    let txn = app.db().begin().await.unwrap();
    accounts::block(app.state(), &txn, ana, accounts::Block::by(WHO, "why"))
        .await
        .unwrap();
    txn.commit().await.unwrap();
    sign_in(&app, &idp, EMAIL).await;
    app.get("/home")
        .await
        .assert_redirect("/auth/blocked?return_to=%2Fhome");
    // The app heard of her once, before the block.
    app.assert_database_count("test_arrivals", 1).await;
}

#[rwfw_macros::test]
async fn a_blocked_account_gets_nothing_new() {
    let (idp, app) = acme().await;
    let ana = UserFactory::new().email(EMAIL).create(&app).await;
    let txn = app.db().begin().await.unwrap();
    accounts::block(app.state(), &txn, ana.id, accounts::Block::by(WHO, "why"))
        .await
        .unwrap();
    txn.commit().await.unwrap();
    sign_in(&app, &idp, EMAIL).await;
    app.get("/home")
        .await
        .assert_redirect("/auth/blocked?return_to=%2Fhome");
    app.assert_database_count("auth_oauth_identities", 0).await;
    app.assert_database_count("test_arrivals", 0).await;
}

/// A refusal or an error of the app's function keeps nothing: not the account, nor what the
/// function itself wrote.
#[rwfw_macros::test]
async fn what_the_app_refuses_leaves_nothing() {
    let app = on().await;
    for (org, told) in [
        (
            "refuses",
            "Your company's account has no access to this app. Ask whoever manages the access at \
             your company.",
        ),
        ("breaks", "SSO login failed"),
    ] {
        let domain = format!("{org}.com");
        let (idp, _) = company(&app, org, &domain).await;
        let refused = sign_in(&app, &idp, &format!("ana@{domain}")).await;
        nothing_kept(&app, refused.assert_flash("error", told)).await;
        app.assert_database_count("auth_users", 0).await;
    }
}

// --- between companies ---------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_sign_in_of_one_company_does_not_end_at_another() {
    let app = on().await;
    let (acme, a) = company(&app, "acme", "acme.com").await;
    let (beta, b) = company(&app, "beta", "beta.com").await;
    acme.published.lock().unwrap().code = Some("of-the-acme".into());
    beta.published.lock().unwrap().code = Some("of-the-beta".into());
    let state = |back: &str| back.rsplit_once("state=").unwrap().1.to_string();

    // The `state` of one at the callback of the other.
    let back = begin(&app, &acme, EMAIL).await;
    let (id, of_acme) = (b.id, state(&back));
    let refused = app
        .get(&format!(
            "/auth/sso/{id}/callback?code=of-the-beta&state={of_acme}"
        ))
        .await;
    nothing_kept(&app, refused).await;
    assert!(beta.published.lock().unwrap().exchanged.is_none());

    // The code of one with the `state` of the other: her provider does not know it.
    let back = begin(&app, &acme, EMAIL).await;
    let (id, of_acme) = (a.id, state(&back));
    let refused = app
        .get(&format!(
            "/auth/sso/{id}/callback?code=of-the-beta&state={of_acme}"
        ))
        .await;
    nothing_kept(&app, refused.assert_flash("error", "SSO login failed")).await;

    // The same `subject` in the two is two people.
    acme.signs_in(who("1", EMAIL));
    beta.signs_in(who("1", "ana@beta.com"));
    acme.published.lock().unwrap().code = None;
    beta.published.lock().unwrap().code = None;
    sign_in(&app, &acme, EMAIL).await.assert_redirect("/home");
    app.sign_out().await;
    sign_in(&app, &beta, "ana@beta.com")
        .await
        .assert_redirect("/home");
    app.assert_database_count("auth_users", 2).await;

    // The Acme's disconnection leaves the Beta's people.
    disconnect(&app, "acme").await;
    app.get("/blog/posts/create").await.assert_ok();
    app.assert_database_count("auth_oauth_identities", 1).await;
}

// --- the end of a connection --------------------------------------------------------------------

#[rwfw_macros::test]
async fn disconnecting_ends_the_sessions_and_keeps_the_accounts() {
    let (idp, app) = acme().await;
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    app.get("/blog/posts/create").await.assert_ok();
    let back = begin(&app, &idp, EMAIL).await;
    let ana = account(&app, EMAIL).await.unwrap().id.to_string();
    let bus = app.bus().await;
    disconnect(&app, "acme").await;
    // Her open pages check their session again.
    let told = bus.wait_for(rwfw_core::streams::SIGNED_OUT).await;
    assert!(format!("{told:?}").contains(&ana), "{told:?}");
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/login");
    assert!(account(&app, EMAIL).await.is_some());
    assert!(org_sso::find(app.state(), "acme").await.unwrap().is_none());
    for table in [
        "auth_oauth_identities",
        "auth_sessions",
        "auth_oauth_login_states",
        "auth_org_domains",
        "auth_org_connections",
    ] {
        app.assert_database_count(table, 0).await;
    }
    // A sign-in that was at the provider meanwhile.
    app.get(&back).await.assert_redirect("/auth/login");
    ask(&app, EMAIL).await.assert_redirect("/auth/sso");
    let txn = app.db().begin().await.unwrap();
    assert!(
        !org_sso::disconnect(app.state(), &txn, "acme")
            .await
            .unwrap()
    );
}

#[rwfw_macros::test]
async fn a_domain_taken_out_ends_only_its_sessions() {
    let (idp, app) = acme().await;
    confirm(&app, "acme", "acme.org", &idp).await.unwrap();
    idp.signs_in(who("bia", "bia@acme.org"));
    sign_in(&app, &idp, "bia@acme.org")
        .await
        .assert_redirect("/home");
    let bia = app.cookie(SESSION_COOKIE).unwrap();
    app.remove_cookie(SESSION_COOKIE);
    idp.signs_in(who("ana", EMAIL));
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");

    remove_domain(&app, "acme", "acme.org").await;
    app.get("/blog/posts/create").await.assert_ok();
    app.set_cookie(SESSION_COOKIE, &bia);
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/login");
    app.assert_database_count("auth_oauth_identities", 1).await;
    app.assert_database_count("auth_users", 2).await;
}

/// The organization changes while the app waits for the provider's answer: the sign-in reads it
/// again.
#[rwfw_macros::test]
async fn what_changes_while_the_provider_answers_counts() {
    for whole in [true, false] {
        let (idp, app) = acme().await;
        let app = Arc::new(app);
        let there = app.clone();
        idp.published.lock().unwrap().during_token = Some(Box::pin(async move {
            match whole {
                true => disconnect(&there, "acme").await,
                false => remove_domain(&there, "acme", "acme.com").await,
            }
        }));
        let refused = sign_in(&app, &idp, EMAIL).await;
        nothing_kept(&app, refused).await;
        app.assert_database_count("auth_users", 0).await;
    }
}

/// A disconnection that started first holds the sign-in, which then finds nothing.
#[rwfw_macros::test]
async fn on_postgres_a_sign_in_waits_for_the_disconnection() {
    let (idp, app) = acme().await;
    if !race::postgres(&app) {
        return;
    }
    let back = begin(&app, &idp, EMAIL).await;
    let txn = app.db().begin().await.unwrap();
    assert!(
        org_sso::disconnect(app.state(), &txn, "acme")
            .await
            .unwrap()
    );
    let ending = async {
        race::someone_waits(&app).await;
        txn.commit().await.unwrap();
    };
    // The `state` is locked too: the callback takes it before the connection.
    let (refused, ()) = tokio::join!(async { app.get(&back).await }, ending);
    nothing_kept(&app, refused).await;
    app.assert_database_count("auth_users", 0).await;
}

/// The secret of a connection opens only there, and with the key it was closed with.
#[rwfw_macros::test]
async fn a_secret_that_does_not_open_signs_nobody_in() {
    let app = on().await;
    let (acme, _) = company(&app, "acme", "acme.com").await;
    company(&app, "beta", "beta.com").await;
    sql!(
        "UPDATE auth_org_connections SET client_secret = \
         (SELECT client_secret FROM auth_org_connections WHERE org = 'beta') WHERE org = 'acme'"
    )
    .execute(app.db())
    .await
    .unwrap();
    ask(&app, EMAIL).await.assert_redirect("/auth/login");
    app.assert_database_count("auth_oauth_login_states", 0)
        .await;
    // Typed again, it works.
    org_sso::connect(app.state(), "acme", at(&acme))
        .await
        .unwrap();
    sign_in(&app, &acme, EMAIL).await.assert_redirect("/home");
}

/// The first sign-in of a person, in two browsers at once: one account, one identity.
#[rwfw_macros::test]
async fn two_first_sign_ins_at_once_make_one_account() {
    let (idp, app) = acme().await;
    let state = |app: &TestApp| app.cookie(STATE).expect("the cookie of the state");
    let one = begin(&app, &idp, EMAIL).await;
    let first = state(&app);
    // Both come back with the same nonce: the IdP keeps one.
    let nonce = idp.published.lock().unwrap().nonce.clone();
    let two = begin(&app, &idp, EMAIL).await;
    let second = state(&app);
    sql!("UPDATE auth_oauth_login_states SET nonce = {nonce}")
        .execute(app.db())
        .await
        .unwrap();
    idp.published.lock().unwrap().nonce = nonce;
    // Each request reads the jar as it leaves: the cookie of its own browser.
    let back = async |cookie: &str, to: &str| {
        app.set_cookie(STATE, cookie);
        app.get(to).await
    };
    let (a, b) = tokio::join!(back(&first, &one), back(&second, &two));
    a.assert_redirect("/home");
    b.assert_redirect("/home");
    app.assert_database_count("auth_users", 1).await;
    app.assert_database_count("auth_oauth_identities", 1).await;
    app.assert_database_count("test_arrivals", 2).await;
}

// --- the network --------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_provider_that_does_not_serve_is_not_connected() {
    let app = on().await;
    // An organization for each: the tries of one have a limit.
    let connect = async |issuer: &str| {
        let given = Connection::new("Acme", issuer, CLIENT, SECRET);
        org_sso::connect(app.state(), Uuid::new_v4(), given)
            .await
            .unwrap_err()
    };
    // Addresses of the inner network, and nobody there.
    for issuer in [
        "https://10.0.0.1",
        "https://169.254.169.254",
        "https://[::ffff:10.0.0.1]",
        "https://2130706433",
        "http://10.0.0.1",
        "http://login.acme.com",
        "http://127.0.0.1:1",
    ] {
        let error = connect(issuer).await;
        assert!(matches!(error, OrgSsoError::Provider), "{issuer}: {error}");
        // The person who typed it does not learn why.
        assert_eq!(error.to_string(), "this provider could not be read");
    }
    // With a Cyrillic `е`, it would look like the right one to whoever confirms the domain.
    for issuer in [
        "ftp://acme.com",
        "acme.com",
        "https://u:p@acme.com",
        "",
        "https://acmе.com",
    ] {
        let error = connect(issuer).await;
        assert!(matches!(error, OrgSsoError::Issuer), "{issuer}: {error}");
    }
    // One that answers wrong.
    let idp = Idp::spawn(key("a")).await;
    idp.down(true);
    assert!(matches!(
        connect(&idp.base_url).await,
        OrgSsoError::Provider
    ));
    idp.down(false);
    idp.published.lock().unwrap().moved_to = Some("http://169.254.169.254/latest".into());
    assert!(matches!(
        connect(&idp.base_url).await,
        OrgSsoError::Provider
    ));
    idp.published.lock().unwrap().moved_to = None;
    idp.published.lock().unwrap().token_endpoint = Some("http://10.0.0.1/token".into());
    assert!(matches!(
        connect(&idp.base_url).await,
        OrgSsoError::Provider
    ));
    app.assert_database_count("auth_org_connections", 0).await;
    idp.published.lock().unwrap().token_endpoint = None;
    org_sso::connect(app.state(), "acme", at(&idp))
        .await
        .unwrap();
}

#[rwfw_macros::test]
async fn the_tries_of_one_organization_have_a_limit() {
    let app = on().await;
    let connect = async |org: &str| {
        let given = Connection::new("Acme", "https://10.0.0.1", CLIENT, SECRET);
        org_sso::connect(app.state(), org, given).await.unwrap_err()
    };
    for _ in 0..10 {
        assert!(matches!(connect("acme").await, OrgSsoError::Provider));
    }
    assert!(matches!(connect("acme").await, OrgSsoError::TooMany));
    assert!(matches!(connect("beta").await, OrgSsoError::Provider));
}

/// The provider changes its documents after it was connected: the secret does not go to an address
/// of the inner network.
#[rwfw_macros::test]
async fn a_provider_that_changes_later_reaches_nothing_inside() {
    let (idp, app) = acme().await;
    idp.published.lock().unwrap().token_endpoint = Some("http://10.0.0.1/token".into());
    let refused = sign_in(&app, &idp, EMAIL).await;
    nothing_kept(&app, refused.assert_flash("error", "SSO login failed")).await;
}

/// On a server nothing of this machine is reached, by a name either.
#[rwfw_macros::test]
async fn in_production_only_the_public_network_is_reached() {
    let app = on().await;
    let idp = Idp::spawn(key("a")).await;
    let mut state = app.state().clone();
    let config = app.config().clone();
    state.config = Arc::new(config.with_override("env", "production").unwrap());
    let port = idp.base_url.rsplit_once(':').unwrap().1.to_string();
    let connect = async |issuer: String| {
        let given = Connection::new("Acme", issuer, CLIENT, SECRET);
        org_sso::connect(&state, "acme", given).await.unwrap_err()
    };
    let error = connect(idp.base_url.clone()).await;
    assert!(matches!(error, OrgSsoError::Issuer), "{error}");
    for host in ["127.0.0.1", "localhost", "[::1]"] {
        let error = connect(format!("https://{host}:{port}")).await;
        assert!(matches!(error, OrgSsoError::Provider), "{host}: {error}");
    }
    assert_eq!(idp.discovery_hits(), 0);
}

// --- around it -----------------------------------------------------------------------------------

/// Where a mail or a message names the ways in of an account, it is the company, never the id.
#[rwfw_macros::test]
async fn the_company_has_its_name_everywhere() {
    let (idp, app) = acme().await;
    let id = org_sso::find(app.state(), "acme")
        .await
        .unwrap()
        .unwrap()
        .id;
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    app.sign_out().await;
    for form in ["/auth/password/forgot", "/auth/link"] {
        app.post(form)
            .from(form)
            .form(&[("email", EMAIL)])
            .await
            .assert_status(303);
        app.jobs().drain().await.assert_all_completed();
        let mail = app.mail().last_to(EMAIL).text().to_string();
        assert!(mail.contains("Acme"), "{form}: {mail}");
        assert!(!mail.contains(&id.to_string()), "{form}: {mail}");
    }
    let refused = command(&app, &["auth:send-reset", EMAIL])
        .await
        .unwrap_err();
    assert!(refused.contains("only through SSO (Acme)"), "{refused}");
}

/// `<app> __rwfw <args>`, on the app's clock: what it printed, or the error.
async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let config = app.config().clone();
    let mut out = Vec::new();
    app.clock()
        .scope(rwfw_core::command::run_with(
            &args,
            &config,
            rwfw_app::run_migrations,
            rwfw_app::registered_modules,
            &mut out,
        ))
        .await
        .map_err(|error| format!("{error:#}"))?;
    Ok(String::from_utf8(out).unwrap())
}

#[rwfw_macros::test]
async fn whoever_runs_the_app_confirms_by_command() {
    let app = on().await;
    let list = ["auth:org-sso", "list"];
    let printed = command(&app, &list).await.unwrap();
    assert!(printed.contains("No organization connected"), "{printed}");
    let idp = Idp::spawn(key("a")).await;
    let issuer = idp.base_url.as_str();
    org_sso::connect(app.state(), "acme", at(&idp))
        .await
        .unwrap();
    UserFactory::new().email(EMAIL).create(&app).await;
    let printed = command(&app, &list).await.unwrap();
    assert!(printed.contains("no domain confirmed"), "{printed}");
    assert!(printed.contains(issuer) && !printed.contains(SECRET));

    fn confirm(issuer: &str) -> Vec<&str> {
        let what = ["auth:org-sso", "confirm-domain", "acme", "Acme.com"];
        [&what[..], &["--issuer", issuer, "--by", WHO]].concat()
    }
    let refused = command(&app, &confirm("https://evil.example")).await;
    assert!(refused.unwrap_err().contains("has another issuer"));
    // An administrator of the app there: the provider would open that account too.
    let boss = UserFactory::new()
        .email("boss@acme.com")
        .admin()
        .create(&app)
        .await;
    let refused = command(&app, &confirm(issuer)).await.unwrap_err();
    assert!(
        refused.contains("1 of the accounts at Acme.com"),
        "{refused}"
    );
    app.assert_database_count("auth_org_domains", 0).await;
    let with_admins = [&confirm(issuer)[..], &["--with-admins"]].concat();
    let printed = command(&app, &with_admins).await.unwrap();
    assert!(printed.contains("2 today"), "{printed}");
    remove_domain(&app, "acme", "acme.com").await;
    let id = boss.id;
    sql!("DELETE FROM auth_users WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    let printed = command(&app, &confirm(issuer)).await.unwrap();
    assert!(printed.contains("1 today"), "{printed}");
    let printed = command(&app, &list).await.unwrap();
    assert!(
        printed.contains("acme.com  confirmed by marina@example.test"),
        "{printed}"
    );
    idp.signs_in(who("1", EMAIL));
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");

    let remove = [
        "auth:org-sso",
        "remove-domain",
        "acme",
        "acme.com",
        "--by",
        WHO,
    ];
    let printed = command(&app, &remove).await.unwrap();
    assert!(printed.contains("1 accounts lost that way in"), "{printed}");
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/login");
    let printed = command(&app, &remove).await.unwrap();
    assert!(printed.contains("nothing changed"), "{printed}");
    for wrong in [
        vec!["auth:org-sso"],
        vec!["auth:org-sso", "confirm-domain", "acme", "acme.com"],
        vec!["auth:org-sso", "remove-domain", "acme", "acme.com"],
    ] {
        let refused = command(&app, &wrong).await.unwrap_err();
        assert!(refused.contains("usage:"), "{refused}");
    }
}

/// Off, as it comes: no page, no link, and nothing to connect.
#[rwfw_macros::test]
async fn off_there_is_nothing_of_it() {
    let app = boot_with(TestApp::builder()).await;
    app.get("/auth/sso").await.assert_not_found();
    ask(&app, EMAIL).await.assert_not_found();
    app.get("/auth/login")
        .await
        .assert_dont_select(r#"a[href="/auth/sso"]"#);
    let refused = org_sso::connect(
        app.state(),
        "acme",
        Connection::new("Acme", "https://login.acme.com", CLIENT, SECRET),
    )
    .await;
    assert!(matches!(refused, Err(OrgSsoError::Off)));
}

#[rwfw_macros::test]
async fn the_boot_says_what_is_missing() {
    let boot = async |builder: TestAppBuilder| {
        let error = builder
            .try_boot(rwfw_app::build_router, rwfw_app::run_migrations)
            .await
            .expect_err("the boot refuses");
        format!("{error:#}")
    };
    let error = boot(builder().config("auth.sso", false)).await;
    assert!(error.contains("turn auth.sso on"), "{error}");
    let error = boot(builder().config("auth.oidc.redirect_base_url", "app.example.com")).await;
    assert!(error.contains("auth.oidc.redirect_base_url"), "{error}");
    // The id of a connection stands where the name of a provider does.
    let name = Uuid::new_v4();
    let provider = format!("auth.oidc.providers.{name}");
    let taken = builder()
        .config(&format!("{provider}.issuer_url"), "https://idp.example.com")
        .config(&format!("{provider}.client_id_env"), "CARGO_PKG_NAME")
        .config(&format!("{provider}.client_secret_env"), "CARGO_PKG_NAME");
    let error = boot(taken).await;
    assert!(error.contains("is not a UUID"), "{error}");
}

/// An app that turns it on and does not say what it does with who arrives.
#[rwfw_macros::test]
async fn the_boot_asks_for_the_function_of_the_app() {
    async fn silent(config: rwfw_core::config::AppConfig) -> anyhow::Result<axum::Router> {
        let mut app = rwfw_core::app::RwfwApp::new(config);
        for module in rwfw_app::registered_modules() {
            app = app.module(module);
        }
        app.build().await
    }
    let error = TestApp::builder()
        .config("auth.org_sso", true)
        .config("auth.oidc.redirect_base_url", "http://localhost:3000")
        .try_boot(silent, rwfw_app::run_migrations)
        .await
        .expect_err("the boot refuses");
    assert!(format!("{error:#}").contains("OnSignIn"), "{error:#}");
}

/// Turned on before `migrate`.
#[rwfw_macros::test]
async fn the_boot_asks_for_the_tables() {
    async fn half(
        config: &rwfw_core::config::AppConfig,
    ) -> anyhow::Result<rwfw_core::migration::MigrationReport> {
        let report = rwfw_app::run_migrations(config).await?;
        let db = rwfw_core::db::connect(config).await?;
        db.execute_unprepared("DROP TABLE auth_org_domains").await?;
        Ok(report)
    }
    let error = builder()
        .try_boot(rwfw_app::build_router, half)
        .await
        .expect_err("the boot refuses");
    assert!(format!("{error:#}").contains("migrate"), "{error:#}");
}

// --- the page of the demo ------------------------------------------------------------------------

/// `/demo/orgs`: the owner connects, whoever runs the app confirms, and a person of the company is
/// a member after the sign-in.
#[rwfw_macros::test]
async fn the_owner_connects_at_the_demo_and_the_person_is_a_member() {
    let app = TestApp::builder()
        .config("auth.org_sso", true)
        .config("auth.oidc.redirect_base_url", "http://localhost:3000")
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await;
    let owner = UserFactory::new()
        .email("owner@example.test")
        .create(&app)
        .await;
    app.sign_in(owner.id).await;
    app.post("/demo/projects/sample").await.assert_status(303);
    let row = sql!("SELECT id FROM demo_orgs WHERE name = 'Your organization'")
        .one(app.db())
        .await
        .unwrap();
    let org: i64 = row.try_get("", "id").unwrap();
    app.get("/demo/orgs")
        .await
        .assert_ok()
        .assert_see_text("Your organization")
        .assert_dont_see_text("Another organization");
    let idp = Idp::spawn(key("a")).await;
    let save = async |org: i64, issuer: &str| {
        app.post(&format!("/demo/orgs/{org}/sso"))
            .from("/demo/orgs")
            .form(&[
                ("name", "Acme"),
                ("issuer", issuer),
                ("client_id", CLIENT),
                ("client_secret", SECRET),
            ])
            .await
    };
    save(org, "https://10.0.0.1").await;
    // Nor does the table of the refused forms have the secret.
    let kept = sql!("SELECT data FROM rwfw_flash").all(app.db()).await;
    for row in kept.unwrap() {
        let data: String = row.try_get("", "data").unwrap();
        assert!(data.contains("Acme") && !data.contains(SECRET), "{data}");
    }
    app.get("/demo/orgs")
        .await
        .assert_see_text("this provider could not be read")
        .assert_dont_see(SECRET);
    save(org, &idp.base_url).await.assert_redirect("/demo/orgs");
    // She is only a member of the other one: she sees it, and does not manage it.
    save(org + 1, &idp.base_url).await.assert_forbidden();
    save(org + 1000, &idp.base_url).await.assert_not_found();
    app.get("/demo/orgs")
        .await
        .assert_see_text("/callback")
        .assert_dont_see(SECRET);
    let org_text = org.to_string();
    confirm(&app, &org_text, "acme.com", &idp).await.unwrap();
    app.sign_out().await;

    idp.signs_in(who("1", EMAIL));
    sign_in(&app, &idp, EMAIL).await.assert_redirect("/home");
    let ana = account(&app, EMAIL).await.unwrap().id;
    let role = sql!("SELECT role FROM demo_org_members WHERE org_id = {org} AND user_id = {ana}")
        .one(app.db())
        .await
        .unwrap();
    assert_eq!(role.try_get::<String>("", "role").unwrap(), "member");
}
