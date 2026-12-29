//! R26: the bell with real sessions, from mod-auth: its frame, its three POST routes and its
//! channel; and the dogfood: the export that tells who asked for it, and the screen of
//! preferences. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use std::path::PathBuf;

use axum::Router;
use mod_demo::notifications::ExportReadyNotice;
use rwfw_core::app::RwfwApp;
use rwfw_core::config::AppConfig;
use rwfw_core::notifications::{DatabaseMessage, Notification, Recipient, Via, notification};
use rwfw_core::testing::{TestApp, UserFactory};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A notification of the bell alone.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pinged {
    n: i64,
    url: Option<String>,
}

#[notification(name = "bell_test.pinged")]
impl Notification for Pinged {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        let message = DatabaseMessage::new(format!("Ping {}", self.n)).body("A body");
        match &self.url {
            Some(url) => message.url(url.clone()),
            None => message,
        }
    }
}

fn ping(n: i64) -> Pinged {
    Pinged { n, url: None }
}

fn dogfood(config: AppConfig, web_root: PathBuf) -> RwfwApp {
    let mut app = RwfwApp::new(config)
        .web_root(web_root)
        .template_embed(rwfw_app::embed::template_embed())
        .locale_embed(rwfw_app::embed::locale_embed())
        .asset_embed(rwfw_app::embed::asset_embed());
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    let web = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web");
    dogfood(config, web).build().await
}

/// The app's templates replace the bell's frame: the framework is the last layer.
async fn build_overridden(config: AppConfig) -> anyhow::Result<Router> {
    let web = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bell_override");
    dogfood(config, web).build().await
}

async fn signed_in(app: &TestApp) -> Uuid {
    let user = UserFactory::new().create(app).await;
    app.sign_in(user.id).await;
    user.id
}

async fn send(app: &TestApp, user: Uuid, notification: Pinged) {
    app.notifications()
        .handle()
        .clone()
        .send(Recipient::user(user), notification)
        .await
        .unwrap();
}

/// The id of the frame a response carries.
fn frame_of(html: &str) -> String {
    let start = html.find("<turbo-frame id=\"").expect("a turbo-frame") + 17;
    let end = start + html[start..].find('"').unwrap();
    html[start..end].to_string()
}

#[rwfw_macros::test]
async fn without_a_session_the_bell_is_an_empty_frame() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let response = app
        .get("/__rwfw/notifications/bell")
        .turbo_frame("rwfw-bell-abc")
        .send()
        .await
        .assert_ok()
        .assert_header("cache-control", "private, no-store");
    assert_eq!(
        response.text(),
        "<turbo-frame id=\"rwfw-bell-abc\"></turbo-frame>"
    );
    // A frame id that is not a bell's is not echoed.
    let response = app
        .get("/__rwfw/notifications/bell")
        .turbo_frame("x\"><script>")
        .send()
        .await
        .assert_ok();
    assert_eq!(
        response.text(),
        "<turbo-frame id=\"rwfw-bell\"></turbo-frame>"
    );
}

#[rwfw_macros::test]
async fn a_pending_user_has_no_bell() {
    let app = TestApp::builder()
        .config("auth.email_confirmation", "required")
        .boot(build, rwfw_app::run_migrations)
        .await;
    let user = UserFactory::new().unverified().create(&app).await;
    app.sign_in(user.id).await;
    send(&app, user.id, ping(1)).await;
    let response = app
        .get("/__rwfw/notifications/bell")
        .turbo_frame("rwfw-bell-abc")
        .send()
        .await
        .assert_ok();
    assert_eq!(
        response.text(),
        "<turbo-frame id=\"rwfw-bell-abc\"></turbo-frame>"
    );
    // Nor in the layout.
    app.get("/home")
        .send()
        .await
        .assert_ok()
        .assert_dont_see("rwfw-bell-");
}

/// The hour of the bell is the one on the wall of its zone, and the `datetime` stays in UTC.
#[rwfw_macros::test]
async fn the_bell_shows_the_hour_of_its_zone() {
    let noon = "2026-12-29T12:30:00Z".parse().unwrap();
    for (settings, hour) in [
        (&[][..], "2026-12-29 12:30"),
        (
            &[("schedule.timezone", "America/Sao_Paulo")][..],
            "2026-12-29 09:30",
        ),
        (
            &[
                ("schedule.timezone", "America/Sao_Paulo"),
                ("notifications.timezone", "Asia/Tokyo"),
            ][..],
            "2026-12-29 21:30",
        ),
    ] {
        let mut builder = TestApp::builder();
        for (key, value) in settings {
            builder = builder.config(key, *value);
        }
        let app = builder.boot(build, rwfw_app::run_migrations).await;
        app.freeze();
        app.travel_to(noon);
        let user = signed_in(&app).await;
        send(&app, user, ping(1)).await;
        let page = app
            .get("/__rwfw/notifications/bell")
            .send()
            .await
            .assert_ok()
            .assert_select_text(".rwfw-bell-time", hour);
        assert!(
            page.text().contains("datetime=\"2026-12-29T12:30:00Z\""),
            "{settings:?}"
        );
    }
}

#[rwfw_macros::test]
async fn the_bell_shows_the_newest_rows_and_the_unseen() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = signed_in(&app).await;
    for n in 0..3 {
        send(&app, user, ping(n)).await;
    }
    let response = app
        .get("/__rwfw/notifications/bell")
        .send()
        .await
        .assert_ok()
        .assert_header("cache-control", "private, no-store")
        .assert_see_in_order(&["Ping 2", "Ping 1", "Ping 0"])
        .assert_select_text(".rwfw-bell-badge", "3")
        .assert_select_count(".rwfw-bell-unread", 3)
        .assert_select_count("form[action$=\"/read\"] input[name=\"_csrf\"]", 4);
    let html = response.text();
    let frame = frame_of(&html);
    assert!(frame.starts_with("rwfw-bell-"), "{frame}");
    assert!(!frame.contains(&user.to_string()), "{frame}");
    // The frame comes without `src`; the mark is the newest row's.
    assert!(!html.contains("src="), "{html}");
    let newest = app.notifications().stored(user).await[0].mark().to_string();
    assert!(html.contains(&format!("data-upto=\"{newest}\"")), "{html}");

    // The layout's bell has the same id, the frame's src and the channel.
    app.get("/home")
        .send()
        .await
        .assert_ok()
        .assert_select(&format!(
            "turbo-frame#{frame}[src=\"/__rwfw/notifications/bell\"][data-turbo-permanent]"
        ))
        .assert_select(&format!("rwfw-stream[frame=\"{frame}\"]"))
        .assert_header("cache-control", "private");
}

#[rwfw_macros::test]
async fn the_badge_says_99_plus_from_100() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = signed_in(&app).await;
    for n in 0..100 {
        send(&app, user, ping(n)).await;
    }
    app.get("/__rwfw/notifications/bell")
        .send()
        .await
        .assert_select_text(".rwfw-bell-badge", "99+");
}

#[rwfw_macros::test]
async fn seen_goes_up_to_the_mark_it_is_given() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = signed_in(&app).await;
    for n in 0..2 {
        send(&app, user, ping(n)).await;
    }
    let shown = app.notifications().stored(user).await[0].mark().to_string();
    // One more after the bell was rendered.
    send(&app, user, ping(2)).await;
    let bus = app.bus().await;
    app.post("/__rwfw/notifications/seen")
        .form(&[("upto", shown.as_str())])
        .send()
        .await
        .assert_no_content()
        .assert_header("cache-control", "private, no-store");
    bus.wait_for(&format!("rwfw.notifications.{user}")).await;
    let notify = app.notifications().handle().clone();
    assert_eq!(notify.unseen(app.db(), user).await.unwrap(), 1);

    app.post("/__rwfw/notifications/seen")
        .form(&[("upto", "nonsense")])
        .send()
        .await
        .assert_status(400);
    app.post("/__rwfw/notifications/seen")
        .form(&[("upto", shown.as_str())])
        .without_csrf()
        .send()
        .await
        .assert_forbidden();
}

#[rwfw_macros::test]
async fn opening_a_row_goes_to_its_url() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = signed_in(&app).await;
    send(
        &app,
        user,
        Pinged {
            n: 1,
            url: Some("/blog".into()),
        },
    )
    .await;
    send(&app, user, ping(2)).await;
    let rows = app.notifications().stored(user).await;
    let (plain, linked) = (rows[0].id, rows[1].id);
    let bus = app.bus().await;

    app.post(&format!("/__rwfw/notifications/{linked}/read"))
        .send()
        .await
        .assert_redirect("/blog")
        .assert_header("cache-control", "private, no-store");
    bus.wait_for(&format!("rwfw.notifications.{user}")).await;
    // Read already: again to its url.
    app.post(&format!("/__rwfw/notifications/{linked}/read"))
        .send()
        .await
        .assert_redirect("/blog");
    // Without a url: back where the click came from.
    app.post(&format!("/__rwfw/notifications/{plain}/read"))
        .from("/demo")
        .send()
        .await
        .assert_redirect("/demo");
    assert!(
        app.notifications()
            .stored(user)
            .await
            .iter()
            .all(|n| n.read)
    );

    // Someone else's row, and an id that is not one.
    let other = UserFactory::new().create(&app).await;
    send(&app, other.id, ping(3)).await;
    let theirs = app.notifications().stored(other.id).await[0].id;
    app.post(&format!("/__rwfw/notifications/{theirs}/read"))
        .send()
        .await
        .assert_not_found();
    app.post("/__rwfw/notifications/nope/read")
        .send()
        .await
        .assert_not_found();
    assert!(!app.notifications().stored(other.id).await[0].read);
}

#[rwfw_macros::test]
async fn a_url_changed_by_hand_goes_back() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = signed_in(&app).await;
    send(
        &app,
        user,
        Pinged {
            n: 1,
            url: Some("/blog".into()),
        },
    )
    .await;
    let id = app.notifications().stored(user).await[0].id;
    let db = app.db();
    let (text, bad) = (id.to_string(), "https://evil.example.com/");
    let cast = match sea_orm::ConnectionTrait::get_database_backend(db) {
        sea_orm::DatabaseBackend::Sqlite => rwfw_core::sql::sql!("{text}"),
        _ => rwfw_core::sql::sql!("{text}::uuid"),
    };
    rwfw_core::sql::sql!("UPDATE rwfw_notifications SET url = {bad} WHERE id = {cast}")
        .execute(db)
        .await
        .unwrap();
    app.post(&format!("/__rwfw/notifications/{id}/read"))
        .from("/demo")
        .send()
        .await
        .assert_redirect("/demo");
}

#[rwfw_macros::test]
async fn mark_all_as_read_answers_the_frame() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = signed_in(&app).await;
    for n in 0..3 {
        send(&app, user, ping(n)).await;
    }
    let bus = app.bus().await;
    let response = app
        .post("/__rwfw/notifications/read")
        .form(&[("upto", "")])
        .send()
        .await
        .assert_redirect("/__rwfw/notifications/bell");
    bus.wait_for(&format!("rwfw.notifications.{user}")).await;
    let frame = response.follow().await.assert_ok();
    frame.assert_dont_select(".rwfw-bell-unread");
    let rows = app.notifications().stored(user).await;
    assert!(rows.iter().all(|n| n.read && n.read_at.is_none()));
}

#[rwfw_macros::test]
async fn the_channel_is_the_users_own() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let user = signed_in(&app).await;
    let other = Uuid::new_v4().to_string();
    let token = app.channel_token("rwfw.notifications.{user}", &[("user", &other)], Some(user));
    app.stream(&[&token])
        .open()
        .await
        .assert_stopped("denied")
        .await;
    let own = user.to_string();
    let token = app.channel_token("rwfw.notifications.{user}", &[("user", &own)], Some(user));
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;
    // A row reaches it.
    send(&app, user, ping(1)).await;
    stream.assert_refresh().await;
}

#[rwfw_macros::test]
async fn a_bell_of_the_app_keeps_private() {
    let app = TestApp::boot(build_overridden, rwfw_app::run_migrations).await;
    let user = signed_in(&app).await;
    send(&app, user, ping(1)).await;
    app.get("/__rwfw/notifications/bell")
        .send()
        .await
        .assert_ok()
        .assert_header("cache-control", "private, no-store")
        .assert_select_text(".custom-bell", "1 new");
}

/// The export of the session's user, by its page's form: its id.
async fn export(app: &TestApp) -> i64 {
    let response = app.post("/demo/export").send().await.assert_status(303);
    let location = response.header("location").expect("a redirect").to_string();
    let id = location
        .strip_prefix("/demo/exports/")
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("the export's page: {location}"));
    app.jobs().drain().await.assert_all_completed();
    id
}

#[rwfw_macros::test]
async fn an_export_reaches_who_asked_in_the_bell_and_by_mail() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let ana = UserFactory::new().name("Ana").create(&app).await;
    app.sign_in(ana.id).await;
    let id = export(&app).await;

    app.notifications()
        .assert_notified_where::<ExportReadyNotice>(Recipient::user(ana.id), |notice| {
            notice.export_id == id
        })
        .await;
    let rows = app.notifications().stored(ana.id).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, format!("Export #{id} is ready"));
    assert_eq!(
        rows[0].url.as_deref(),
        Some(format!("/demo/exports/{id}").as_str())
    );
    let mail = app.mail().last_to(&ana.email);
    assert_eq!(mail.mailable(), "demo.export_ready");
    assert_eq!(mail.subject(), format!("Export #{id} is ready"));
    // The bell shows it.
    app.get("/__rwfw/notifications/bell")
        .send()
        .await
        .assert_select_text(".rwfw-bell-badge", "1")
        .assert_see(&format!("Export #{id} is ready"));
}

#[rwfw_macros::test]
async fn an_export_without_a_session_tells_nobody() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    export(&app).await;
    app.notifications().assert_nothing_notified().await;
    app.mail().assert_nothing_sent();
}

#[rwfw_macros::test]
async fn the_screen_of_preferences_turns_a_switch() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    // Signed out, the screen asks for the login.
    app.get("/demo/notifications")
        .send()
        .await
        .assert_redirect("/auth/login");
    let ana = UserFactory::new().create(&app).await;
    app.sign_in(ana.id).await;
    let switch = |channel: &str, on: bool| {
        format!(
            "#notification-demo-export_ready button[aria-label^=\"{}\"][aria-checked=\"{on}\"]",
            if channel == "mail" { "E-mail" } else { "Bell" }
        )
    };
    app.get("/demo/notifications")
        .send()
        .await
        .assert_ok()
        .assert_see("An export you asked for is ready")
        .assert_select(&switch("database", true))
        .assert_select(&switch("mail", true));

    app.post("/demo/notifications")
        .form(&[
            ("notification", "demo.export_ready"),
            ("channel", "mail"),
            ("enabled", "false"),
        ])
        .send()
        .await
        .assert_redirect("/demo/notifications");
    app.get("/demo/notifications")
        .send()
        .await
        .assert_select(&switch("database", true))
        .assert_select(&switch("mail", false));

    // The export still reaches the bell; the mail is left out at the send.
    export(&app).await;
    assert_eq!(app.notifications().stored(ana.id).await.len(), 1);
    app.mail().assert_nothing_sent();

    // A name outside the catalog, and the form without its token.
    app.post("/demo/notifications")
        .form(&[
            ("notification", "demo.nope"),
            ("channel", "mail"),
            ("enabled", "false"),
        ])
        .send()
        .await
        .assert_status(400);
    app.post("/demo/notifications")
        .form(&[
            ("notification", "demo.export_ready"),
            ("channel", "mail"),
            ("enabled", "true"),
        ])
        .without_csrf()
        .send()
        .await
        .assert_forbidden();
}
