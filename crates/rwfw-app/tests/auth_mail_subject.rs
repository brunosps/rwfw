//! An app overrides the subject of a mod-auth mail with `auth/mail/<name>.subject.txt.j2` in
//! its own `web/templates`, as it overrides the body.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use std::path::PathBuf;

use mod_auth::mail::PasswordReset;
use rwfw_core::config::AppConfig;
use rwfw_core::mail::Mailable as _;
use rwfw_core::testing::TestApp;

/// An app's `web` with one template: the subject of `auth.password_reset`, in Portuguese.
fn web_dir() -> PathBuf {
    let web = std::env::temp_dir().join(format!("rwfw-auth-subject-{}", std::process::id()));
    let folder = web.join("templates/auth/mail");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("password_reset.subject.txt.j2"),
        "{% if set %}Defina sua senha{% else %}Redefina sua senha{% endif %}\n",
    )
    .unwrap();
    web
}

async fn build(config: AppConfig) -> anyhow::Result<axum::Router> {
    let mut app = rwfw_core::app::RwfwApp::new(config).web_root(web_dir());
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.build().await
}

async fn app_with_subjects() -> TestApp {
    TestApp::builder()
        .config("auth.password_reset", true)
        .boot(build, rwfw_app::run_migrations)
        .await
}

#[rwfw_macros::test(app = app_with_subjects)]
async fn an_app_template_changes_the_subject_of_a_mod_auth_mail(app: TestApp) {
    let mail = app.mail();
    let rendered = mail.render(PasswordReset::preview()).await;
    assert_eq!(rendered.subject(), "Redefina sua senha");
    let mut first = PasswordReset::preview();
    first.set = true;
    assert_eq!(mail.render(first).await.subject(), "Defina sua senha");
}
