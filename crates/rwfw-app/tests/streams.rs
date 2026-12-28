//! R23: the live pages with real sessions, from mod-auth: the logout stops the streams of that
//! session only, a change of access stops the streams it denies, and an expired session stops
//! at the periodic check. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use std::time::Duration;

use axum::Router;
use rwfw_core::app::RwfwApp;
use rwfw_core::auth::SESSION_COOKIE;
use rwfw_core::config::AppConfig;
use rwfw_core::sql::sql;
use rwfw_core::streams::{Listen, rules};
use rwfw_core::testing::{TestApp, TestStream, UserFactory};
use sea_orm::TransactionTrait;

/// The dogfood with two channels of its own.
async fn build(config: AppConfig) -> anyhow::Result<Router> {
    let mut app = RwfwApp::new(config)
        .web_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web"))
        .template_embed(rwfw_app::embed::template_embed())
        .asset_embed(rwfw_app::embed::asset_embed());
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.channels(|c| {
        c.channel("members.board", rules::authenticated);
        c.channel("admin.board", rules::can("admin.view"));
        c.channel("open.board", rules::anyone);
        c.channel("signed.board", |l: Listen| async move {
            Ok(l.signed_in().is_some())
        });
    })
    .build()
    .await
}

async fn opened(app: &TestApp, token: &str) -> TestStream {
    let mut stream = app.stream(&[token]).open().await;
    stream.wait_for("rwfw-open").await;
    stream
}

#[rwfw_macros::test]
async fn signing_out_stops_that_sessions_pages_only() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = UserFactory::new().create(&app).await;
    let token = app.channel_token("members.board", &[], Some(user.id));

    app.sign_in(user.id).await;
    let phone = app.cookie(SESSION_COOKIE).unwrap();
    let mut on_phone = opened(&app, &token).await;
    app.sign_in(user.id).await;
    let mut on_desktop = opened(&app, &token).await;

    // The phone signs out: its page goes to the GET (the login) and stops.
    app.set_cookie(SESSION_COOKIE, &phone);
    app.sign_out().await;
    on_phone.assert_refresh().await;
    on_phone.assert_stopped("signed_out").await;
    // The desktop's session checked again and stays.
    on_desktop.assert_quiet(Duration::from_secs(3)).await;
}

#[rwfw_macros::test]
async fn the_rules_see_the_sessions_user() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = UserFactory::new().create(&app).await;
    // Without a session, a members' channel is denied.
    let token = app.channel_token("members.board", &[], None);
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("denied")
        .await;

    app.sign_in(user.id).await;
    let token = app.channel_token("admin.board", &[], Some(user.id));
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("denied")
        .await;
    let token = app.channel_token("members.board", &[], Some(user.id));
    opened(&app, &token).await;
}

#[rwfw_macros::test]
async fn a_change_of_access_stops_the_page() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let admin = app.sign_in_admin().await;
    let token = app.channel_token("admin.board", &[], Some(admin));
    let mut stream = opened(&app, &token).await;

    sql!("DELETE FROM auth_user_roles WHERE user_id = {admin}")
        .execute(app.db())
        .await
        .unwrap();
    rwfw_core::streams::recheck_user(&app.state().bus, app.db(), admin)
        .await
        .unwrap();
    stream.assert_refresh().await;
    stream.assert_stopped("denied").await;
}

#[rwfw_macros::test]
async fn an_expired_session_stops_at_the_periodic_check() {
    let app = TestApp::builder()
        .config("streams.recheck_secs", 1)
        .boot(build, rwfw_app::run_migrations)
        .await;
    let user = UserFactory::new().create(&app).await;
    app.sign_in(user.id).await;
    let token = app.channel_token("members.board", &[], Some(user.id));
    let mut stream = opened(&app, &token).await;
    // The stream runs on the app's clock: past the session's day, the check finds it gone.
    app.travel(chrono::Duration::days(2));
    stream.assert_refresh().await;
    stream.assert_stopped("signed_out").await;
}

#[rwfw_macros::test]
async fn the_logout_publishes_signed_out() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = UserFactory::new().create(&app).await;
    app.sign_in(user.id).await;
    let bus = app.bus().await;
    app.post("/auth/logout")
        .send()
        .await
        .assert_redirect("/auth/login");
    let message = bus.wait_for("auth.signed_out").await;
    assert_eq!(message.id(), user.id.to_string());
}

#[rwfw_macros::test]
async fn a_pending_user_listens_where_the_rule_lets_it() {
    let app = TestApp::builder()
        .config("auth.email_confirmation", "required")
        .boot(build, rwfw_app::run_migrations)
        .await;
    let user = UserFactory::new().unverified().create(&app).await;
    app.sign_in(user.id).await;
    // The token carries the pending user's id, as the page signs it: no signed_out.
    for channel in ["open.board", "signed.board"] {
        let token = app.channel_token(channel, &[], Some(user.id));
        opened(&app, &token).await;
    }
    let token = app.channel_token("members.board", &[], Some(user.id));
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("denied")
        .await;
}

/// The two halves of a sign-in with a second factor (`docs/SECOND_FACTOR.md`): nobody, for the
/// rules, even for one that lets a pending user in.
#[rwfw_macros::test]
async fn who_owes_the_second_step_listens_as_nobody() {
    let app = TestApp::builder()
        .config("auth.second_factor.enabled", true)
        .config("auth.second_factor.required_roles", vec!["admin"])
        .boot(build, rwfw_app::run_migrations)
        .await;
    // Owes the code: the session has no user, and the page is signed as one without a sign-in.
    let ana = UserFactory::new()
        .email("ana@example.com")
        .create(&app)
        .await;
    app.second_factor(ana.id).await;
    login(&app, "ana@example.com").await;
    let as_ana = app.channel_token("members.board", &[], Some(ana.id));
    stopped(&app, &as_ana, "signed_out").await;
    for (channel, opens) in [
        ("open.board", true),
        ("signed.board", false),
        ("members.board", false),
    ] {
        let token = app.channel_token(channel, &[], None);
        match opens {
            true => drop(opened(&app, &token).await),
            false => stopped(&app, &token, "denied").await,
        }
    }
    // Owes the setup: the session has its user.
    let bia = UserFactory::new()
        .email("bia@example.com")
        .create(&app)
        .await;
    login(&app, "bia@example.com").await;
    let token = app.channel_token("members.board", &[], Some(bia.id));
    let mut open_before = opened(&app, &token).await;
    rwfw_core::auth::ensure_role(app.db(), "admin", "")
        .await
        .unwrap();
    rwfw_core::auth::assign_role(app.db(), bia.id, "admin")
        .await
        .unwrap();
    rwfw_core::streams::recheck_user(&app.state().bus, app.db(), bia.id)
        .await
        .unwrap();
    open_before.assert_refresh().await;
    open_before.assert_stopped("denied").await;
    for channel in ["signed.board", "members.board"] {
        let token = app.channel_token(channel, &[], Some(bia.id));
        stopped(&app, &token, "denied").await;
    }
}

/// R40: the open page of a blocked person stops, and the session they get next listens as nobody.
#[rwfw_macros::test]
async fn a_block_stops_the_open_page() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let ana = UserFactory::new()
        .email("ana@example.com")
        .create(&app)
        .await;
    login(&app, "ana@example.com").await;
    let as_ana = app.channel_token("members.board", &[], Some(ana.id));
    let mut stream = opened(&app, &as_ana).await;

    let txn = app.db().begin().await.unwrap();
    let block = mod_auth::accounts::Block::by("bruno", "a disputed charge");
    mod_auth::accounts::block(app.state(), &txn, ana.id, block)
        .await
        .unwrap();
    txn.commit().await.unwrap();
    stream.assert_refresh().await;
    stream.assert_stopped("signed_out").await;

    login(&app, "ana@example.com").await;
    stopped(&app, &as_ana, "signed_out").await;
    let as_nobody = app.channel_token("members.board", &[], None);
    stopped(&app, &as_nobody, "denied").await;
}

async fn login(app: &TestApp, email: &str) {
    app.remove_cookie(SESSION_COOKIE);
    app.post("/auth/login")
        .form(&[("email", email), ("password", "password")])
        .await
        .assert_redirect("/home");
}

async fn stopped(app: &TestApp, token: &str, why: &str) {
    app.stream(&[token]).open().await.assert_stopped(why).await;
}
