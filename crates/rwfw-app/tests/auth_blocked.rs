//! R40: a blocked account comes in by no door, what it had open stops, and it comes back as it was.
//! The API keys are in `demo_keys.rs`, the guests in `auth_guests.rs`, the live pages in
//! `streams.rs`, the commands in `auth_commands.rs` and the notifications in the core.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

#[path = "common/race.rs"]
mod race;

mod idp;

use idp::{Idp, key, with_idp};
use mod_auth::accounts::{self, Block, BlockError};
use mod_auth::entry::{self, Method};
use mod_auth::links::{self, LinkError};
use rwfw_core::auth::{SESSION_COOKIE, session_token_hash};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, TestUser, UserFactory};
use sea_orm::TransactionTrait;
use uuid::Uuid;

const EMAIL: &str = "ana@example.com";
const NOBODY: &str = "nobody@example.com";
const PASSWORD: &str = "supersecret123";
const BLOCKED: &str = "/auth/blocked";
const WHO: &str = "marina@example.test";
const WHY: &str = "a disputed charge";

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
        .config("auth.invites", true)
}

async fn on() -> TestApp {
    boot_with(builder()).await
}

async fn ana(app: &TestApp) -> TestUser {
    UserFactory::new()
        .name("Ana")
        .email(EMAIL)
        .password(PASSWORD)
        .create(app)
        .await
}

async fn block(app: &TestApp, user: Uuid) -> Result<bool, BlockError> {
    let txn = app.db().begin().await.unwrap();
    let done = accounts::block(app.state(), &txn, user, Block::by(WHO, WHY)).await?;
    txn.commit().await.unwrap();
    Ok(done)
}

async fn unblock(app: &TestApp, user: Uuid) -> bool {
    let txn = app.db().begin().await.unwrap();
    let done = accounts::unblock(&txn, user, WHO).await.unwrap();
    txn.commit().await.unwrap();
    done
}

async fn sign_in(app: &TestApp, email: &str, password: &str) -> TestResponse {
    app.post("/auth/login")
        .from("/auth/login")
        .form(&[("email", email), ("password", password)])
        .await
}

fn location(response: &TestResponse) -> &str {
    response.header("location").unwrap_or_default()
}

/// The session in the jar opens the page of the block, and nothing else.
async fn sees_the_block(app: &TestApp, door: &str) {
    for page in ["/home", "/auth/login"] {
        let page = app.get(page).await;
        assert!(location(&page).starts_with(BLOCKED), "{door}: {page:?}");
    }
    app.get("/home")
        .accept_json()
        .await
        .assert_status(403)
        .assert_see("account_blocked");
    // The pages of the account that a sign-in in two steps leaves open.
    for page in ["/auth/second-factor", "/auth/confirm"] {
        app.get(page).await.assert_redirect(BLOCKED);
    }
    let token = app.cookie(SESSION_COOKIE).unwrap();
    let found = rwfw_core::auth::find_current_user(app.db(), &token).await;
    assert!(found.unwrap().is_none(), "{door}");
    app.get(BLOCKED)
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store")
        .assert_see_text("Your account is blocked")
        .assert_dont_see(WHO)
        .assert_dont_see(WHY);
}

/// The session in the jar is nobody's, not even a blocked person's.
async fn signed_out(app: &TestApp) {
    let page = app.get("/demo/projects").await;
    assert!(location(&page).starts_with("/auth/login"), "{page:?}");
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

/// Every way in leaves a session that opens the page of the block alone, an app's own and a bare
/// INSERT included, whether or not the account has a second factor.
#[rwfw_macros::test]
async fn no_door_lets_a_blocked_account_in() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot_with(with_idp(&idp, builder())).await;
    let ana = ana(&app).await;
    by_provider(&app, &idp).await.assert_redirect("/home");
    for second_factor in [false, true] {
        if second_factor {
            app.second_factor(ana.id).await;
        }
        block(&app, ana.id).await.unwrap();
        for door in ["password", "sso", "enter", "create_session", "insert"] {
            app.remove_cookie(SESSION_COOKIE);
            match door {
                "password" => {
                    sign_in(&app, EMAIL, PASSWORD)
                        .await
                        .assert_redirect("/home");
                }
                "sso" => {
                    by_provider(&app, &idp).await.assert_redirect("/home");
                }
                "enter" => {
                    let token = entry::enter(app.state(), app.db(), ana.id, Method::Password)
                        .await
                        .unwrap();
                    app.set_cookie(SESSION_COOKIE, &token);
                }
                "create_session" => {
                    let token =
                        rwfw_core::auth::create_session(app.db(), ana.id, 86_400, None, None)
                            .await
                            .unwrap();
                    app.set_cookie(SESSION_COOKIE, &token);
                }
                _ => {
                    let (id, hash) = (ana.id, session_token_hash("by-hand"));
                    let expires = Sql::time(app.now() + chrono::Duration::days(1));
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
            }
            sees_the_block(&app, &format!("{door}, second factor: {second_factor}")).await;
        }
        assert!(unblock(&app, ana.id).await);
    }
}

/// Who does not know the password learns nothing, and no mail goes out.
#[rwfw_macros::test(app = on)]
async fn the_block_shows_only_to_who_proves_the_account(app: TestApp) {
    let ana = ana(&app).await;
    block(&app, ana.id).await.unwrap();
    let mut answers = Vec::new();
    for email in [EMAIL, NOBODY] {
        sign_in(&app, email, "not-the-password")
            .await
            .assert_errors(&["email"]);
        let mut answer = Vec::new();
        for page in ["/auth/password/forgot", "/auth/link"] {
            let response = app.post(page).from(page).form(&[("email", email)]).await;
            answer.push((response.status(), location(&response).to_string()));
        }
        answers.push(answer);
    }
    assert_eq!(answers[0], answers[1]);
    app.jobs().drain().await.assert_all_completed();
    app.mail().assert_nothing_sent();
    app.assert_database_count("auth_tokens", 0).await;

    // Nor by the app's own functions.
    let refused = [
        links::send_password_reset(app.state(), app.db(), ana.id).await,
        links::send_invite(app.state(), app.db(), ana.id).await,
    ];
    for refused in refused {
        assert!(matches!(refused, Err(LinkError::Blocked)), "{refused:?}");
    }
    // Nobody is blocked here: the page has nothing to say.
    app.get(BLOCKED).await.assert_redirect("/home");
}

/// A door of the app's own, which issues a token and makes no session.
#[rwfw_macros::test(app = on)]
async fn a_door_of_the_app_hears_of_the_block(app: TestApp) {
    use mod_auth::strategies::local::LocalAuthStrategy;
    use mod_auth::use_cases::login_user::{LoginUserInput, LoginUserUseCase};
    let ana = ana(&app).await;
    let enter = async |password: &str| {
        let input = LoginUserInput {
            email: EMAIL.into(),
            password: password.into(),
            return_to: None,
        };
        LoginUserUseCase
            .execute(&LocalAuthStrategy::new(), app.db(), input)
            .await
            .map(|person| person.user_id)
            .map_err(|error| error.code().to_string())
    };
    assert_eq!(enter(PASSWORD).await, Ok(ana.id));
    let wrong = enter("not this one").await;
    block(&app, ana.id).await.unwrap();
    assert_eq!(enter(PASSWORD).await, Err("account_blocked".into()));
    // Who does not have the password does not learn of it.
    assert_eq!(enter("not this one").await, wrong);
}

/// The support takes the second factor out during the block: no mail goes, and a link of before does
/// not come back to life with the account.
#[rwfw_macros::test(app = on)]
async fn no_link_is_born_during_the_block(app: TestApp) {
    use mod_auth::second_factor::{self, Reset};
    let ana = ana(&app).await;
    app.second_factor(ana.id).await;
    app.jobs().drain().await.assert_all_completed();
    let before = app.mail().sent().len();
    block(&app, ana.id).await.unwrap();
    let txn = app.db().begin().await.unwrap();
    let reset = Reset::by(WHO, "lost the phone");
    second_factor::reset(app.state(), &txn, ana.id, reset)
        .await
        .unwrap();
    txn.commit().await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(app.mail().sent().len(), before);

    // One that got there another way opens nothing, and goes with the block.
    let txn = app.db().begin().await.unwrap();
    let link = mod_auth::tokens::issue(
        &txn,
        mod_auth::tokens::Purpose::PasswordReset,
        Some(ana.id),
        EMAIL,
        None,
        3_600,
    )
    .await
    .unwrap();
    txn.commit().await.unwrap();
    let page = format!("/auth/password/reset/{}", link.token);
    let refused = app.get(&page).await.status();
    assert!(unblock(&app, ana.id).await);
    assert_eq!(app.get(&page).await.status(), refused);
    let id = ana.id;
    let left = sql!("SELECT 1 AS one FROM auth_tokens WHERE user_id = {id}")
        .optional(app.db())
        .await
        .unwrap();
    assert!(left.is_none());
}

#[rwfw_macros::test(app = on)]
async fn a_blocked_person_signs_out(app: TestApp) {
    let ana = ana(&app).await;
    block(&app, ana.id).await.unwrap();
    sign_in(&app, EMAIL, PASSWORD).await;
    app.get(BLOCKED)
        .await
        .assert_select("form[action='/auth/logout']");
    app.post("/auth/logout")
        .await
        .assert_redirect("/auth/login");
    app.assert_database_count("auth_sessions", 0).await;
    signed_out(&app).await;
}

// --- blocking -----------------------------------------------------------------------------------

#[rwfw_macros::test(app = on)]
async fn blocking_ends_what_is_open(app: TestApp) {
    let ana = UserFactory::new()
        .email(EMAIL)
        .password(PASSWORD)
        .permission("jobs.view")
        .create(&app)
        .await;
    let allowed = async || {
        let by_id = rwfw_core::auth::find_user_by_id(app.db(), ana.id).await;
        let can = rwfw_core::auth::user_has_permission(app.db(), ana.id, "jobs.view").await;
        (by_id.unwrap().is_some(), can.unwrap())
    };
    app.post("/auth/password/forgot")
        .form(&[("email", EMAIL)])
        .await;
    app.jobs().drain().await.assert_all_completed();
    let link = app
        .mail()
        .last_to(EMAIL)
        .link_containing("/auth/password/reset/")
        .unwrap()
        .to_string();
    sign_in(&app, EMAIL, PASSWORD).await;
    app.get("/home").await.assert_ok();
    assert_eq!(allowed().await, (true, true));

    assert!(block(&app, ana.id).await.unwrap());
    signed_out(&app).await;
    assert_eq!(allowed().await, (false, false));
    for table in ["auth_sessions", "auth_tokens"] {
        app.assert_database_count(table, 0).await;
    }
    let path = &link[link.find("/auth/").unwrap()..];
    app.get(path).await.assert_not_found();

    // Again: who did it first, and why, stay.
    let txn = app.db().begin().await.unwrap();
    let again = Block::by("someone else", "another reason");
    let again = accounts::block(app.state(), &txn, ana.id, again).await;
    txn.commit().await.unwrap();
    assert!(!again.unwrap());
    let id = ana.id;
    let row = sql!("SELECT blocked_by, blocked_reason FROM auth_users WHERE id = {id}")
        .one(app.db())
        .await
        .unwrap();
    let kept: (String, String) = (
        row.try_get("", "blocked_by").unwrap(),
        row.try_get("", "blocked_reason").unwrap(),
    );
    assert_eq!(kept, (WHO.to_string(), WHY.to_string()));
}

#[rwfw_macros::test(app = on)]
async fn a_block_says_who_and_why(app: TestApp) {
    let ana = ana(&app).await;
    for (who, why) in [("", WHY), (WHO, " \n")] {
        let error = accounts::block(app.state(), app.db(), ana.id, Block::by(who, why))
            .await
            .unwrap_err();
        assert!(matches!(error, BlockError::NoReason), "{error:?}");
    }
    let error = accounts::unblock(app.db(), ana.id, " ").await.unwrap_err();
    assert!(matches!(error, BlockError::NoReason), "{error:?}");
    let error = block(&app, Uuid::new_v4()).await.unwrap_err();
    assert!(matches!(error, BlockError::NoAccount), "{error:?}");
    sign_in(&app, EMAIL, PASSWORD).await;
    app.get("/home").await.assert_ok();
}

#[rwfw_macros::test(app = on)]
async fn the_last_admin_is_not_blocked(app: TestApp) {
    let ana = UserFactory::new().admin().create(&app).await;
    let error = block(&app, ana.id).await.unwrap_err();
    assert!(matches!(error, BlockError::LastAdmin), "{error:?}");
    let bia = UserFactory::new().admin().create(&app).await;
    assert!(block(&app, ana.id).await.unwrap());
    // A blocked admin does not count, and blocking it again changes nothing.
    let error = block(&app, bia.id).await.unwrap_err();
    assert!(matches!(error, BlockError::LastAdmin), "{error:?}");
    assert!(!block(&app, ana.id).await.unwrap());
}

/// Two admins block each other at once: one of them stays.
#[rwfw_macros::test(app = on)]
async fn on_postgres_two_admins_do_not_block_each_other(app: TestApp) {
    if !race::postgres(&app) {
        return;
    }
    let ana = UserFactory::new().admin().create(&app).await;
    let bia = UserFactory::new().admin().create(&app).await;
    // On the app's pool: the test's own has room for the second block and the look at who waits.
    let txn = app.state().db.begin().await.unwrap();
    accounts::block(app.state(), &txn, bia.id, Block::by(WHO, WHY))
        .await
        .unwrap();
    let first = async {
        race::someone_waits(&app).await;
        txn.commit().await.unwrap();
    };
    let (second, ()) = tokio::join!(block(&app, ana.id), first);
    let error = second.unwrap_err();
    assert!(matches!(error, BlockError::LastAdmin), "{error:?}");
}

/// A sign-in that waits for the block finds the account blocked.
#[rwfw_macros::test(app = on)]
async fn on_postgres_a_sign_in_during_the_block_opens_nothing(app: TestApp) {
    if !race::postgres(&app) {
        return;
    }
    let ana = ana(&app).await;
    let txn = app.db().begin().await.unwrap();
    accounts::block(app.state(), &txn, ana.id, Block::by(WHO, WHY))
        .await
        .unwrap();
    let blocking = async {
        race::someone_waits(&app).await;
        txn.commit().await.unwrap();
    };
    let (response, ()) = tokio::join!(sign_in(&app, EMAIL, PASSWORD), blocking);
    response.assert_redirect("/home");
    sees_the_block(&app, "a sign-in during the block").await;
}

// --- letting back -------------------------------------------------------------------------------

#[rwfw_macros::test(app = on)]
async fn unblocking_brings_the_account_back_as_it_was(app: TestApp) {
    let ana = ana(&app).await;
    let phone = app.second_factor(ana.id).await;
    assert!(!unblock(&app, ana.id).await, "nobody blocked it");
    block(&app, ana.id).await.unwrap();
    // Someone with the password, meanwhile.
    sign_in(&app, EMAIL, PASSWORD).await;
    let meanwhile = app.cookie(SESSION_COOKIE).unwrap();

    assert!(unblock(&app, ana.id).await);
    app.set_cookie(SESSION_COOKIE, &meanwhile);
    signed_out(&app).await;
    // The password and the second factor of before.
    app.remove_cookie(SESSION_COOKIE);
    sign_in(&app, EMAIL, PASSWORD).await;
    app.post("/auth/second-factor/code")
        .form(&[("one_time_code", phone.code())])
        .await
        .assert_redirect("/home");
    app.get("/home").await.assert_ok();
    let id = ana.id;
    let row = sql!(
        "SELECT 1 AS clean FROM auth_users WHERE id = {id} AND blocked_at IS NULL \
         AND blocked_by IS NULL AND blocked_reason IS NULL"
    )
    .optional(app.db())
    .await
    .unwrap();
    assert!(row.is_some());
}
