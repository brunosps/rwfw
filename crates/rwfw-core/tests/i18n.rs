//! R38 stage A: the message catalogs through the app's layers: `t()` in a page, in a plain text
//! and where the context has no locale, `Locale` in Rust, the hooks that choose the locale of a
//! request, and the boot's refusals. SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.
//!
//! The boot's check of `i18n::key!` is in `i18n_key_check.rs`: the `inventory` is the binary's,
//! so a key that is nowhere would stop every app of this file.

use std::borrow::Cow;
use std::collections::HashMap;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::i18n::{self, Locale, LocaleResolver};
use rwfw_core::migration::{MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::testing::{TestApp, TestAppBuilder};
use rwfw_core::view::{TemplateEmbed, View};
use serde_json::json;

const TEMPLATES: &[(&str, &str)] = &[
    (
        "greet.html.j2",
        "<p id=\"g\">{{ t('shop.greeting', name=who) }}</p>\n\
         <p id=\"a\">{{ t('shop.apostrophe') }}</p>\n\
         <p id=\"n\">{{ t('shop.items', count=3) }}</p>\n\
         <p id=\"l\">{{ locale }}</p>\n\
         <p id=\"fw\">{{ t('rwfw.locale.name') }}</p>",
    ),
    ("note.txt.j2", "{{ t('shop.greeting', name=who) }}"),
    ("bare.html.j2", "<p>{{ t('shop.apostrophe') }}</p>"),
    (
        "macros.html.j2",
        "{% macro hi() %}{{ t('shop.apostrophe') }}{% endmacro %}",
    ),
    (
        "imported.html.j2",
        "{% import 'shop/macros.html.j2' as m %}<p>{{ m.hi() }}</p>",
    ),
    ("computed.html.j2", "<p>{{ t('shop.' ~ key) }}</p>"),
    // Built at run time, so the boot does not look for it: it is in `en` alone in some tests.
    ("only_en.html.j2", "<p>{{ t('shop.' ~ 'only_en') }}</p>"),
];

/// A module with templates and catalogs of its own, whichever a test gives it.
#[derive(Clone, Copy)]
struct Shop {
    templates: &'static [(&'static str, &'static str)],
    locales: &'static [(&'static str, &'static str)],
}

fn fixture_locales() -> &'static [(&'static str, &'static str)] {
    rwfw_macros::embed_locales!("tests/fixtures/i18n")
}

impl Shop {
    /// The templates above and the catalog `embed_locales!` compiles from the fixtures: `pt-BR`
    /// alone.
    fn pt_only() -> Self {
        Shop {
            templates: TEMPLATES,
            locales: fixture_locales(),
        }
    }

    fn with_locales(locales: &'static [(&'static str, &'static str)]) -> Self {
        Shop {
            templates: TEMPLATES,
            locales,
        }
    }
}

#[async_trait::async_trait]
impl Module for Shop {
    fn name(&self) -> &str {
        "shop"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route(declare("/greet"), get(greet))
            .route(declare("/note"), get(note))
            .route(declare("/rust"), get(rust))
            .route(declare("/current"), get(current_tag))
            .route(declare("/bare"), get(bare))
            .route(declare("/imported"), get(imported))
            .route(declare("/computed/{key}"), get(computed))
            .route(declare("/only_en"), get(only_en))
            .route(declare("/json"), get(json))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        self.templates
    }

    fn locales(&self) -> &'static [(&'static str, &'static str)] {
        self.locales
    }
}

type Who = Query<HashMap<String, String>>;

fn who(query: &HashMap<String, String>) -> String {
    query.get("who").cloned().unwrap_or_default()
}

async fn greet(v: View, Query(query): Who) -> Response {
    v.render("shop/greet", json!({ "who": who(&query) }))
}

fn page(state: &AppState, name: &str, ctx: minijinja::Value) -> Response {
    match state.view.render_to_string(name, ctx) {
        Ok(html) => Html(html).into_response(),
        Err(error) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("{error:#}"),
        )
            .into_response(),
    }
}

async fn note(State(state): State<AppState>, Query(query): Who) -> Response {
    let text = state
        .view
        .render_to_string(
            "shop/note.txt.j2",
            minijinja::context! { who => who(&query) },
        )
        .unwrap();
    ([(CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response()
}

async fn rust(locale: Locale) -> String {
    locale.t_with(i18n::key!("shop.rust"), &[("x", &"Z")])
}

async fn current_tag() -> String {
    i18n::current().map_or_else(|| "none".to_string(), |locale| locale.tag().to_string())
}

/// No `locale` in the context: `t()` reads the request's.
async fn bare(State(state): State<AppState>) -> Response {
    page(&state, "shop/bare.html.j2", minijinja::context! {})
}

async fn imported(State(state): State<AppState>) -> Response {
    page(&state, "shop/imported.html.j2", minijinja::context! {})
}

async fn computed(
    State(state): State<AppState>,
    axum::extract::Path(key): axum::extract::Path<String>,
) -> Response {
    page(
        &state,
        "shop/computed.html.j2",
        minijinja::context! { key => key },
    )
}

async fn only_en(State(state): State<AppState>) -> Response {
    page(&state, "shop/only_en.html.j2", minijinja::context! {})
}

async fn json() -> axum::Json<serde_json::Value> {
    axum::Json(json!({ "ok": true }))
}

async fn build(
    config: AppConfig,
    shop: Shop,
    resolver: Option<LocaleResolver>,
) -> anyhow::Result<Router> {
    let mut app = RwfwApp::new(config).module(Box::new(shop));
    if let Some(resolver) = resolver {
        app = app.locale(resolver);
    }
    app.build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = Vec::new();
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn builder(locale: &str) -> TestAppBuilder {
    TestApp::builder().config("app.locale", locale)
}

async fn app_with(locale: &str, shop: Shop, resolver: Option<LocaleResolver>) -> TestApp {
    builder(locale)
        .boot(
            async move |config| build(config, shop, resolver).await,
            run_migrations,
        )
        .await
}

async fn boot_error(locale: &str, shop: Shop) -> String {
    let error = builder(locale)
        .try_boot(
            async move |config| build(config, shop, None).await,
            run_migrations,
        )
        .await
        .unwrap_err();
    format!("{error:#}")
}

// -- An app only in pt-BR ---------------------------------------------------------------------

#[rwfw_macros::test]
async fn an_app_only_in_pt_br_boots_and_speaks_it() {
    let app = app_with("pt-BR", Shop::pt_only(), None).await;
    let page = app.get("/shop/greet?who=Ana").await.assert_ok();
    let body = page.text();
    // The apostrophe of the catalog is its own, not `&#x27;`.
    assert!(body.contains("Don't be shy"), "{body}");
    page.assert_header("content-language", "pt-BR")
        .assert_select_text("#g", "Olá, Ana!")
        .assert_select_text("#n", "3 itens")
        .assert_select_text("#l", "pt-BR")
        .assert_select_text("#fw", "Português (Brasil)");
}

#[rwfw_macros::test]
async fn in_a_page_only_the_arguments_are_escaped() {
    let app = app_with("pt-BR", Shop::pt_only(), None).await;
    let page = app
        .get("/shop/greet?who=%3Cscript%3Ealert(1)%3C/script%3E")
        .await
        .assert_ok();
    let body = page.text();
    assert!(
        body.contains("Olá, &lt;script&gt;alert(1)&lt;&#x2f;script&gt;!"),
        "{body}"
    );
    assert!(!body.contains("<script>"), "{body}");
    // The text of the catalog is not escaped, the apostrophe included.
    assert!(body.contains("Don't be shy"), "{body}");
}

#[rwfw_macros::test]
async fn in_a_plain_text_template_nothing_is_escaped() {
    let app = app_with("pt-BR", Shop::pt_only(), None).await;
    let body = app
        .get("/shop/note?who=%3Cb%3E%26")
        .await
        .assert_ok()
        .text();
    assert_eq!(body, "Olá, <b>&!");
}

#[rwfw_macros::test]
async fn rust_translates_with_the_locale_extractor() {
    let app = app_with("pt-BR", Shop::pt_only(), None).await;
    assert_eq!(app.get("/shop/rust").await.assert_ok().text(), "Rust diz Z");
}

#[rwfw_macros::test]
async fn t_reads_the_request_where_the_context_has_no_locale() {
    let app = app_with("pt-BR", Shop::pt_only(), None).await;
    assert_eq!(app.get("/shop/current").await.assert_ok().text(), "pt-BR");
    app.get("/shop/bare")
        .await
        .assert_ok()
        .assert_see("Don't be shy");
    // A macro imported without `with context` does not see `locale` either.
    app.get("/shop/imported")
        .await
        .assert_ok()
        .assert_see("Don't be shy");
}

#[rwfw_macros::test]
async fn a_response_that_is_not_html_has_no_content_language() {
    let app = app_with("pt-BR", Shop::pt_only(), None).await;
    let json = app.get("/shop/json").await.assert_ok();
    assert!(json.header("content-language").is_none());
}

// -- The layers of the app --------------------------------------------------------------------

#[rwfw_macros::test]
async fn the_apps_embed_overrides_the_module() {
    let embed = TemplateEmbed::new(
        |name| {
            (name == "pt-BR.yaml")
                .then(|| Cow::Borrowed(b"shop:\n  apostrophe: \"Do app\"\n".as_slice()))
        },
        || vec![Cow::Borrowed("pt-BR.yaml")],
    );
    let app = builder("pt-BR")
        .boot(
            async move |config| {
                RwfwApp::new(config)
                    .module(Box::new(Shop::pt_only()))
                    .locale_embed(embed)
                    .build()
                    .await
            },
            run_migrations,
        )
        .await;
    app.get("/shop/bare").await.assert_ok().assert_see("Do app");
    // The key the app does not write is the module's.
    assert_eq!(app.get("/shop/rust").await.assert_ok().text(), "Rust diz Z");
}

#[rwfw_macros::test]
async fn the_apps_files_on_disk_override_the_module() {
    let web = std::env::temp_dir().join(format!("rwfw-i18n-web-{}", std::process::id()));
    std::fs::create_dir_all(web.join("locales")).unwrap();
    std::fs::write(
        web.join("locales/pt-BR.yaml"),
        "shop.apostrophe: \"Do disco\"\n",
    )
    .unwrap();
    let app = builder("pt-BR")
        .boot(
            async move |config| {
                RwfwApp::new(config)
                    .module(Box::new(Shop::pt_only()))
                    .web_root(web)
                    .build()
                    .await
            },
            run_migrations,
        )
        .await;
    app.get("/shop/bare")
        .await
        .assert_ok()
        .assert_see("Do disco");
}

// -- The reaction to a missing key ------------------------------------------------------------

const EN_AND_PT: &[(&str, &str)] = &[
    (
        "en.yaml",
        "shop:\n  greeting: \"Hello, {name}!\"\n  apostrophe: \"Don't\"\n  rust: \"Rust says {x}\"\n  only_en: \"Only in English\"\n  items:\n    one: \"{count} item\"\n    other: \"{count} items\"\n",
    ),
    (
        "pt-BR.yaml",
        "shop:\n  greeting: \"Olá, {name}!\"\n  apostrophe: \"Não\"\n  rust: \"Rust diz {x}\"\n  items:\n    one: \"{count} item\"\n    other: \"{count} itens\"\n",
    ),
];

#[rwfw_macros::test]
async fn a_key_that_is_missing_is_a_visible_500_in_a_test() {
    let app = app_with("pt-BR", Shop::pt_only(), None).await;
    app.get("/shop/computed/nope").await.assert_status(500);
    app.get("/shop/computed/apostrophe").await.assert_ok();
}

#[rwfw_macros::test]
async fn a_fallback_to_en_fails_a_test_unless_it_is_not_strict() {
    let app = app_with("pt-BR", Shop::with_locales(EN_AND_PT), None).await;
    app.get("/shop/only_en").await.assert_status(500);

    let relaxed = builder("pt-BR")
        .config("i18n.strict", false)
        .boot(
            async move |config| build(config, Shop::with_locales(EN_AND_PT), None).await,
            run_migrations,
        )
        .await;
    relaxed
        .get("/shop/only_en")
        .await
        .assert_ok()
        .assert_see("Only in English");
}

#[rwfw_macros::test]
async fn with_en_as_the_locale_there_is_no_fallback() {
    let app = app_with("en", Shop::with_locales(EN_AND_PT), None).await;
    app.get("/shop/only_en")
        .await
        .assert_ok()
        .assert_see("Only in English");
}

// -- The hooks that choose the locale ---------------------------------------------------------

fn header_resolver() -> LocaleResolver {
    LocaleResolver::new().from_request(|parts| {
        assert!(
            parts.headers.get("x-boom").is_none(),
            "the app's hook panics on purpose"
        );
        parts
            .headers
            .get("x-locale")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    })
}

#[rwfw_macros::test]
async fn the_first_phase_chooses_by_the_request() {
    let app = app_with("en", Shop::with_locales(EN_AND_PT), Some(header_resolver())).await;
    assert_eq!(
        app.get("/shop/rust").await.assert_ok().text(),
        "Rust says Z"
    );

    let pt = app.get("/shop/rust").header("x-locale", "pt-BR").await;
    assert_eq!(pt.assert_ok().text(), "Rust diz Z");
    // The tag is normalized.
    let underscore = app.get("/shop/rust").header("x-locale", "pt_br").await;
    assert_eq!(underscore.assert_ok().text(), "Rust diz Z");
    // And the rest of the request sees it: the scope, the extractor and the page.
    let current = app.get("/shop/current").header("x-locale", "pt-BR").await;
    assert_eq!(current.assert_ok().text(), "pt-BR");
    app.get("/shop/greet?who=A")
        .header("x-locale", "pt-BR")
        .await
        .assert_ok()
        .assert_header("content-language", "pt-BR")
        .assert_select_text("#l", "pt-BR");
}

#[rwfw_macros::test]
async fn a_tag_that_is_not_one_or_has_no_catalog_is_the_apps_locale() {
    let app = app_with("en", Shop::with_locales(EN_AND_PT), Some(header_resolver())).await;
    for tag in ["../x", "pt-BR\\r", "not a tag", "fr", "ja-JP"] {
        let page = app.get("/shop/rust").header("x-locale", tag).await;
        assert_eq!(page.assert_ok().text(), "Rust says Z", "{tag}");
    }
    let current = app.get("/shop/current").header("x-locale", "fr").await;
    assert_eq!(current.assert_ok().text(), "en");
}

#[rwfw_macros::test]
async fn a_hook_that_panics_is_none() {
    let app = app_with("en", Shop::with_locales(EN_AND_PT), Some(header_resolver())).await;
    let page = app
        .get("/shop/rust")
        .header("x-boom", "1")
        .header("x-locale", "pt-BR")
        .await;
    assert_eq!(page.assert_ok().text(), "Rust says Z");
}

// -- What stops the boot ----------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_module_key_outside_its_prefix_stops_the_boot() {
    const STRAY: &[(&str, &str)] = &[("en.yaml", "shop:\n  ok: fine\nauth:\n  login: no\n")];
    let error = boot_error("en", Shop::with_locales(STRAY)).await;
    assert!(error.contains("outside its own `shop.*`"), "{error}");
    assert!(
        error.contains("`auth.login`") && error.contains("en.yaml:4"),
        "{error}"
    );
}

#[rwfw_macros::test]
async fn a_catalog_that_does_not_parse_stops_the_boot_with_its_line() {
    const BAD: &[(&str, &str)] = &[("en.yaml", "shop:\n  ok: fine\n  count: 12\n")];
    let error = boot_error("en", Shop::with_locales(BAD)).await;
    assert!(
        error.contains("en.yaml:3") && error.contains("a number"),
        "{error}"
    );
}

#[rwfw_macros::test]
async fn a_t_call_to_a_key_that_is_nowhere_stops_the_boot() {
    // `shop.only_en`, `shop.greeting` and the rest are in the templates; this catalog has none.
    const NOTHING: &[(&str, &str)] = &[("en.yaml", "shop:\n  unused: fine\n")];
    let error = boot_error("en", Shop::with_locales(NOTHING)).await;
    assert!(error.contains("t(\"shop.greeting\")"), "{error}");
    assert!(error.contains("greet.html.j2"), "{error}");
}

#[rwfw_macros::test]
async fn a_t_call_without_an_argument_the_text_asks_for_stops_the_boot() {
    const NEEDS: &[(&str, &str)] = &[(
        "en.yaml",
        "shop:\n  greeting: \"Hello, {name} from {place}!\"\n  apostrophe: a\n  rust: b\n  only_en: c\n  items:\n    one: x\n    other: y\n",
    )];
    let error = boot_error("en", Shop::with_locales(NEEDS)).await;
    assert!(error.contains("missing argument `place`"), "{error}");
}

#[rwfw_macros::test]
async fn an_app_locale_that_is_not_a_tag_stops_the_boot() {
    let error = boot_error("not a tag", Shop::pt_only()).await;
    assert!(error.contains("app.locale"), "{error}");
}

const COMPLETE: &[(&str, &str)] = &[
    ("en.yaml", "shop:\n  rust: \"Rust says {x}\"\n"),
    ("pt-BR.yaml", "shop:\n  rust: \"Rust diz {x}\"\n"),
];

#[rwfw_macros::test]
async fn the_catalogs_of_en_and_pt_br_are_complete() {
    let shop = Shop {
        templates: &[],
        locales: COMPLETE,
    };
    let app = app_with("en", shop, None).await;
    i18n::testing::assert_catalog_complete(app.state().catalog(), &["en", "pt-BR"]);
}
