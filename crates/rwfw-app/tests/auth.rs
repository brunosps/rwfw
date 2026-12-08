//! M5: auth module served via the View engine (Hotwire) — login/register forms,
//! validation re-render, session cookies, logout. DB-gated.

mod common;

use common::TestApp;
use rwfw_core::auth::session_token_hash;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement, TransactionTrait};

macro_rules! app_or_skip {
    ($name:literal) => {
        match TestApp::spawn().await {
            Some(app) => app,
            None => {
                eprintln!(concat!(
                    "skipping ",
                    $name,
                    ": RWFW_TEST_DATABASE_URL not set"
                ));
                return;
            }
        }
    };
}

#[tokio::test]
async fn login_page_renders() {
    let app = app_or_skip!("login_page_renders");
    let res = app
        .get("/auth/login")
        .send()
        .await
        .expect("GET /auth/login");
    assert_eq!(res.status().as_u16(), 200);
    let body = res.text().await.unwrap();
    assert!(body.contains("Sign In"));
    assert!(body.contains(r#"name="csrf-token""#));
    assert!(body.contains(r#"action="/auth/login""#));
}

#[tokio::test]
async fn login_succeeds_and_sets_session() {
    let app = app_or_skip!("login_succeeds_and_sets_session");
    app.seed_user("login-ok@test.local", "supersecret123").await;

    let token = app.csrf_token("/auth/login").await;
    let res = app
        .post("/auth/login")
        .header("x-csrf-token", &token)
        .form(&[
            ("email", "login-ok@test.local"),
            ("password", "supersecret123"),
        ])
        .send()
        .await
        .expect("POST /auth/login");
    assert_eq!(res.status().as_u16(), 303);
    assert_eq!(
        res.headers().get("location").unwrap().to_str().unwrap(),
        "/home"
    );

    // Session cookie now lets us see the authenticated layout.
    let home = app.get("/home").send().await.expect("GET /home");
    let body = home.text().await.unwrap();
    assert!(body.contains("Sign out"), "expected authenticated layout");
}

#[tokio::test]
async fn login_invalid_credentials_go_back_with_the_email() {
    let app = app_or_skip!("login_invalid_credentials_go_back_with_the_email");
    app.seed_user("login-bad@test.local", "supersecret123")
        .await;

    let token = app
        .csrf_token("/auth/login?return_to=%2Fblog%2Fposts")
        .await;
    let res = app
        .post("/auth/login")
        .header("x-csrf-token", &token)
        .header("referer", app.url("/auth/login?return_to=%2Fblog%2Fposts"))
        .form(&[
            ("email", "login-bad@test.local"),
            ("password", "wrongpassword-1f3a"),
            ("return_to", "/blog/posts"),
        ])
        .send()
        .await
        .expect("POST /auth/login");
    // The password never reaches the table that carries the form back.
    assert!(
        app.stored_flash()
            .await
            .iter()
            .all(|row| !row.contains("wrongpassword-1f3a"))
    );
    let (location, body) = app.follow(res).await;
    assert_eq!(location, "/auth/login?return_to=%2Fblog%2Fposts");
    assert!(body.contains("Invalid email or password"));
    // The email comes back; the password and its field do not.
    assert!(body.contains(r#"value="login-bad@test.local""#));
    assert!(!body.contains("wrongpassword-1f3a"));
    // MiniJinja escapes the slashes of the kept `return_to`.
    assert!(
        body.contains(r#"name="return_to" value="&#x2f;blog&#x2f;posts""#),
        "return_to kept"
    );

    // Shown once: a reload has no error.
    let again = app
        .get(&location)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!again.contains("Invalid email or password"));
}

#[tokio::test]
async fn register_creates_user_and_logs_in() {
    let app = app_or_skip!("register_creates_user_and_logs_in");

    // Unique email per process so the persistent test DB doesn't cause an
    // "email already taken" 422 on re-runs.
    let email = format!("register-{}@test.local", std::process::id());

    let token = app.csrf_token("/auth/register").await;
    let res = app
        .post("/auth/register")
        .header("x-csrf-token", &token)
        .form(&[
            ("name", "New Person"),
            ("email", email.as_str()),
            ("password", "supersecret123"),
            ("password_confirmation", "supersecret123"),
        ])
        .send()
        .await
        .expect("POST /auth/register");
    assert_eq!(res.status().as_u16(), 303);
    assert_eq!(
        res.headers().get("location").unwrap().to_str().unwrap(),
        "/home"
    );
}

#[tokio::test]
async fn register_password_mismatch_goes_back_with_the_name() {
    let app = app_or_skip!("register_password_mismatch_goes_back_with_the_name");

    let token = app.csrf_token("/auth/register").await;
    let res = app
        .post("/auth/register")
        .header("x-csrf-token", &token)
        .header("referer", app.url("/auth/register"))
        .form(&[
            ("name", "Mismatch Person"),
            ("email", "register-mismatch@test.local"),
            ("password", "supersecret123"),
            ("password_confirmation", "different123"),
        ])
        .send()
        .await
        .expect("POST /auth/register");
    let (location, body) = app.follow(res).await;
    assert_eq!(location, "/auth/register");
    assert!(body.contains("Passwords do not match"));
    assert!(body.contains(r#"value="Mismatch Person""#));
    assert!(body.contains(r#"value="register-mismatch@test.local""#));
    assert!(!body.contains("supersecret123"));
}

/// The sign-up form validates live (R13): the taken email comes from the input's `check`, the
/// password confirmation from its rules, and nobody is created by it.
#[tokio::test]
async fn register_validates_live_with_the_taken_email() {
    let app = app_or_skip!("register_validates_live_with_the_taken_email");
    let taken = format!("live-taken-{}@test.local", uuid::Uuid::new_v4());
    app.seed_user(&taken, "supersecret123").await;

    let page = app
        .get("/auth/register")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains(r#"data-controller="precognition""#));
    assert!(page.contains(r#"data-precognition-error-for="email""#));

    let token = app.csrf_token("/auth/register").await;
    let live = |only: &str, email: &str, confirmation: &str| {
        app.post("/auth/register")
            .header("x-csrf-token", &token)
            .header("precognition", "true")
            .header("precognition-validate-only", only)
            .header("accept", "application/json")
            .form(&[
                ("name", "Live Person"),
                ("email", email),
                ("password", "supersecret123"),
                ("password_confirmation", confirmation),
            ])
    };
    let errors = |res: reqwest::Response| async move {
        assert_eq!(res.status().as_u16(), 422);
        res.json::<serde_json::Value>().await.unwrap()["errors"].clone()
    };

    let res = live("email", &taken, "supersecret123")
        .send()
        .await
        .unwrap();
    assert_eq!(
        errors(res).await,
        serde_json::json!({ "email": ["Email already taken"] })
    );

    let fresh = format!("live-fresh-{}@test.local", uuid::Uuid::new_v4());
    let res = live("email,password_confirmation", &fresh, "different123")
        .send()
        .await
        .unwrap();
    assert_eq!(
        errors(res).await,
        serde_json::json!({ "password_confirmation": ["Passwords do not match"] })
    );

    let res = live(
        "name,email,password,password_confirmation",
        &fresh,
        "supersecret123",
    )
    .send()
    .await
    .unwrap();
    assert_eq!(res.status().as_u16(), 204);
    let created = user_exists(&app, &fresh).await;
    assert!(!created, "live validation created the user");

    // Submitted, the taken email goes back to the page.
    let res = app
        .post("/auth/register")
        .header("x-csrf-token", &token)
        .header("referer", app.url("/auth/register"))
        .form(&[
            ("name", "Live Person"),
            ("email", taken.as_str()),
            ("password", "supersecret123"),
            ("password_confirmation", "supersecret123"),
        ])
        .send()
        .await
        .unwrap();
    let (location, body) = app.follow(res).await;
    assert_eq!(location, "/auth/register");
    assert!(body.contains("Email already taken"));
}

async fn user_exists(app: &TestApp, email: &str) -> bool {
    let backend = app.db.get_database_backend();
    let sql = match backend {
        DatabaseBackend::Postgres => "SELECT id FROM auth_users WHERE email = $1",
        _ => "SELECT id FROM auth_users WHERE email = ?",
    };
    !app.db
        .query_all(Statement::from_sql_and_values(backend, sql, [email.into()]))
        .await
        .unwrap()
        .is_empty()
}

/// The email typed on the login page fills the sign-up form, unless a failed sign-up left
/// its own.
#[tokio::test]
async fn register_prefills_the_email_from_the_login_page() {
    let app = app_or_skip!("register_prefills_the_email_from_the_login_page");
    let body = app
        .get("/auth/register?email=from-login%40test.local")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains(r#"value="from-login@test.local""#));
}

#[tokio::test]
async fn logout_clears_session() {
    let app = app_or_skip!("logout_clears_session");
    app.login_admin().await;

    // Confirm we start authenticated.
    let before = app.get("/home").send().await.unwrap().text().await.unwrap();
    assert!(before.contains("Sign out"));

    let token = app.csrf_token("/home").await;
    let res = app
        .post("/auth/logout")
        .header("x-csrf-token", &token)
        .form(&[("_csrf", token.as_str())])
        .send()
        .await
        .expect("POST /auth/logout");
    assert_eq!(res.status().as_u16(), 303);
    assert_eq!(
        res.headers().get("location").unwrap().to_str().unwrap(),
        "/auth/login"
    );
}

/// The SSO routes redirect with a flash message through `RedirectExt` (formerly
/// `Inertia::redirect_with_error`): the next page must show it once.
#[tokio::test]
async fn sso_unknown_provider_redirects_with_flash_error() {
    let app = app_or_skip!("sso_unknown_provider_redirects_with_flash_error");
    let res = app
        .get("/auth/sso/no-such-provider/start")
        .send()
        .await
        .expect("GET /auth/sso/no-such-provider/start");
    assert_eq!(res.status().as_u16(), 303);
    assert_eq!(
        res.headers().get("location").unwrap().to_str().unwrap(),
        "/auth/login"
    );
    assert!(
        res.headers()
            .get_all("set-cookie")
            .iter()
            .any(|value| value.to_str().unwrap_or("").starts_with("rwfw_flash=")),
        "flash cookie missing"
    );

    let page = app
        .get("/auth/login")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("Unknown SSO provider"), "flash not rendered");

    // One-shot: the middleware expires the cookie after showing it.
    let again = app
        .get("/auth/login")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!again.contains("Unknown SSO provider"), "flash shown twice");
}

/// Value of the `rwfw_session` cookie the client holds.
fn session_cookie_value(app: &TestApp) -> String {
    use reqwest::cookie::CookieStore;
    let url: reqwest::Url = app.base_url.parse().unwrap();
    let header = app.jar.cookies(&url).expect("cookies for the app");
    header
        .to_str()
        .unwrap()
        .split(';')
        .find_map(|cookie| cookie.trim().strip_prefix("rwfw_session="))
        .map(str::to_string)
        .expect("rwfw_session cookie")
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
#[tokio::test]
async fn session_token_is_stored_hashed() {
    let app = app_or_skip!("session_token_is_stored_hashed");
    app.seed_user("hashed-session@test.local", "supersecret123")
        .await;

    let csrf = app.csrf_token("/auth/login").await;
    let res = app
        .post("/auth/login")
        .header("x-csrf-token", &csrf)
        .form(&[
            ("email", "hashed-session@test.local"),
            ("password", "supersecret123"),
        ])
        .send()
        .await
        .expect("POST /auth/login");
    assert_eq!(res.status().as_u16(), 303);

    let cookie = session_cookie_value(&app);
    let stored = session_token_hash(&cookie);
    assert_eq!(
        session_rows(&app.db, &stored).await,
        1,
        "row keyed by the hash"
    );
    assert_eq!(
        session_rows(&app.db, &cookie).await,
        0,
        "cookie value in clear text"
    );

    // Someone with a copy of the table tries the stored value as a cookie.
    let thief = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let res = thief
        .get(app.url("/home"))
        .header("cookie", format!("rwfw_session={stored}"))
        .send()
        .await
        .expect("GET /home with the stored value");
    let status = res.status().as_u16();
    let body = res.text().await.unwrap();
    assert!(
        !body.contains("Sign out"),
        "the stored hash must not sign anyone in (status {status})"
    );

    let csrf = app.csrf_token("/home").await;
    let res = app
        .post("/auth/logout")
        .header("x-csrf-token", &csrf)
        .form(&[("_csrf", csrf.as_str())])
        .send()
        .await
        .expect("POST /auth/logout");
    assert_eq!(res.status().as_u16(), 303);
    assert_eq!(
        session_rows(&app.db, &stored).await,
        0,
        "logout deletes the row"
    );
}

/// S01: `auth.password_login`, `auth.registration` and `auth.sso` turn the
/// sign-in routes off. The GET pages still render (an app may override their
/// templates); the default templates hide what is off.
#[tokio::test]
async fn sign_in_routes_can_be_turned_off() {
    let Some(app) = TestApp::spawn_with(|config| {
        config
            .with_override("auth.password_login", false)
            .and_then(|config| config.with_override("auth.registration", false))
            .and_then(|config| config.with_override("auth.sso", false))
            .expect("override auth config")
    })
    .await
    else {
        eprintln!("skipping sign_in_routes_can_be_turned_off: no test database");
        return;
    };

    let login = app
        .get("/auth/login")
        .send()
        .await
        .expect("GET /auth/login");
    assert_eq!(login.status().as_u16(), 200);
    let login = login.text().await.unwrap();
    assert!(
        !login.contains(r#"action="/auth/login""#),
        "password form shown"
    );
    assert!(
        !login.contains(r#"href="/auth/register"#),
        "register link shown"
    );
    assert!(login.contains("Sign-in is not available here."));

    let register = app
        .get("/auth/register")
        .send()
        .await
        .expect("GET /auth/register");
    assert_eq!(register.status().as_u16(), 200);
    let register = register.text().await.unwrap();
    assert!(
        !register.contains(r#"action="/auth/register""#),
        "register form shown"
    );
    assert!(register.contains("Registration is closed."));

    let csrf = app.csrf_token("/auth/login").await;
    let res = app
        .post("/auth/login")
        .header("x-csrf-token", &csrf)
        .form(&[
            ("email", "nobody@test.local"),
            ("password", "supersecret123"),
        ])
        .send()
        .await
        .expect("POST /auth/login");
    assert_eq!(res.status().as_u16(), 404, "POST /auth/login");
    assert_eq!(
        res.text().await.unwrap(),
        "",
        "POST /auth/login: the same empty 404 as a missing route"
    );

    let res = app
        .post("/auth/register")
        .header("x-csrf-token", &csrf)
        .form(&[
            ("name", "Nobody"),
            ("email", "nobody@test.local"),
            ("password", "supersecret123"),
            ("password_confirmation", "supersecret123"),
        ])
        .send()
        .await
        .expect("POST /auth/register");
    assert_eq!(res.status().as_u16(), 404, "POST /auth/register");
    assert_eq!(
        res.text().await.unwrap(),
        "",
        "POST /auth/register: the same empty 404 as a missing route"
    );

    for path in [
        "/auth/sso/acme/start",
        "/auth/sso/acme/callback?code=c&state=s",
    ] {
        let res = app.get(path).send().await.expect("GET sso");
        assert_eq!(res.status().as_u16(), 404, "GET {path}");
    }
}

/// S01 migration on the test backend, against a temporary `auth_sessions`
/// that shadows the real one inside a rolled-back transaction. Postgres hashes
/// the rows in the old token format and leaves an already hashed row alone;
/// SQLite has no SHA-256 and drops every session.
#[tokio::test]
async fn session_hash_migration_converts_old_rows() {
    let app = app_or_skip!("session_hash_migration_converts_old_rows");
    let backend = app.db.get_database_backend();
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

    let txn = app.db.begin().await.expect("begin");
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
