//! R38 stage A: the second phase of the app's locale hook, `for_user`, with a signed-in user, and
//! the `locale` prop the templates read. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.

use axum::Router;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::i18n::{self, Locale, LocaleResolver};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::testing::{TestApp, UserFactory};

struct Probe;

#[async_trait::async_trait]
impl Module for Probe {
    fn name(&self) -> &str {
        "probe"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new().route(declare("/locale"), get(report))
    }
}

/// The extractor's tag and the task-local one, which are one.
async fn report(locale: Locale) -> String {
    let current = i18n::current().map_or_else(|| "none".to_string(), |l| l.tag().to_string());
    format!("{}|{current}", locale.tag())
}

/// The first phase reads `x-locale`; the second chooses by the user's e-mail.
fn resolver() -> LocaleResolver {
    LocaleResolver::new()
        .from_request(|parts| {
            parts
                .headers
                .get("x-locale")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        })
        .for_user(|user| async move {
            let email = user.user.email.as_str();
            match email.split('@').next().unwrap_or_default() {
                "pt" => Some("pt-BR".to_string()),
                "invalid" => Some("../x".to_string()),
                "nocatalog" => Some("fr".to_string()),
                "keep" => user.chosen.clone(),
                "chosen" => Some(format!("{:?}", user.chosen)),
                "boom" => panic!("the app's hook panics on purpose"),
                _ => None,
            }
        })
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    let mut app = RwfwApp::new(config)
        .module(Box::new(Probe))
        .locale(resolver());
    for module in rwfw_app::registered_modules() {
        app = app.module(module);
    }
    app.build().await
}

async fn app() -> TestApp {
    TestApp::boot(build, rwfw_app::run_migrations).await
}

async fn tags(app: &TestApp, email: &str, header: Option<&str>) -> String {
    let user = UserFactory::new().email(email).create(app).await;
    app.sign_in(user.id).await;
    let mut request = app.get("/probe/locale");
    if let Some(tag) = header {
        request = request.header("x-locale", tag);
    }
    let text = request.await.assert_ok().text();
    app.sign_out().await;
    text
}

#[rwfw_macros::test]
async fn without_a_user_the_first_phase_decides() {
    let app = app().await;
    assert_eq!(app.get("/probe/locale").await.assert_ok().text(), "en|en");
    let pt = app.get("/probe/locale").header("x-locale", "pt-BR").await;
    assert_eq!(pt.assert_ok().text(), "pt-BR|pt-BR");
}

#[rwfw_macros::test]
async fn for_user_replaces_what_the_first_phase_chose() {
    let app = app().await;
    assert_eq!(tags(&app, "pt@example.test", None).await, "pt-BR|pt-BR");
    assert_eq!(
        tags(&app, "pt@example.test", Some("en")).await,
        "pt-BR|pt-BR"
    );
}

#[rwfw_macros::test]
async fn for_user_that_chooses_nothing_keeps_the_first_phase() {
    let app = app().await;
    assert_eq!(
        tags(&app, "other@example.test", Some("pt-BR")).await,
        "pt-BR|pt-BR"
    );
    assert_eq!(
        tags(&app, "keep@example.test", Some("pt_br")).await,
        "pt-BR|pt-BR"
    );
    assert_eq!(tags(&app, "other@example.test", None).await, "en|en");
}

#[rwfw_macros::test]
async fn for_user_gets_what_the_first_phase_chose_canonical() {
    // `chosen` is the canonical tag, or `None` when the first phase chose nothing; the hook
    // returns its Debug, which is not a tag, so the request has `app.locale`.
    let app = app().await;
    assert_eq!(
        tags(&app, "chosen@example.test", Some("pt_br")).await,
        "en|en"
    );
}

#[rwfw_macros::test]
async fn a_tag_that_is_not_one_or_has_no_catalog_is_the_apps_locale() {
    let app = app().await;
    assert_eq!(
        tags(&app, "invalid@example.test", Some("pt-BR")).await,
        "en|en"
    );
    assert_eq!(
        tags(&app, "nocatalog@example.test", Some("pt-BR")).await,
        "en|en"
    );
}

#[rwfw_macros::test]
async fn a_for_user_that_panics_is_none() {
    let app = app().await;
    assert_eq!(
        tags(&app, "boom@example.test", Some("pt-BR")).await,
        "pt-BR|pt-BR"
    );
}
