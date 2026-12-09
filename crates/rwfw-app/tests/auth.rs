//! M5: auth module served via the View engine (Hotwire) — login/register forms,
//! validation re-render, session cookies, logout.
//!
//! Each test gets the app in memory on a database of its own (R14): SQLite by default,
//! Postgres with `RWFW_TEST_DATABASE_URL`.

use rwfw_core::auth::session_token_hash;
use rwfw_core::testing::{TestApp, UserFactory};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement, TransactionTrait};
use serde_json::json;

const PASSWORD: &str = "supersecret123";
/// The sign-out button of the layout: only a signed-in page has it.
const SIGNED_IN: &str = r#"button[title="Sign out"]"#;

/// A user with a known password, for the login form. Not an admin (R14a).
async fn seed_user(app: &TestApp, email: &str) {
    UserFactory::new()
        .email(email)
        .password(PASSWORD)
        .create(app)
        .await;
}

#[rwfw_macros::test]
async fn login_page_renders(app: TestApp) {
    app.get("/auth/login")
        .await
        .assert_ok()
        .assert_see_text("Sign In")
        .assert_select(r#"meta[name="csrf-token"]"#)
        .assert_select(r#"form[action="/auth/login"]"#);
}

#[rwfw_macros::test]
async fn login_succeeds_and_sets_session(app: TestApp) {
    seed_user(&app, "login-ok@example.com").await;

    app.post("/auth/login")
        .form(&[("email", "login-ok@example.com"), ("password", PASSWORD)])
        .await
        .assert_redirect("/home");
    assert!(app.cookie("rwfw_session").is_some());

    // Session cookie now lets us see the authenticated layout.
    app.get("/home").await.assert_select(SIGNED_IN);
}

/// A factory user signs in with the password it came with: the default one, whose hash is
/// made once a process.
#[rwfw_macros::test]
async fn a_factory_user_signs_in_with_its_password(app: TestApp) {
    let users = UserFactory::new().create_many(&app, 2).await;

    for user in &users {
        app.post("/auth/login")
            .form(&[
                ("email", user.email.as_str()),
                ("password", user.password.as_str()),
            ])
            .await
            .assert_redirect("/home");
        app.sign_out().await;
    }
}

/// `role` creates the role when the app has none of that name; `admin` gives every
/// permission.
#[rwfw_macros::test]
async fn a_factory_user_gets_its_roles(app: TestApp) {
    let editor = UserFactory::new().role("editor").create(&app).await;
    app.assert_database_has("auth_roles", json!({"name": "editor"}))
        .await;
    let post = [
        ("title", "By a role"),
        ("body", "A body long enough for the rules."),
    ];
    app.sign_in(editor.id).await;
    app.post("/blog/posts").form(&post).await.assert_forbidden();

    let admin = UserFactory::new().admin().create(&app).await;
    app.sign_in(admin.id).await;
    app.post("/blog/posts").form(&post).await.assert_status(303);
}

#[rwfw_macros::test]
#[should_panic(expected = "Permission not found: blog.posts.publish")]
async fn a_permission_no_module_declares_fails_the_test(app: TestApp) {
    UserFactory::new()
        .permission("blog.posts.publish")
        .create(&app)
        .await;
}

#[rwfw_macros::test]
async fn login_invalid_credentials_go_back_with_the_email(app: TestApp) {
    seed_user(&app, "login-bad@example.com").await;

    let res = app
        .post("/auth/login")
        .from("/auth/login?return_to=%2Fblog%2Fposts")
        .form(&[
            ("email", "login-bad@example.com"),
            ("password", "wrongpassword-1f3a"),
            ("return_to", "/blog/posts"),
        ])
        .await
        .assert_redirect("/auth/login?return_to=%2Fblog%2Fposts")
        .assert_errors(&["email"]);
    // The password never reaches the table that carries the form back.
    let old = &res.carried().expect("the form came back").old;
    assert_eq!(old.get("email"), Some(&json!("login-bad@example.com")));
    assert!(old.get("password").is_none(), "{old:?}");
    app.assert_database_count("rwfw_flash", 1).await;
    let stored = stored_flash(app.db()).await;
    assert!(stored.iter().all(|row| !row.contains("wrongpassword-1f3a")));

    let page = res
        .follow()
        .await
        .assert_see_text("Invalid email or password")
        // The email comes back; the password does not.
        .assert_select(r#"input[name="email"][value="login-bad@example.com"]"#)
        .assert_dont_see("wrongpassword-1f3a")
        .assert_select(r#"input[name="return_to"][value="/blog/posts"]"#);
    drop(page);

    // Shown once: a reload has no error.
    app.get("/auth/login?return_to=%2Fblog%2Fposts")
        .await
        .assert_dont_see_text("Invalid email or password");
}

/// The rows of the `rwfw_flash` table, as stored (for checking what is never kept).
async fn stored_flash(db: &DatabaseConnection) -> Vec<String> {
    db.query_all(Statement::from_string(
        db.get_database_backend(),
        "SELECT data FROM rwfw_flash".to_string(),
    ))
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.try_get::<String>("", "data").unwrap())
    .collect()
}

#[rwfw_macros::test]
async fn register_creates_user_and_logs_in(app: TestApp) {
    app.post("/auth/register")
        .form(&[
            ("name", "New Person"),
            ("email", "register@example.com"),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ])
        .await
        .assert_redirect("/home");
    app.assert_database_has(
        "auth_users",
        json!({"email": "register@example.com", "name": "New Person"}),
    )
    .await;
    app.get("/home").await.assert_select(SIGNED_IN);
}

#[rwfw_macros::test]
async fn register_password_mismatch_goes_back_with_the_name(app: TestApp) {
    app.post("/auth/register")
        .from("/auth/register")
        .form(&[
            ("name", "Mismatch Person"),
            ("email", "register-mismatch@example.com"),
            ("password", PASSWORD),
            ("password_confirmation", "different123"),
        ])
        .await
        .assert_redirect("/auth/register")
        .assert_errors(&["password_confirmation"])
        .follow()
        .await
        .assert_see_text("Passwords do not match")
        .assert_select(r#"input[name="name"][value="Mismatch Person"]"#)
        .assert_select(r#"input[name="email"][value="register-mismatch@example.com"]"#)
        .assert_dont_see(PASSWORD);
    app.assert_database_count("auth_users", 0).await;
}

/// The sign-up form validates live (R13): the taken email comes from the input's `check`, the
/// password confirmation from its rules, and nobody is created by it.
#[rwfw_macros::test]
async fn register_validates_live_with_the_taken_email(app: TestApp) {
    let taken = "live-taken@example.com";
    seed_user(&app, taken).await;

    app.get("/auth/register")
        .await
        .assert_select(r#"form[data-controller="precognition"]"#)
        .assert_select(r#"[data-precognition-error-for="email"]"#);

    let live = |only: &str, email: &str, confirmation: &str| {
        app.post("/auth/register")
            .header("precognition", "true")
            .header("precognition-validate-only", only)
            .accept_json()
            .form(&[
                ("name", "Live Person"),
                ("email", email),
                ("password", PASSWORD),
                ("password_confirmation", confirmation),
            ])
    };

    live("email", taken, PASSWORD)
        .await
        .assert_unprocessable()
        .assert_json("/errors", json!({ "email": ["Email already taken"] }));

    let fresh = "live-fresh@example.com";
    live("email,password_confirmation", fresh, "different123")
        .await
        .assert_unprocessable()
        .assert_json(
            "/errors",
            json!({ "password_confirmation": ["Passwords do not match"] }),
        );

    live("name,email,password,password_confirmation", fresh, PASSWORD)
        .await
        .assert_no_content();
    app.assert_database_missing("auth_users", json!({ "email": fresh }))
        .await;

    // Submitted, the taken email goes back to the page.
    app.post("/auth/register")
        .from("/auth/register")
        .form(&[
            ("name", "Live Person"),
            ("email", taken),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ])
        .await
        .assert_redirect("/auth/register")
        .follow()
        .await
        .assert_see_text("Email already taken");
}

/// The email typed on the login page fills the sign-up form, unless a failed sign-up left
/// its own.
#[rwfw_macros::test]
async fn register_prefills_the_email_from_the_login_page(app: TestApp) {
    app.get("/auth/register?email=from-login%40example.com")
        .await
        .assert_select(r#"input[name="email"][value="from-login@example.com"]"#);
}

#[rwfw_macros::test]
async fn logout_clears_session(app: TestApp) {
    app.sign_in_admin().await;

    // Confirm we start authenticated.
    app.get("/home").await.assert_select(SIGNED_IN);

    app.post("/auth/logout")
        .await
        .assert_redirect("/auth/login");
    assert_eq!(app.cookie("rwfw_session"), None);
    app.assert_database_count("auth_sessions", 0).await;
}

/// The SSO routes redirect with a flash message through `RedirectExt` (formerly
/// `Inertia::redirect_with_error`): the next page must show it once.
#[rwfw_macros::test]
async fn sso_unknown_provider_redirects_with_flash_error(app: TestApp) {
    app.get("/auth/sso/no-such-provider/start")
        .await
        .assert_redirect("/auth/login")
        .assert_flash("error", "Unknown SSO provider")
        .follow()
        .await
        .assert_see_text("Unknown SSO provider");

    // One-shot: the middleware expires the cookie after showing it.
    app.get("/auth/login")
        .await
        .assert_dont_see_text("Unknown SSO provider");
}

/// The session ends after `auth.session_ttl` (a day by default) on the app's clock (R14).
#[rwfw_macros::test]
async fn the_session_expires_after_its_ttl(app: TestApp) {
    app.sign_in_admin().await;
    app.get("/blog/posts/create").await.assert_ok();

    app.travel(chrono::Duration::hours(23));
    app.get("/blog/posts/create").await.assert_ok();

    app.travel(chrono::Duration::hours(2));
    app.get("/blog/posts/create")
        .await
        .assert_redirect("/auth/login");
}

/// A flash waits five minutes for the next page, on the app's clock (R14).
#[rwfw_macros::test]
async fn a_flash_expires_after_five_minutes(app: TestApp) {
    app.get("/auth/sso/no-such-provider/start")
        .await
        .assert_flash("error", "Unknown SSO provider");

    app.travel(chrono::Duration::minutes(6));
    app.get("/auth/login")
        .await
        .assert_dont_see_text("Unknown SSO provider");
}

async fn session_rows(db: &DatabaseConnection, stored: &str) -> i64 {
    let backend = db.get_database_backend();
    let sql = format!(
        "SELECT COUNT(*) AS n FROM auth_sessions WHERE token = {}",
        rwfw_core::sql::placeholder(backend, 1)
    );
    db.query_one(Statement::from_sql_and_values(
        backend,
        sql,
        [stored.into()],
    ))
    .await
    .expect("count sessions")
    .expect("count row")
    .try_get::<i64>("", "n")
    .expect("n")
}

/// S01: the database keeps only the SHA-256 of the session cookie. A value
/// copied from `auth_sessions` does not work as a cookie, and logout removes the
/// row.
#[rwfw_macros::test]
async fn session_token_is_stored_hashed(app: TestApp) {
    seed_user(&app, "hashed-session@example.com").await;

    app.post("/auth/login")
        .form(&[
            ("email", "hashed-session@example.com"),
            ("password", PASSWORD),
        ])
        .await
        .assert_status(303);

    let cookie = app.cookie("rwfw_session").expect("rwfw_session cookie");
    let stored = session_token_hash(&cookie);
    assert_eq!(
        session_rows(app.db(), &stored).await,
        1,
        "row keyed by the hash"
    );
    assert_eq!(
        session_rows(app.db(), &cookie).await,
        0,
        "cookie value in clear text"
    );

    // Someone with a copy of the table tries the stored value as a cookie.
    app.set_cookie("rwfw_session", &stored);
    app.get("/home").await.assert_dont_select(SIGNED_IN);

    app.set_cookie("rwfw_session", &cookie);
    app.post("/auth/logout").await.assert_status(303);
    assert_eq!(
        session_rows(app.db(), &stored).await,
        0,
        "logout deletes the row"
    );
}

/// S01: `auth.password_login`, `auth.registration` and `auth.sso` turn the
/// sign-in routes off. The GET pages still render (an app may override their
/// templates); the default templates hide what is off.
async fn sign_in_off() -> TestApp {
    TestApp::builder()
        .config("auth.password_login", false)
        .config("auth.registration", false)
        .config("auth.sso", false)
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

#[rwfw_macros::test(app = sign_in_off)]
async fn sign_in_routes_can_be_turned_off(app: TestApp) {
    app.get("/auth/login")
        .await
        .assert_ok()
        .assert_dont_select(r#"form[action="/auth/login"]"#)
        .assert_dont_select(r#"a[href^="/auth/register"]"#)
        .assert_see_text("Sign-in is not available here.");

    app.get("/auth/register")
        .await
        .assert_ok()
        .assert_dont_select(r#"form[action="/auth/register"]"#)
        .assert_see_text("Registration is closed.");

    let res = app
        .post("/auth/login")
        .form(&[("email", "nobody@example.com"), ("password", PASSWORD)])
        .await
        .assert_not_found();
    assert_eq!(
        res.text(),
        "",
        "POST /auth/login: the same empty 404 as a missing route"
    );

    let res = app
        .post("/auth/register")
        .form(&[
            ("name", "Nobody"),
            ("email", "nobody@example.com"),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ])
        .await
        .assert_not_found();
    assert_eq!(
        res.text(),
        "",
        "POST /auth/register: the same empty 404 as a missing route"
    );

    for path in [
        "/auth/sso/acme/start",
        "/auth/sso/acme/callback?code=c&state=s",
    ] {
        app.get(path).await.assert_not_found();
    }
}

/// S01 migration on the test backend, against a temporary `auth_sessions`
/// that shadows the real one inside a rolled-back transaction. Postgres hashes
/// the rows in the old token format and leaves an already hashed row alone;
/// SQLite has no SHA-256 and drops every session.
#[rwfw_macros::test]
async fn session_hash_migration_converts_old_rows(app: TestApp) {
    let backend = app.db().get_database_backend();
    let migration = mod_auth::migrations::migrations()
        .into_iter()
        .find(|migration| migration.version == "202612050001")
        .expect("S01 migration");

    let old_token = || {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    };
    let live = old_token();
    let expired = old_token();
    // An app that already stored the hash (Coffrebox). This one does not match
    // the old token pattern, so it must come out unchanged.
    let already_hashed = session_token_hash("coffrebox-cookie");

    let txn = app.db().begin().await.expect("begin");
    txn.execute_unprepared(match backend {
        DatabaseBackend::Postgres => {
            "CREATE TEMP TABLE auth_sessions (token VARCHAR(255) NOT NULL UNIQUE, \
             expires_at TIMESTAMPTZ NOT NULL)"
        }
        _ => {
            "CREATE TEMP TABLE auth_sessions (token TEXT NOT NULL UNIQUE, expires_at TEXT NOT NULL)"
        }
    })
    .await
    .expect("temp table");
    txn.execute_unprepared(&format!(
        "INSERT INTO auth_sessions (token, expires_at) VALUES \
         ('{live}', '2999-01-01T00:00:00Z'), \
         ('{expired}', '2000-01-01T00:00:00Z'), \
         ('{already_hashed}', '2999-01-01T00:00:00Z')"
    ))
    .await
    .expect("seed");

    txn.execute_unprepared(migration.body(backend))
        .await
        .expect("apply S01 migration");

    let mut tokens = txn
        .query_all(Statement::from_string(
            backend,
            "SELECT token FROM auth_sessions",
        ))
        .await
        .expect("select")
        .into_iter()
        .map(|row| row.try_get::<String>("", "token").unwrap())
        .collect::<Vec<_>>();
    tokens.sort();
    txn.rollback().await.expect("rollback");

    match backend {
        DatabaseBackend::Postgres => {
            let mut expected = vec![session_token_hash(&live), already_hashed];
            expected.sort();
            assert_eq!(tokens, expected);
        }
        _ => assert!(tokens.is_empty(), "SQLite drops the clear-text sessions"),
    }
}

/// The rules of the sign-up hold for code that calls the use case without the route.
#[rwfw_macros::test]
async fn the_register_use_case_checks_the_rules_on_its_own(app: TestApp) {
    use mod_auth::repositories::user_repo::UserRepository;
    use mod_auth::use_cases::register_user::{RegisterUserInput, RegisterUserUseCase};
    use rwfw_core::error::AppError;

    let repo = UserRepository::new(app.db().clone());
    let input = |password: &str, confirmation: &str| RegisterUserInput {
        name: "Ana".into(),
        email: "ana@example.com".into(),
        password: password.into(),
        password_confirmation: confirmation.into(),
        return_to: None,
    };

    let refused = RegisterUserUseCase
        .execute(&repo, input("123", "456"))
        .await;
    let Err(AppError::Validation(errors)) = refused else {
        panic!("a short password and a wrong confirmation must be refused");
    };
    assert!(errors.contains_key("password"), "{errors:?}");
    assert!(errors.contains_key("password_confirmation"), "{errors:?}");
    app.assert_database_missing("auth_users", json!({ "email": "ana@example.com" }))
        .await;

    let Ok(_) = RegisterUserUseCase
        .execute(&repo, input(PASSWORD, PASSWORD))
        .await
    else {
        panic!("a valid sign-up must pass");
    };
    app.assert_database_has("auth_users", json!({ "email": "ana@example.com" }))
        .await;
}
