//! R34, part 2: the flow of a guest, from `guests::invite` to the marked page. The app is the demo's
//! plus a module of its own with quotes, whose form is under `.guests()`.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

#[path = "common/race.rs"]
mod race;

use std::future::IntoFuture;
use std::sync::Mutex;

use axum::Router;
use axum::extract::Path;
use axum::http::Method;
use axum::http::header::SET_COOKIE;
use axum::routing::get;
use chrono::Duration;
use mod_auth::accounts;
use mod_auth::guests::{self, GuestError, GuestInvite};
use mod_auth::mail::GuestInvite as InviteMail;
use mod_auth::tokens::{self, Purpose};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::{CurrentUser, SESSION_COOKIE};
use rwfw_core::authz::guests::{cookie_name, store};
use rwfw_core::authz::{self, Authz, Grant, Guests, Load, Memberships, Policy, Resource};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::mail::{
    Address, Envelope, MailContext, MailError, MailFault, Mailable, Value, context, mailable,
};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::ScopedDb;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, TestUser, UserFactory};
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

const ANA: &str = "ana@example.com";
const BIA: &str = "bia@example.com";
const BOB: &str = "bob@example.com";
const PASSWORD: &str = "supersecret123";

// --- the app ---------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
enum QuoteRole {
    Filler,
    Viewer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
enum QuoteAction {
    View,
    Fill,
}

struct Quote {
    id: Uuid,
    created_by: Uuid,
}

impl Resource for Quote {
    const KIND: &'static str = "gt_quote";
    const TABLE: &'static str = "gt_quotes";
    type Id = Uuid;
    fn id(&self) -> Uuid {
        self.id
    }
}

impl Policy for Quote {
    type Root = Self;
    type Role = QuoteRole;
    type Action = QuoteAction;
    const VIEW: QuoteAction = QuoteAction::View;

    fn allows(role: QuoteRole, action: QuoteAction) -> bool {
        match action {
            QuoteAction::View => true,
            QuoteAction::Fill => role == QuoteRole::Filler,
        }
    }
}

impl Load for Quote {
    async fn load(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Quote>, AppError> {
        let row = sql!("SELECT created_by FROM gt_quotes WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row
            .map(|row| {
                Ok::<_, sea_orm::DbErr>(Quote {
                    id,
                    created_by: row.try_get("", "created_by")?,
                })
            })
            .transpose()?)
    }
}

async fn form(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<String, AppError> {
    let quote = authz.find::<Quote>(&db, id, QuoteAction::View).await?;
    Ok(format!("quote {} by {}", quote.id, quote.created_by))
}

async fn fill(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<String, AppError> {
    authz.find::<Quote>(&db, id, QuoteAction::Fill).await?;
    sql!("UPDATE gt_quotes SET filled = filled + 1 WHERE id = {id}")
        .execute(&db)
        .await?;
    Ok("filled".to_string())
}

async fn mine(user: CurrentUser) -> String {
    user.email
}

const POSTGRES: &str = "
CREATE TABLE gt_quotes (id UUID PRIMARY KEY, created_by UUID NOT NULL,
    filled INTEGER NOT NULL DEFAULT 0);
";

const SQLITE: &str = "
CREATE TABLE gt_quotes (id BLOB PRIMARY KEY NOT NULL, created_by BLOB NOT NULL,
    filled INTEGER NOT NULL DEFAULT 0);
";

struct Quotes;

#[async_trait::async_trait]
impl Module for Quotes {
    fn name(&self) -> &str {
        "quotes"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/mine", get(mine))
            .route("/{id}/form", get(form).post(fill))
            .guests()
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612250501",
            "create_gt_quotes",
            POSTGRES,
            SQLITE,
        )]
    }
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    let mut app = RwfwApp::new(config)
        .web_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web"))
        .template_embed(rwfw_app::embed::template_embed())
        .locale_embed(rwfw_app::embed::locale_embed())
        .asset_embed(rwfw_app::embed::asset_embed())
        .module(Box::new(Quotes))
        .resource::<Quote>(Memberships::framework());
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    mod_demo::projects::resources(app).build().await
}

async fn migrate(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let mut modules = rwfw_app::registered_modules();
    modules.push(Box::new(Quotes));
    run_pending_migrations(&db, &modules).await
}

// --- a mail of the app with the guest's link -------------------------------------------------

/// The links `Reminder::context` made, by grant.
static REMINDED: Mutex<Vec<(Uuid, String)>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Reminder {
    to: Address,
    grant: Uuid,
}

/// It borrows the text of the sign-in link: the test has no template of its own.
#[mailable(
    name = "quotes.reminder",
    template = "auth/mail/login_link",
    unscoped = "the guests' tables belong to no tenant"
)]
impl Mailable for Reminder {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("A reminder")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let link = guests::link(ctx, self.grant).await?;
        REMINDED.lock().unwrap().push((self.grant, link.clone()));
        Ok(context! { link, works_for => "3 days" })
    }

    fn preview() -> Self {
        Reminder {
            to: Address::parse("ana@example.com").expect("a valid address"),
            grant: Uuid::nil(),
        }
    }
}

// --- helpers ---------------------------------------------------------------------------------

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder.boot(build, migrate).await
}

fn with_guests() -> TestAppBuilder {
    TestApp::builder().config("auth.guests", true)
}

async fn guest_app() -> TestApp {
    boot_with(with_guests()).await
}

async fn guest_app_with_resets() -> TestApp {
    boot_with(with_guests().config("auth.password_reset", true)).await
}

async fn short_access() -> TestApp {
    boot_with(with_guests().config("auth.guest_session_ttl", 3600)).await
}

async fn two_per_inviter() -> TestApp {
    boot_with(with_guests().config("auth.guest_links_per_inviter", 2)).await
}

async fn portuguese() -> TestApp {
    boot_with(with_guests().config("app.locale", "pt-BR")).await
}

async fn guests_off() -> TestApp {
    boot_with(TestApp::builder()).await
}

async fn quote(app: &TestApp) -> Quote {
    let (id, created_by) = (Uuid::new_v4(), Uuid::new_v4());
    sql!("INSERT INTO gt_quotes (id, created_by) VALUES ({id}, {created_by})")
        .execute(app.db())
        .await
        .unwrap();
    Quote { id, created_by }
}

fn page_of(quote: &Quote) -> String {
    format!("/quotes/{}/form", quote.id)
}

/// The terms of an invite, without its end.
fn endless(quote: &Quote, email: &str) -> GuestInvite {
    GuestInvite::new(quote, QuoteRole::Filler, email)
        .title("Quote 42")
        .opens(page_of(quote))
}

fn terms(app: &TestApp, quote: &Quote, email: &str) -> GuestInvite {
    endless(quote, email).expires_at(app.now() + Duration::days(30))
}

/// Invite and send the mail.
async fn invite(app: &TestApp, invite: GuestInvite) -> Grant {
    let grant = guests::invite(app.state(), app.db(), invite).await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    grant
}

async fn resend(app: &TestApp, grant: &Grant) {
    guests::resend(app.state(), app.db(), grant.id)
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
}

async fn refused(app: &TestApp, invite: GuestInvite) -> GuestError {
    guests::invite(app.state(), app.db(), invite)
        .await
        .unwrap_err()
}

/// The path of the guest's link in the last mail to `email`.
fn link_in(app: &TestApp, email: &str) -> String {
    let link = app
        .mail()
        .last_to(email)
        .link_containing("/auth/guest/")
        .expect("a guest's link in the mail");
    link[link.find("/auth/guest/").unwrap()..].to_string()
}

fn mails(app: &TestApp) -> usize {
    app.mail().sent().len()
}

async fn open(app: &TestApp, path: &str) -> TestResponse {
    app.post(path).form(&[("_back", path)]).await
}

async fn again(app: &TestApp, path: &str) -> TestResponse {
    app.post(&format!("{path}/again"))
        .form(&[("_back", path)])
        .await
}

fn guest_cookie(app: &TestApp) -> Option<String> {
    app.cookie(cookie_name(app.config()))
}

/// Whether the answer gives the guest's cookie.
fn sets_the_guest(app: &TestApp, answer: &TestResponse) -> bool {
    let prefix = format!("{}=", cookie_name(app.config()));
    answer
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.starts_with(&prefix))
}

/// Another browser: one that opened no link.
fn forget_browser(app: &TestApp) {
    app.remove_cookie(cookie_name(app.config()));
}

/// The answer sends to the guests' page.
fn assert_door(response: TestResponse) {
    let response = response.assert_status(303);
    let location = response.header("location").unwrap_or_default();
    assert!(
        location.starts_with("/auth/guest?return_to="),
        "{location:?}"
    );
}

async fn rows(app: &TestApp, query: Sql) -> usize {
    query.all(app.db()).await.unwrap().len()
}

async fn unused_links(app: &TestApp) -> usize {
    rows(
        app,
        sql!("SELECT token_hash FROM rwfw_grant_links WHERE used_at IS NULL"),
    )
    .await
}

async fn user(app: &TestApp, email: &str) -> TestUser {
    UserFactory::new()
        .email(email)
        .password(PASSWORD)
        .create(app)
        .await
}

// --- opening ---------------------------------------------------------------------------------

#[rwfw_macros::test(app = guest_app)]
async fn the_link_of_the_mail_opens_the_marked_page_only_by_its_post(app: TestApp) {
    let quote = quote(&app).await;
    invite(&app, terms(&app, &quote, ANA)).await;
    assert_eq!(mails(&app), 1);
    assert_eq!(app.mail().last_to(ANA).mailable(), InviteMail::NAME);
    let path = link_in(&app, ANA);

    for _ in 0..10 {
        app.get(&path)
            .await
            .assert_ok()
            .assert_see_text("Quote 42")
            .assert_see_text(ANA);
        app.request(Method::HEAD, &path).await.assert_ok();
    }
    assert_eq!(unused_links(&app).await, 1);
    app.assert_database_count("rwfw_grant_links", 1).await;
    app.assert_database_count("rwfw_guest_sessions", 0).await;
    assert!(guest_cookie(&app).is_none());

    let opened = open(&app, &path).await.assert_redirect(&page_of(&quote));
    let prefix = format!("{}=", cookie_name(app.config()));
    let cookie = opened
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&prefix))
        .expect("the guest's cookie")
        .to_string();
    assert!(cookie.contains("; HttpOnly"), "{cookie}");
    assert!(cookie.contains("; SameSite=Lax"), "{cookie}");

    app.get(&page_of(&quote))
        .await
        .assert_ok()
        .assert_see(&format!("quote {} by {}", quote.id, quote.created_by))
        .assert_header("cache-control", "private, no-store");
    app.post(&page_of(&quote)).await.assert_ok();
    app.assert_database_has("gt_quotes", json!({ "filled": 1 }))
        .await;
    app.assert_database_count("auth_sessions", 0).await;
}

#[rwfw_macros::test(app = guest_app)]
async fn a_second_post_of_a_link_opens_nothing(app: TestApp) {
    let quote = quote(&app).await;
    invite(&app, terms(&app, &quote, ANA)).await;
    let path = link_in(&app, ANA);
    open(&app, &path).await.assert_redirect(&page_of(&quote));
    forget_browser(&app);

    open(&app, &path)
        .await
        .assert_status(410)
        .assert_see_text("This link was used");
    assert!(guest_cookie(&app).is_none());
    assert_door(app.get(&page_of(&quote)).await);
    app.assert_database_count("rwfw_guest_sessions", 1).await;
}

#[rwfw_macros::test(app = guest_app)]
async fn posts_at_once_open_the_link_once(app: TestApp) {
    let quote = quote(&app).await;
    invite(&app, terms(&app, &quote, ANA)).await;
    let path = link_in(&app, ANA);
    let mut attempts = tokio::task::JoinSet::new();
    for _ in 0..10 {
        attempts.spawn(app.post(&path).form(&[("_back", &path)]).into_future());
    }
    // One of them gives the cookie. Another is a 410, or goes on with it when it was sent later.
    let mut opened = 0;
    while let Some(answer) = attempts.join_next().await {
        let answer = answer.unwrap();
        match answer.status().as_u16() {
            303 if sets_the_guest(&app, &answer) => opened += 1,
            303 | 410 => {}
            other => panic!("status {other}"),
        }
    }
    assert_eq!(opened, 1);
    app.assert_database_count("rwfw_guest_sessions", 1).await;
}

// --- a new link ------------------------------------------------------------------------------

#[rwfw_macros::test(app = guest_app)]
async fn a_used_link_mails_another_to_the_email_of_the_grant(app: TestApp) {
    let quote = quote(&app).await;
    invite(&app, terms(&app, &quote, ANA)).await;
    let path = link_in(&app, ANA);
    open(&app, &path).await.assert_redirect(&page_of(&quote));
    forget_browser(&app);
    app.get(&path)
        .await
        .assert_status(410)
        .assert_see_text("a***@example.com")
        .assert_dont_see(ANA);

    for sent in 2..=4 {
        again(&app, &path).await.assert_redirect(&path).assert_flash(
            "success",
            "We sent a new link to a***@example.com. If you asked a moment ago, use the last email.",
        );
        app.jobs().drain().await.assert_all_completed();
        assert_eq!(mails(&app), sent);
        app.travel(Duration::seconds(1));
    }
    assert_ne!(link_in(&app, ANA), path);
    assert_eq!(unused_links(&app).await, 3);

    app.post(&format!("{path}/again"))
        .accept_json()
        .form(&[("_back", &path)])
        .await
        .assert_status(429);
    app.jobs().drain().await;
    assert_eq!(mails(&app), 4);

    // With the hour's slots back the request passes, and three live links are enough. Not by
    // `travel`: on Postgres the limits read the database's clock.
    app.limits().reset_all().await;
    again(&app, &path).await.assert_redirect(&path);
    app.jobs().drain().await;
    assert_eq!(mails(&app), 4);
    assert_eq!(unused_links(&app).await, 3);

    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
}

/// Three links alive are the most also when two requests for another come at once: the second counts
/// after the first.
#[rwfw_macros::test(app = guest_app)]
async fn on_postgres_requests_for_a_link_at_once_are_counted_one_at_a_time(app: TestApp) {
    if !race::postgres(&app) {
        return;
    }
    let quote = quote(&app).await;
    let grant = invite(&app, terms(&app, &quote, ANA)).await;
    let path = link_in(&app, ANA);
    resend(&app, &grant).await;
    let txn = app.state().db.begin().await.unwrap();
    guests::resend(app.state(), &txn, grant.id).await.unwrap();
    let first = async {
        race::someone_waits(&app).await;
        txn.commit().await.unwrap();
    };
    let (second, ()) = tokio::join!(again(&app, &path), first);
    second.assert_redirect(&path);
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(mails(&app), 3);
    assert_eq!(unused_links(&app).await, 3);
}

/// A reset that closes an access while its browser opens another link: the new cookie does not get
/// the closed one back.
#[rwfw_macros::test(app = guest_app)]
async fn on_postgres_an_access_that_is_closing_does_not_come_along(app: TestApp) {
    if !race::postgres(&app) {
        return;
    }
    let (first, second) = (quote(&app).await, quote(&app).await);
    let closing = invite(&app, terms(&app, &first, ANA)).await;
    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&first));
    invite(&app, terms(&app, &second, ANA)).await;
    let link = link_in(&app, ANA);
    let txn = app.state().db.begin().await.unwrap();
    store::close(&txn, &[closing.id]).await.unwrap();
    let reset = async {
        race::someone_waits(&app).await;
        txn.commit().await.unwrap();
    };
    let (opened, ()) = tokio::join!(open(&app, &link), reset);
    opened.assert_redirect(&page_of(&second));
    app.get(&page_of(&second)).await.assert_ok();
    let old = app.get(&page_of(&first)).accept_json().await;
    assert_ne!(old.status().as_u16(), 200);
}

#[rwfw_macros::test(app = guest_app)]
async fn an_old_link_offers_another_until_the_grant_ends(app: TestApp) {
    let quote = quote(&app).await;
    let ana = terms(&app, &quote, ANA).expires_at(app.now() + Duration::days(60));
    invite(&app, ana).await;
    let old = link_in(&app, ANA);
    let revoked = invite(&app, terms(&app, &quote, BIA)).await;
    let gone = link_in(&app, BIA);

    app.travel(Duration::days(30) - Duration::hours(1));
    assert!(guests::revoke(app.db(), revoked.id).await.unwrap());
    app.get(&old)
        .await
        .assert_status(410)
        .assert_see_text("a***@example.com");
    again(&app, &old).await.assert_redirect(&old);
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(mails(&app), 3);

    app.travel(Duration::days(31));
    let invented = "/auth/guest/never-a-link-at-all";
    let mut answers = Vec::new();
    for path in [invented, gone.as_str(), old.as_str()] {
        let token = path.rsplit('/').next().unwrap();
        let shown = app.get(path).await.assert_not_found();
        let sent = open(&app, path).await.assert_not_found();
        let asked = again(&app, path).await.assert_not_found();
        answers.push([shown, sent, asked].map(|answer| answer.text().replace(token, "T")));
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0], answers[2]);
    app.jobs().drain().await;
    assert_eq!(mails(&app), 3);
}

#[rwfw_macros::test(app = guest_app)]
async fn a_browser_with_the_access_goes_on_without_spending_the_link(app: TestApp) {
    let quote = quote(&app).await;
    let grant = invite(&app, terms(&app, &quote, ANA)).await;
    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
    resend(&app, &grant).await;
    let second = link_in(&app, ANA);

    app.get(&second).await.assert_redirect(&page_of(&quote));
    app.get(&second)
        .accept_json()
        .await
        .assert_ok()
        .assert_json("/status", "open")
        .assert_json("/opens", page_of(&quote));
    assert_eq!(unused_links(&app).await, 1);
}

#[rwfw_macros::test(app = short_access)]
async fn an_access_past_its_time_offers_a_new_link_at_the_guests_page(app: TestApp) {
    let quote = quote(&app).await;
    let other = self::quote(&app).await;
    let grant = invite(&app, terms(&app, &quote, ANA)).await;
    let strangers = invite(&app, terms(&app, &other, BIA)).await;
    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
    app.travel(Duration::hours(2));

    assert_door(app.get(&page_of(&quote)).await);
    app.get("/auth/guest")
        .await
        .assert_ok()
        .assert_see_text("Your access ended. We can send a new link to ana@example.com.")
        .assert_select(&format!("input[name=grant][value='{}']", grant.id));

    for id in [strangers.id, Uuid::new_v4()] {
        let id = id.to_string();
        app.post("/auth/guest")
            .form(&[("grant", id.as_str()), ("_back", "/auth/guest")])
            .await
            .assert_redirect("/auth/guest");
    }
    app.jobs().drain().await;
    assert_eq!(mails(&app), 2);

    let id = grant.id.to_string();
    app.post("/auth/guest")
        .form(&[("grant", id.as_str()), ("_back", "/auth/guest")])
        .await
        .assert_redirect("/auth/guest");
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(mails(&app), 3);
    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
    app.get(&page_of(&quote)).await.assert_ok();
}

// --- who else is in the browser --------------------------------------------------------------

#[rwfw_macros::test(app = guest_app)]
async fn the_link_of_another_email_changes_the_guest_of_the_browser(app: TestApp) {
    let first = quote(&app).await;
    let second = quote(&app).await;
    invite(&app, terms(&app, &first, ANA)).await;
    invite(&app, terms(&app, &second, BIA)).await;
    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&first));
    let old = guest_cookie(&app).unwrap();

    let path = link_in(&app, BIA);
    app.get(&path).await.assert_ok().assert_see_text(
        "This browser is open for ana@example.com. If you go on, it changes to bia@example.com.",
    );
    open(&app, &path).await.assert_redirect(&page_of(&second));
    app.get(&page_of(&second)).await.assert_ok();
    app.get(&page_of(&first)).await.assert_not_found();

    app.set_cookie(cookie_name(app.config()), &old);
    assert_door(app.get(&page_of(&first)).await);
}

#[rwfw_macros::test(app = guest_app)]
async fn with_another_account_signed_in_the_person_picks(app: TestApp) {
    let quote = quote(&app).await;
    let grant = invite(&app, terms(&app, &quote, ANA)).await;
    let bob = user(&app, BOB).await;
    app.sign_in(bob.id).await;

    let path = link_in(&app, ANA);
    app.get(&path)
        .await
        .assert_ok()
        .assert_see_text(
            "You are signed in as bob@example.com, and this invite is for ana@example.com.",
        )
        .assert_select("button[name=sign_out][value='1']")
        .assert_see_text("Open and stay signed in");
    open(&app, &path).await.assert_redirect(&page_of(&quote));
    app.assert_database_count("auth_sessions", 1).await;
    assert!(app.cookie(SESSION_COOKIE).is_some());
    app.get(&page_of(&quote)).await.assert_ok();

    resend(&app, &grant).await;
    let second = link_in(&app, ANA);
    app.post(&second)
        .form(&[("sign_out", "1"), ("_back", second.as_str())])
        .await
        .assert_redirect(&page_of(&quote));
    app.assert_database_count("auth_sessions", 0).await;
    assert!(app.cookie(SESSION_COOKIE).is_none());
    app.get(&page_of(&quote)).await.assert_ok();
}

#[rwfw_macros::test(app = guest_app)]
async fn a_used_link_in_the_browser_it_opened_still_shows_both_accounts(app: TestApp) {
    let quote = quote(&app).await;
    invite(&app, terms(&app, &quote, ANA)).await;
    let path = link_in(&app, ANA);
    open(&app, &path).await.assert_redirect(&page_of(&quote));
    let bob = user(&app, BOB).await;
    app.sign_in(bob.id).await;

    app.get(&path)
        .await
        .assert_ok()
        .assert_see_text("Open and stay signed in")
        .assert_select("button[name=sign_out][value='1']");
    app.get(&path)
        .accept_json()
        .await
        .assert_ok()
        .assert_json("/signed_in_as", BOB);
    let stayed = open(&app, &path).await.assert_redirect(&page_of(&quote));
    assert!(!sets_the_guest(&app, &stayed));
    app.assert_database_count("auth_sessions", 1).await;

    app.post(&path)
        .form(&[("sign_out", "1"), ("_back", path.as_str())])
        .await
        .assert_redirect(&page_of(&quote));
    app.assert_database_count("auth_sessions", 0).await;
    app.assert_database_count("rwfw_guest_sessions", 1).await;
    app.get(&page_of(&quote)).await.assert_ok();
}

#[rwfw_macros::test(app = guest_app)]
async fn signing_out_closes_the_guest_too(app: TestApp) {
    let quote = quote(&app).await;
    invite(&app, terms(&app, &quote, ANA)).await;
    let bob = user(&app, BOB).await;
    app.sign_in(bob.id).await;
    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
    let cookie = guest_cookie(&app).unwrap();

    app.post("/auth/logout")
        .await
        .assert_redirect("/auth/login");
    assert!(guest_cookie(&app).is_none());
    app.assert_database_count("auth_sessions", 0).await;
    app.assert_database_count("rwfw_guest_sessions", 0).await;
    app.set_cookie(cookie_name(app.config()), &cookie);
    assert_door(app.get(&page_of(&quote)).await);
}

#[rwfw_macros::test(app = guest_app)]
async fn leaving_closes_only_the_guest(app: TestApp) {
    let quote = quote(&app).await;
    invite(&app, terms(&app, &quote, ANA)).await;
    let bob = user(&app, BOB).await;
    app.sign_in(bob.id).await;
    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
    let cookie = guest_cookie(&app).unwrap();

    app.post("/auth/guest/leave")
        .form(&[("_back", "/auth/guest")])
        .await
        .assert_redirect("/auth/guest")
        .assert_flash(
            "info",
            "You left this browser. To come back, open the link in your email: it offers a new one.",
        );
    assert!(guest_cookie(&app).is_none());
    app.assert_database_count("rwfw_guest_sessions", 0).await;
    app.assert_database_count("auth_sessions", 1).await;
    app.set_cookie(cookie_name(app.config()), &cookie);
    // Bob has no role on the quote, and the old value opens nothing.
    app.get(&page_of(&quote)).await.assert_not_found();
}

// --- inviting again --------------------------------------------------------------------------

#[rwfw_macros::test(app = guest_app)]
async fn inviting_the_email_again_keeps_the_grant_and_changes_its_terms(app: TestApp) {
    let quote = quote(&app).await;
    let first = invite(&app, terms(&app, &quote, ANA)).await;
    let ends = app.now() + Duration::days(50);
    let again = GuestInvite::new(&quote, QuoteRole::Viewer, "ana@EXAMPLE.COM")
        .opens(page_of(&quote))
        .expires_at(ends);
    let second = invite(&app, again).await;

    assert_eq!(second.id, first.id);
    let kept = guests::find(app.db(), first.id).await.unwrap().unwrap();
    assert_eq!(kept.role, "viewer");
    assert!(kept.expires_at > first.expires_at + Duration::days(19));
    assert_eq!(guests::list(app.db(), &quote).await.unwrap().len(), 1);

    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
    app.get(&page_of(&quote)).await.assert_ok();
    app.post(&page_of(&quote)).await.assert_forbidden();
}

#[rwfw_macros::test(app = guest_app)]
async fn an_account_behind_the_email_revokes_the_old_grant_and_gets_another(app: TestApp) {
    let quote = quote(&app).await;
    let first = invite(&app, terms(&app, &quote, ANA)).await;
    let old_link = link_in(&app, ANA);
    let ana = user(&app, ANA).await;
    let for_account = GuestInvite::for_account(&quote, QuoteRole::Filler, ana.id)
        .opens(page_of(&quote))
        .expires_at(app.now() + Duration::days(30));
    let second = invite(&app, for_account).await;

    assert_ne!(second.id, first.id);
    assert_eq!(second.user_id, Some(ana.id));
    let old = guests::find(app.db(), first.id).await.unwrap().unwrap();
    assert!(old.revoked_at.is_some());
    assert_eq!(guests::list(app.db(), &quote).await.unwrap().len(), 1);
    app.get(&old_link).await.assert_not_found();
    open(&app, &link_in(&app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
}

// --- an account behind -----------------------------------------------------------------------

/// Ana's account with a grant: opened in the browser, and with a second link not used.
async fn account_guest(app: &TestApp) -> (Quote, TestUser, Grant, String) {
    let quote = quote(app).await;
    let ana = user(app, ANA).await;
    let terms = GuestInvite::for_account(&quote, QuoteRole::Filler, ana.id)
        .opens(page_of(&quote))
        .expires_at(app.now() + Duration::days(30));
    let grant = invite(app, terms).await;
    assert_eq!(grant.email, ANA);
    open(app, &link_in(app, ANA))
        .await
        .assert_redirect(&page_of(&quote));
    app.get(&page_of(&quote)).await.assert_ok();
    resend(app, &grant).await;
    let link = link_in(app, ANA);
    (quote, ana, grant, link)
}

async fn assert_account_changed(app: &TestApp, quote: &Quote, grant: &Grant, link: &str) {
    assert_door(app.get(&page_of(quote)).await);
    app.get(link).await.assert_not_found();
    open(app, link).await.assert_not_found();
    let error = guests::resend(app.state(), app.db(), grant.id)
        .await
        .unwrap_err();
    assert!(matches!(error, GuestError::AccountChanged), "{error:?}");
}

/// R40: the access does not come back with the person.
#[rwfw_macros::test(app = guest_app)]
async fn a_block_cuts_the_link_and_the_access_of_the_account(app: TestApp) {
    let (quote, ana, _grant, link) = account_guest(&app).await;
    let txn = app.db().begin().await.unwrap();
    let block = accounts::Block::by("bruno", "a disputed charge");
    accounts::block(app.state(), &txn, ana.id, block)
        .await
        .unwrap();
    txn.commit().await.unwrap();
    let again = GuestInvite::for_account(&quote, QuoteRole::Filler, ana.id)
        .opens(page_of(&quote))
        .expires_at(app.now() + Duration::days(30));
    let error = refused(&app, again).await;
    assert!(matches!(error, GuestError::Blocked), "{error:?}");
    for blocked in [true, false] {
        if !blocked {
            accounts::unblock(app.db(), ana.id, "bruno").await.unwrap();
        }
        assert_door(app.get(&page_of(&quote)).await);
        app.get(&link).await.assert_not_found();
        open(&app, &link).await.assert_not_found();
    }
}

/// R40: a grant given to the email of the person, with no account behind it, ends too. Only with the
/// email confirmed: else a sign-up with someone's address would reach their accesses.
#[rwfw_macros::test(app = guest_app)]
async fn a_block_cuts_the_access_given_to_the_email(app: TestApp) {
    let block = || accounts::Block::by("bruno", "a disputed charge");
    let quote = quote(&app).await;
    let grant = invite(&app, terms(&app, &quote, ANA)).await;
    assert_eq!(grant.user_id, None);
    let link = link_in(&app, ANA);
    open(&app, &link).await.assert_redirect(&page_of(&quote));
    app.get(&page_of(&quote)).await.assert_ok();

    let ana = UserFactory::new()
        .email(ANA)
        .unverified()
        .create(&app)
        .await;
    accounts::block(app.state(), app.db(), ana.id, block())
        .await
        .unwrap();
    app.get(&page_of(&quote)).await.assert_ok();
    accounts::unblock(app.db(), ana.id, "bruno").await.unwrap();

    let id = ana.id;
    let now = Sql::now();
    sql!("UPDATE auth_users SET email_verified_at = {now} WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    accounts::block(app.state(), app.db(), ana.id, block())
        .await
        .unwrap();
    assert_door(app.get(&page_of(&quote)).await);
    app.get(&link).await.assert_not_found();
    // Nobody invites the address again meanwhile, and the answer does not say why.
    let error = refused(&app, terms(&app, &quote, "ANA@example.com")).await;
    assert!(matches!(error, GuestError::Blocked), "{error:?}");
    assert_eq!(AppError::from(error).code(), "validation");

    accounts::unblock(app.db(), ana.id, "bruno").await.unwrap();
    assert_door(app.get(&page_of(&quote)).await);
    invite(&app, terms(&app, &quote, ANA)).await;
}

/// The block ends the accesses of the email it finds confirmed; the ones of an email the account
/// proves later end with the proof.
#[rwfw_macros::test(app = guest_app)]
async fn an_email_proved_during_the_block_loses_its_access(app: TestApp) {
    let block = || accounts::Block::by("bruno", "a disputed charge");
    let quote = quote(&app).await;
    for (email, unconfirmed) in [(ANA, true), (BIA, false)] {
        invite(&app, terms(&app, &quote, email)).await;
        let link = link_in(&app, email);
        open(&app, &link).await.assert_redirect(&page_of(&quote));
        // Unconfirmed, or with another email when the block comes: the undo gives the first one back.
        let user = match unconfirmed {
            true => UserFactory::new().email(email).unverified(),
            false => UserFactory::new().email("new@example.com"),
        }
        .create(&app)
        .await;
        accounts::block(app.state(), app.db(), user.id, block())
            .await
            .unwrap();
        app.get(&page_of(&quote)).await.assert_ok();
        match unconfirmed {
            true => accounts::proved(app.db(), user.id, accounts::Proof::default())
                .await
                .unwrap(),
            false => accounts::set_email(app.db(), user.id, email).await.unwrap(),
        }
        assert_door(app.get(&page_of(&quote)).await);
        app.get(&link).await.assert_not_found();
    }
}

/// Two accounts of one mailbox, from before the emails were compared without capitals.
#[rwfw_macros::test(app = guest_app)]
async fn a_blocked_account_among_two_of_the_mailbox_refuses_the_invite(app: TestApp) {
    let quote = quote(&app).await;
    let blocked = UserFactory::new()
        .email("Ana@example.com")
        .create(&app)
        .await;
    UserFactory::new().email(BIA).create(&app).await;
    let (ana, bia) = (ANA, BIA);
    sql!("UPDATE auth_users SET email = {ana} WHERE email = {bia}")
        .execute(app.db())
        .await
        .unwrap();
    let block = accounts::Block::by("bruno", "a disputed charge");
    accounts::block(app.state(), app.db(), blocked.id, block)
        .await
        .unwrap();
    for typed in [ANA, "ANA@example.com", "Ana@example.com"] {
        let error = refused(&app, terms(&app, &quote, typed)).await;
        assert!(matches!(error, GuestError::Blocked), "{typed}: {error:?}");
    }
}

#[rwfw_macros::test(app = guest_app)]
async fn a_changed_email_cuts_the_link_and_the_access(app: TestApp) {
    let (quote, ana, grant, link) = account_guest(&app).await;
    accounts::set_email(app.db(), ana.id, "new@example.com")
        .await
        .unwrap();
    assert_account_changed(&app, &quote, &grant, &link).await;
}

#[rwfw_macros::test(app = guest_app)]
async fn a_deleted_account_cuts_the_link_and_the_access(app: TestApp) {
    let (quote, ana, grant, link) = account_guest(&app).await;
    let id = ana.id;
    sql!("DELETE FROM auth_users WHERE id = {id}")
        .execute(app.db())
        .await
        .unwrap();
    assert_account_changed(&app, &quote, &grant, &link).await;
}

#[rwfw_macros::test(app = guest_app_with_resets)]
async fn a_password_reset_closes_the_link_and_the_access(app: TestApp) {
    let (quote, ana, _, link) = account_guest(&app).await;
    let token = tokens::issue(
        app.db(),
        Purpose::PasswordReset,
        Some(ana.id),
        ANA,
        None,
        3600,
    )
    .await
    .unwrap()
    .token;
    let reset = format!("/auth/password/reset/{token}");
    app.post(&reset)
        .form(&[
            ("password", "a-brand-new-one-42"),
            ("password_confirmation", "a-brand-new-one-42"),
            ("_back", reset.as_str()),
        ])
        .await
        .assert_redirect("/auth/login");

    assert_door(app.get(&page_of(&quote)).await);
    open(&app, &link).await.assert_status(410);
    app.assert_database_count("rwfw_guest_sessions", 0).await;
}

#[rwfw_macros::test(app = guest_app)]
async fn a_grant_of_an_account_opens_no_session(app: TestApp) {
    account_guest(&app).await;
    app.get("/quotes/mine").await.assert_redirect("/auth/login");
    app.assert_database_count("auth_sessions", 0).await;
}

// --- limits ----------------------------------------------------------------------------------

#[rwfw_macros::test(app = guest_app)]
async fn an_email_gets_ten_links_a_day_also_after_a_revoke(app: TestApp) {
    let quote = quote(&app).await;
    let other = self::quote(&app).await;
    let mut grant = None;
    for _ in 0..10 {
        let terms = terms(&app, &quote, ANA);
        grant = Some(guests::invite(app.state(), app.db(), terms).await.unwrap());
    }
    let error = refused(&app, terms(&app, &quote, ANA)).await;
    assert!(matches!(error, GuestError::TooManyToEmail), "{error:?}");

    assert!(guests::revoke(app.db(), grant.unwrap().id).await.unwrap());
    for quote in [&quote, &other] {
        let error = refused(&app, terms(&app, quote, ANA)).await;
        assert!(matches!(error, GuestError::TooManyToEmail), "{error:?}");
    }
    app.assert_database_count("rwfw_grant_links", 10).await;
}

#[rwfw_macros::test(app = two_per_inviter)]
async fn an_inviter_has_a_limit_and_a_rollback_counts_nothing(app: TestApp) {
    let quote = quote(&app).await;
    let inviter = Uuid::new_v4();
    let by = |email: &str| terms(&app, &quote, email).invited_by(inviter);

    let txn = app.state().db.begin().await.unwrap();
    for email in [ANA, BIA] {
        guests::invite(app.state(), &txn, by(email)).await.unwrap();
    }
    txn.rollback().await.unwrap();
    app.assert_database_count("rwfw_grants", 0).await;
    app.assert_database_count("rwfw_grant_links", 0).await;
    app.jobs().drain().await;
    app.mail().assert_nothing_sent();

    invite(&app, by(ANA)).await;
    invite(&app, by(BIA)).await;
    let error = refused(&app, by(BOB)).await;
    assert!(matches!(error, GuestError::TooManyFromInviter), "{error:?}");
    // Without an inviter only the limit of the email counts.
    invite(&app, terms(&app, &quote, BOB)).await;
}

// --- mistakes --------------------------------------------------------------------------------

#[rwfw_macros::test(app = guest_app)]
async fn an_invite_with_wrong_terms_is_refused(app: TestApp) {
    let quote = quote(&app).await;
    let ends = |at| endless(&quote, ANA).expires_at(at);
    for terms in [
        endless(&quote, ANA),
        ends(app.now() - Duration::seconds(1)),
        ends(app.now() + Duration::days(366)),
    ] {
        let error = refused(&app, terms).await;
        assert!(matches!(error, GuestError::InvalidEnd), "{error:?}");
    }
    for page in ["https://evil.test/x", "//evil.test/x", ""] {
        let error = refused(&app, terms(&app, &quote, ANA).opens(page)).await;
        assert!(
            matches!(error, GuestError::InvalidPage),
            "{page:?} {error:?}"
        );
    }
    let error = refused(&app, terms(&app, &quote, "not-an-email")).await;
    assert!(matches!(error, GuestError::InvalidEmail), "{error:?}");
    app.assert_database_count("rwfw_grants", 0).await;
    app.jobs().drain().await;
    app.mail().assert_nothing_sent();
}

#[rwfw_macros::test(app = guests_off)]
async fn with_the_guests_off_there_is_no_invite_and_no_page(app: TestApp) {
    let quote = quote(&app).await;
    let error = refused(&app, terms(&app, &quote, ANA)).await;
    assert!(matches!(error, GuestError::Off), "{error:?}");
    app.get("/auth/guest").await.assert_not_found();
    app.get("/auth/guest/some-token").await.assert_not_found();
    open(&app, "/auth/guest/some-token")
        .await
        .assert_not_found();
}

// --- the app's own mail ----------------------------------------------------------------------

async fn remind(app: &TestApp, grant: &Grant) {
    let reminder = Reminder {
        to: Address::parse(&grant.email).unwrap(),
        grant: grant.id,
    };
    app.mail().handle().send(reminder).await.unwrap();
}

fn reminded(grant: &Grant) -> Vec<String> {
    REMINDED
        .lock()
        .unwrap()
        .iter()
        .filter(|(id, _)| *id == grant.id)
        .map(|(_, link)| link.clone())
        .collect()
}

#[rwfw_macros::test(app = guest_app)]
async fn the_attempts_of_one_mail_of_the_app_give_one_link(app: TestApp) {
    let quote = quote(&app).await;
    let grant = invite(&app, terms(&app, &quote, ANA)).await;

    app.mail().fail_next(MailFault::Deferred);
    remind(&app, &grant).await;
    assert_eq!(app.jobs().run_due().await.retrying(), 1);
    app.travel(Duration::hours(1));
    app.jobs().drain().await.assert_all_completed();

    let links = reminded(&grant);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0], links[1]);
    app.assert_database_count("rwfw_grant_links", 2).await;
    let path = link_in(&app, ANA);
    assert!(links[0].ends_with(&path), "{links:?} {path}");
    open(&app, &path).await.assert_redirect(&page_of(&quote));
}

#[rwfw_macros::test(app = guest_app)]
async fn the_preview_of_a_mail_of_the_app_writes_nothing(app: TestApp) {
    let shown = app.mail().render(Reminder::preview()).await;
    let link = shown.link_containing("/auth/guest/").unwrap();
    assert!(
        link.ends_with("/auth/guest/preview-token-not-a-real-one"),
        "{link}"
    );
    app.assert_database_count("rwfw_grant_links", 0).await;
}

#[rwfw_macros::test(app = guest_app)]
async fn a_mail_of_the_app_for_a_revoked_grant_is_skipped(app: TestApp) {
    let quote = quote(&app).await;
    let grant = invite(&app, terms(&app, &quote, ANA)).await;
    guests::revoke(app.db(), grant.id).await.unwrap();
    remind(&app, &grant).await;
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(mails(&app), 1);
    assert!(reminded(&grant).is_empty());
}

// --- the framework's mail --------------------------------------------------------------------

#[rwfw_macros::test(app = guest_app)]
async fn the_mail_has_the_title_and_leaves_out_a_name_with_a_site(app: TestApp) {
    let quote = quote(&app).await;
    let named = terms(&app, &quote, ANA).name("see https://evil.test");
    invite(&app, named).await;
    let mail = app.mail().last_to(ANA);
    assert_eq!(mail.subject(), "Your link to Quote 42");
    assert!(!mail.text().contains("evil"), "{}", mail.text());
    assert!(!mail.text().contains("Hello,"), "{}", mail.text());
    assert!(!mail.html().unwrap().contains("evil"));

    invite(&app, terms(&app, &quote, BIA).name("Bia")).await;
    let mail = app.mail().last_to(BIA);
    assert!(mail.text().contains("Hello, Bia."), "{}", mail.text());
}

#[rwfw_macros::test(app = guest_app)]
async fn a_grant_revoked_before_the_worker_runs_sends_nothing(app: TestApp) {
    let quote = quote(&app).await;
    let terms = terms(&app, &quote, ANA);
    let grant = guests::invite(app.state(), app.db(), terms).await.unwrap();
    guests::revoke(app.db(), grant.id).await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    app.mail().assert_nothing_sent();
}

#[rwfw_macros::test(app = guest_app)]
async fn a_link_that_did_not_arrive_opens_nothing_and_counts_in_the_day(app: TestApp) {
    let quote = quote(&app).await;
    app.mail().fail_next(MailFault::RefusedRecipients);
    let terms = terms(&app, &quote, ANA);
    guests::invite(app.state(), app.db(), terms).await.unwrap();
    app.jobs().drain().await;

    assert_eq!(unused_links(&app).await, 0);
    app.assert_database_count("rwfw_grant_links", 1).await;
}

#[rwfw_macros::test(app = portuguese)]
async fn the_pages_and_the_mail_are_in_the_apps_language(app: TestApp) {
    let quote = quote(&app).await;
    let terms = terms(&app, &quote, ANA).title("Cotação 42").name("Ana");
    invite(&app, terms).await;
    let mail = app.mail().last_to(ANA);
    assert_eq!(mail.subject(), "Seu link para Cotação 42");
    assert!(mail.text().contains("Olá, Ana."), "{}", mail.text());
    assert!(
        mail.text().contains("Não encaminhe este e-mail"),
        "{}",
        mail.text()
    );

    let path = link_in(&app, ANA);
    app.get(&path)
        .await
        .assert_ok()
        .assert_see_text("Abrir o convite")
        .assert_see_text("Este link abre Cotação 42 para ana@example.com.");
    open(&app, &path).await.assert_redirect(&page_of(&quote));
    forget_browser(&app);
    app.get(&path)
        .await
        .assert_status(410)
        .assert_see_text("Este link já foi usado")
        .assert_see_text("Receber um link novo");
    again(&app, &path).await.assert_redirect(&path).assert_flash(
        "success",
        "Enviamos um link novo para a***@example.com. Se você pediu há pouco, use o último e-mail.",
    );
    app.get("/auth/guest")
        .await
        .assert_ok()
        .assert_see_text("Abra o link do seu e-mail");
    app.get("/auth/guest/nunca-existiu")
        .await
        .assert_not_found()
        .assert_see_text("Link inválido");
}

// --- the token stays where it was sent -------------------------------------------------------

fn assert_private(response: TestResponse) -> TestResponse {
    response
        .assert_header("referrer-policy", "no-referrer")
        .assert_header("cache-control", "no-store")
}

fn assert_no_token(response: &TestResponse, token: &str) {
    let location = response.header("location").unwrap_or_default();
    assert!(!location.contains(token), "{location}");
}

#[rwfw_macros::test(app = guest_app)]
async fn the_token_stays_in_its_own_mail_and_page(app: TestApp) {
    let first = quote(&app).await;
    let second = quote(&app).await;
    invite(&app, terms(&app, &first, ANA)).await;
    invite(&app, terms(&app, &second, BIA)).await;
    let path = link_in(&app, ANA);
    let token = path.rsplit('/').next().unwrap().to_string();

    let theirs = app.mail().last_to(BIA);
    assert!(!theirs.text().contains(&token));
    assert!(!theirs.html().unwrap().contains(&token));

    assert_private(app.get(&path).await.assert_ok());
    assert_no_token(&app.get(&page_of(&first)).await, &token);
    let opened = assert_private(open(&app, &path).await);
    assert_no_token(&opened, &token);
    assert_no_token(&app.get(&page_of(&first)).await, &token);

    let left = app
        .post("/auth/guest/leave")
        .form(&[("_back", "/auth/guest")])
        .await;
    assert_no_token(&left, &token);
    assert_no_token(&app.post("/auth/logout").await, &token);
    assert_no_token(&app.get(&page_of(&first)).await, &token);

    assert_private(app.get(&path).await.assert_status(410));
    assert_private(open(&app, &path).await.assert_status(410));
    assert_private(again(&app, &path).await.assert_redirect(&path));
    assert_private(app.get("/auth/guest/never-a-link").await.assert_not_found());
}
