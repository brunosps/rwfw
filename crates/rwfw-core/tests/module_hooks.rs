//! R22a: a module's `check`, `boot`, `commands` and `templates`. SQLite by default; Postgres with
//! `RWFW_TEST_DATABASE_URL`.

use std::io::Write;
use std::sync::Mutex;

use axum::Router;
use axum::extract::{Path, State};
use axum::response::Html;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::{CommandContext, Module, ModuleCommand};
use rwfw_core::routes::declare;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder};

/// The roles the module's `boot` saw.
static BOOTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Kit {
    templates: &'static [(&'static str, &'static str)],
}

#[async_trait::async_trait]
impl Module for Kit {
    fn name(&self) -> &str {
        "kit"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route(declare("/ping"), get(|| async { "pong" }))
            .route(declare("/show/{name}"), get(show))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        self.templates
    }

    fn check(&self, config: &AppConfig) -> anyhow::Result<()> {
        if config.module_config::<bool>("kit.broken").unwrap_or(false) {
            anyhow::bail!("kit.broken is set");
        }
        Ok(())
    }

    async fn boot(&self, state: &AppState) -> anyhow::Result<()> {
        let title = state.config.app_title();
        BOOTS.lock().unwrap().push(title);
        Ok(())
    }

    fn commands(&self) -> Vec<ModuleCommand> {
        vec![ModuleCommand {
            name: "echo",
            usage: "<words>",
            about: "Print the words and a count of the database",
            run: |ctx| Box::pin(echo(ctx)),
        }]
    }
}

async fn echo(ctx: &mut CommandContext) -> anyhow::Result<()> {
    if ctx.args().is_empty() {
        anyhow::bail!("usage: kit:echo <words>");
    }
    let one: i64 = sql!("SELECT CAST(1 AS BIGINT) AS one")
        .one(ctx.db())
        .await?
        .try_get("", "one")?;
    let words = ctx.args().join(" ");
    let title = ctx.config().app_title();
    writeln!(ctx.out(), "{words} ({one}, {title})")?;
    Ok(())
}

async fn show(State(state): State<AppState>, Path(name): Path<String>) -> Html<String> {
    Html(
        state
            .view
            .render_to_string(&format!("kit/{name}"), minijinja::context! {})
            .unwrap(),
    )
}

const EMBEDDED: &[(&str, &str)] = rwfw_macros::embed_templates!("tests/fixtures/hooks/embedded");
const BROKEN: &[(&str, &str)] = rwfw_macros::embed_templates!("tests/fixtures/hooks/broken");
const NOTHING: &[(&str, &str)] = rwfw_macros::embed_templates!("tests/fixtures/hooks/nothing");

fn modules(templates: &'static [(&'static str, &'static str)]) -> Vec<Box<dyn Module>> {
    vec![Box::new(Kit { templates })]
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    build_with(config, EMBEDDED).await
}

async fn build_with(
    config: AppConfig,
    templates: &'static [(&'static str, &'static str)],
) -> anyhow::Result<Router> {
    let mut app = RwfwApp::new(config);
    for module in modules(templates) {
        app = app.module(module);
    }
    app.build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = run_pending_migrations(&db, &modules(EMBEDDED)).await;
    let _ = db.close().await;
    report
}

fn configured() -> TestAppBuilder {
    TestApp::builder().config("app.title", "Hooks")
}

async fn boot() -> TestApp {
    configured().boot(build, run_migrations).await
}

async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let mut out = Vec::new();
    let result = rwfw_core::command::run_with(
        &args,
        app.config(),
        run_migrations,
        || modules(EMBEDDED),
        &mut out,
    )
    .await;
    let text = String::from_utf8(out).unwrap();
    match result {
        Ok(()) => Ok(text),
        Err(error) => Err(format!("{text}{error:#}")),
    }
}

#[test]
fn embed_templates_lists_the_template_files_sorted() {
    let names: Vec<&str> = EMBEDDED.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, vec!["mail/nested.txt.j2", "page.html.j2"]);
    assert_eq!(EMBEDDED[0].1, "a nested one\n");
    assert!(NOTHING.is_empty());
}

#[rwfw_macros::test(app = boot)]
async fn the_embedded_templates_render_under_the_namespace(app: TestApp) {
    let page = app.get("/kit/show/page").send().await;
    let text = page.text();
    assert!(text.contains(r#"href="/kit/ping""#), "{text}");
    assert!(BOOTS.lock().unwrap().iter().any(|title| title == "Hooks"));
}

#[rwfw_macros::test]
async fn a_route_an_embedded_template_names_is_checked_at_the_boot() {
    let Err(refused) = configured()
        .try_boot(
            async |config| build_with(config, BROKEN).await,
            run_migrations,
        )
        .await
    else {
        panic!("the boot took a template whose route does not exist");
    };
    assert!(
        format!("{refused:#}").contains("/kit/nowhere"),
        "{refused:#}"
    );
}

#[rwfw_macros::test]
async fn the_check_of_a_module_stops_the_boot() {
    let Err(refused) = configured()
        .config("kit.broken", true)
        .try_boot(build, run_migrations)
        .await
    else {
        panic!("the boot ignored the module's check");
    };
    assert_eq!(format!("{refused:#}"), "module `kit`: kit.broken is set");
}

#[rwfw_macros::test(app = boot)]
async fn a_module_command_gets_its_arguments(app: TestApp) {
    assert_eq!(
        command(&app, &["kit:echo", "hello", "there"])
            .await
            .unwrap(),
        "hello there (1, Hooks)\n"
    );
    let error = command(&app, &["kit:echo"]).await.unwrap_err();
    assert_eq!(error, "usage: kit:echo <words>");
    let error = command(&app, &["kit:nope"]).await.unwrap_err();
    assert_eq!(
        error,
        "module `kit` has no command `nope`; its commands are kit:echo"
    );
    let error = command(&app, &["other:echo"]).await.unwrap_err();
    assert_eq!(error, "Unknown RWFW app command: other:echo");
}
