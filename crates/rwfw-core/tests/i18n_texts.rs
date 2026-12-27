//! R38 stage C: the texts of the framework through the catalog. Without `app.locale` they are the
//! ones of before, written out here; with `pt-BR` they are Portuguese. SQLite by default;
//! Postgres with `RWFW_TEST_DATABASE_URL`.

use std::borrow::Cow;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::Html;
use axum::routing::{get, post};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::session_token_hash;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, LocaleResolver};
use rwfw_core::mail::{
    Address, Envelope, MailContext, MailError, Mailable, Value, context, mailable,
};
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::notifications::{DatabaseMessage, Notification, Recipient, Via, notification};
use rwfw_core::reactive::Ctx;
use rwfw_core::routes::declare;
use rwfw_core::scope::Scope;
use rwfw_core::sql::sql;
use rwfw_core::storage::{DirectUpload, FileRule, Form, Rules, StorageError, TicketRequest};
use rwfw_core::testing::{Multipart, TestApp, UserFactory};
use rwfw_core::view::{TemplateEmbed, View};
use rwfw_macros::{ReactiveComponent, input, reactive_actions};
use serde::{Deserialize, Serialize};
use serde_json::json;
use validator::Validate;

const TEMPLATES: &[(&str, &str)] = &[
    (
        "greeter.html.j2",
        "<p>{{ t('rwfw.locale.name') }} / {{ said }}</p>",
    ),
    (
        "widgets.html.j2",
        "<x-upload name=\"cover\" url=\"/shop/uploads\" />",
    ),
    (
        "mail/hello.html.j2",
        "{% extends \"rwfw/mail/layout.html.j2\" %}\
         {% block content %}<p>{{ t('rwfw.locale.name') }}</p>{% endblock %}",
    ),
    // Only a mail that asks for `en` by name takes it.
    ("mail/hello.en.html.j2", "<p>the en file</p>"),
    (
        "mail/hello.subject.txt.j2",
        "{{ t('rwfw.locale.name') }}: {{ name }}",
    ),
];

const APP_EN: &str = "app:\n  name_short: \"The {field} needs {min} letters.\"\n  taken: \"Taken.\"\nerrors:\n  project_archived:\n    title: \"Archived project\"\n";
const APP_PT: &str = "app:\n  name_short: \"O campo {field} pede {min} letras.\"\n  taken: \"Já existe.\"\nerrors:\n  project_archived:\n    title: \"Projeto arquivado\"\nfields:\n  email: \"E-mail\"\n";

fn app_catalogs() -> TemplateEmbed {
    TemplateEmbed::new(
        |name| match name {
            "en.yaml" => Some(Cow::Borrowed(APP_EN.as_bytes())),
            "pt-BR.yaml" => Some(Cow::Borrowed(APP_PT.as_bytes())),
            _ => None,
        },
        || vec![Cow::Borrowed("en.yaml"), Cow::Borrowed("pt-BR.yaml")],
    )
}

#[input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
struct Signup {
    #[allow(dead_code)]
    #[validate(email)]
    email: String,
    #[allow(dead_code)]
    #[validate(length(min = 3, message = "app.name_short"))]
    name: String,
    #[allow(dead_code)]
    #[validate(length(min = 3))]
    nick: String,
    #[allow(dead_code)]
    #[validate(length(min = 8, message = "Password is too short"))]
    password: String,
    #[allow(dead_code)]
    age: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Hello {
    to: Address,
    name: String,
    locale: Option<String>,
}

#[mailable(name = "shop.hello", template = "shop/mail/hello")]
impl Mailable for Hello {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Envelope subject")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! { name => self.name })
    }

    fn preview() -> Self {
        hello("ana@example.com", None)
    }

    fn locale(&self) -> Option<String> {
        self.locale.clone()
    }
}

fn hello(email: &str, locale: Option<&str>) -> Hello {
    Hello {
        to: Address::parse(email).unwrap(),
        name: "Ana".into(),
        locale: locale.map(str::to_string),
    }
}

/// A notification in the bell, so that the bell's route renders.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Shipped;

#[notification(name = "shop.shipped")]
impl Notification for Shipped {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new("Shipped")
    }
}

/// A component whose action keeps the locale it ran in.
#[derive(Debug, Serialize, Deserialize, ReactiveComponent)]
#[reactive(name = "greeter", template = "shop/greeter")]
struct Greeter {
    said: String,
}

#[reactive_actions]
impl Greeter {
    #[action]
    fn say(&mut self, _ctx: &Ctx<'_>) {
        self.said = i18n::current().map_or_else(String::new, |locale| locale.tag().to_string());
    }
}

async fn greeter(v: View) -> Html<String> {
    Html(v.reactive(&Greeter {
        said: "first".into(),
    }))
}

/// mod-auth's tables of users and sessions, as the core reads them.
struct Accounts;

#[async_trait::async_trait]
impl Module for Accounts {
    fn name(&self) -> &str {
        "auth"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::with_sqlite(
                "202612240101",
                "create_auth_users",
                "CREATE TABLE auth_users (id UUID PRIMARY KEY, name VARCHAR(255) NOT NULL,
                     email VARCHAR(255) NOT NULL UNIQUE, password_hash VARCHAR(255),
                     created_at TIMESTAMPTZ NOT NULL, updated_at TIMESTAMPTZ NOT NULL,
                     email_verified_at TIMESTAMPTZ, second_factor_at TIMESTAMPTZ, blocked_at TIMESTAMPTZ, blocked_by TEXT, blocked_reason TEXT)",
                "CREATE TABLE auth_users (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL,
                     email TEXT NOT NULL UNIQUE, password_hash TEXT, created_at TEXT NOT NULL,
                     updated_at TEXT NOT NULL, email_verified_at TEXT,
                     second_factor_at TEXT, blocked_at TEXT, blocked_by TEXT, blocked_reason TEXT)",
            ),
            Migration::new(
                "202612240102",
                "create_auth_sessions",
                "CREATE TABLE auth_sessions (token VARCHAR(64) PRIMARY KEY, user_id UUID NOT NULL,
                     expires_at TIMESTAMPTZ NOT NULL, created_at TIMESTAMPTZ, auth_method TEXT,
                     authenticated_at TIMESTAMPTZ, second_factor_at TIMESTAMPTZ,
                     confirmed_at TIMESTAMPTZ)",
            ),
            Migration::with_sqlite(
                "202612240103",
                "create_auth_roles",
                "CREATE TABLE auth_roles (id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
                     name VARCHAR(255) NOT NULL UNIQUE, description TEXT,
                     updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
                "CREATE TABLE auth_roles (
                     id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
                     name TEXT NOT NULL UNIQUE, description TEXT,
                     updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')))",
            ),
            Migration::new(
                "202612240104",
                "create_auth_user_roles",
                "CREATE TABLE auth_user_roles (user_id UUID NOT NULL, role_id UUID NOT NULL,
                     PRIMARY KEY (user_id, role_id))",
            ),
            Migration::with_sqlite(
                "202612240105",
                "create_auth_permissions",
                "CREATE TABLE auth_permissions (id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
                     name VARCHAR(255) NOT NULL UNIQUE, description TEXT,
                     updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
                "CREATE TABLE auth_permissions (
                     id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
                     name TEXT NOT NULL UNIQUE, description TEXT,
                     updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')))",
            ),
            Migration::new(
                "202612240106",
                "create_auth_role_permissions",
                "CREATE TABLE auth_role_permissions (role_id UUID NOT NULL,
                     permission_id UUID NOT NULL, PRIMARY KEY (role_id, permission_id))",
            ),
        ]
    }
}

/// A user with a session, whose cookie goes with the next requests of `app`.
async fn sign_in(app: &TestApp) {
    let user = UserFactory::new().create(app).await;
    let hash = session_token_hash("the-session");
    let id = user.id;
    let expires = app.now() + chrono::TimeDelta::hours(1);
    sql!("INSERT INTO auth_sessions (token, user_id, expires_at) VALUES ({hash}, {id}, {expires})")
        .execute(app.db())
        .await
        .unwrap();
    app.set_cookie("rwfw_session", "the-session");
}

struct Shop;

#[async_trait::async_trait]
impl Module for Shop {
    fn name(&self) -> &str {
        "shop"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route(declare("/signup"), post(|_: Signup| async { "ok" }))
            .route(declare("/manual"), get(manual))
            .route(declare("/storage/{kind}"), get(storage))
            .route(declare("/attach"), post(attach))
            .route(declare("/ticket"), get(ticket))
            .route(declare("/widgets"), get(widgets))
            .route(declare("/greeter"), get(greeter))
            .route(declare("/bell/{unseen}"), get(bell))
            .route(
                declare("/archived"),
                get(|| async { refused("project_archived") }),
            )
            .route(declare("/unnamed"), get(|| async { refused("no_texts") }))
            .route(declare("/send/{email}"), get(send))
            .route(declare("/send_as_app/{email}"), get(send_as_app))
    }

    fn templates(&self) -> &'static [(&'static str, &'static str)] {
        TEMPLATES
    }
}

fn refused(code: &'static str) -> Result<&'static str, AppError> {
    Err(AppError::public(StatusCode::CONFLICT, code))
}

async fn manual() -> Result<&'static str, AppError> {
    Err(AppError::Validation(
        [
            (
                "email".to_string(),
                vec!["app.taken".to_string(), "Plain text.".to_string()],
            ),
            (
                "title".to_string(),
                vec!["rwfw.validation.required".to_string()],
            ),
        ]
        .into(),
    ))
}

async fn storage(Path(kind): Path<String>) -> Result<&'static str, AppError> {
    let error = match kind.as_str() {
        "too_large" => StorageError::TooLarge { max: 5 },
        "type_not_allowed" => StorageError::TypeNotAllowed("text/plain".into()),
        "type_mismatch" => StorageError::TypeMismatch("image/png".into()),
        "empty" => StorageError::Empty,
        "not_pending" => StorageError::NotPending,
        "invalid_ticket" => StorageError::InvalidTicket,
        "upload_missing" => StorageError::UploadMissing,
        "too_many_tickets" => StorageError::TooManyTickets,
        _ => StorageError::UploadMismatch,
    };
    Err(error.field("cover"))
}

/// A required file, up to two optional ones and no other field.
async fn attach(State(state): State<AppState>, form: Form) -> Result<&'static str, AppError> {
    let rules = Rules::new()
        .file("main", FileRule::new("docs"))
        .file("docs", FileRule::new("docs").max_count(2).optional());
    form.read(&state.storage, rules).await?;
    Ok("ok")
}

/// The URL of a ticket for a PNG of 12 bytes.
async fn ticket(State(state): State<AppState>) -> Result<String, AppError> {
    let request = TicketRequest {
        filename: "a.png".into(),
        content_type: "image/png".into(),
        byte_size: 12,
    };
    let ticket = state
        .storage
        .direct_upload(&Scope::new(), DirectUpload::new("docs", &request))
        .await
        .map_err(|error| error.field("file"))?;
    Ok(ticket.url)
}

async fn widgets(State(state): State<AppState>) -> Html<String> {
    Html(
        state
            .view
            .render_to_string("shop/widgets", context! {})
            .unwrap(),
    )
}

async fn bell(State(state): State<AppState>, Path(unseen): Path<u32>) -> Html<String> {
    let items: Vec<Value> = (0..unseen)
        .map(|_| context! { title => "T", read_url => "/r" })
        .collect();
    let ctx = context! {
        frame => "rwfw-bell-x",
        unseen => unseen,
        badge => unseen.to_string(),
        items => items,
    };
    Html(
        state
            .view
            .render_to_string("rwfw/notifications/bell", ctx)
            .unwrap(),
    )
}

async fn send(State(state): State<AppState>, Path(email): Path<String>) -> &'static str {
    state.mail.send(hello(&email, None)).await.unwrap();
    "sent"
}

async fn send_as_app(State(state): State<AppState>, Path(email): Path<String>) -> &'static str {
    let mail = state.mail.send(hello(&email, None));
    state.default_locale().scope(mail).await.unwrap();
    "sent"
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Accounts), Box::new(Shop)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

/// The app with `app.locale`, or without the setting at all, which chooses the locale of a
/// request by the `x-lang` header.
async fn boot(locale: Option<&str>) -> TestApp {
    let mut builder = TestApp::builder()
        .config("app.title", "Shop")
        .config("app.url", "https://shop.example.com/")
        .config("mail.from", "Shop <noreply@shop.example.com>")
        .config("storage.default", "files")
        .config("storage.disks.files.driver", "local")
        .config("storage.disks.files.root", "storage/files");
    if let Some(locale) = locale {
        builder = builder.config("app.locale", locale);
    }
    builder
        .boot(
            async move |config| {
                let resolver = LocaleResolver::new()
                    .from_request(|parts| {
                        parts
                            .headers
                            .get("x-lang")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string)
                    })
                    .for_user(|user| async move {
                        user.headers
                            .get("x-user-lang")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string)
                    });
                RwfwApp::new(config)
                    .module(Box::new(Accounts))
                    .module(Box::new(Shop))
                    .locale_embed(app_catalogs())
                    .locale(resolver)
                    .build()
                    .await
            },
            run_migrations,
        )
        .await
}

#[rwfw_macros::test]
async fn the_frameworks_catalogs_are_complete() {
    let app = TestApp::builder()
        .config("app.url", "https://shop.example.com/")
        .config("mail.from", "Shop <noreply@shop.example.com>")
        .boot(
            async move |config| RwfwApp::new(config).module(Box::new(Shop)).build().await,
            run_migrations,
        )
        .await;
    i18n::testing::assert_catalog_complete(app.state().catalog(), &["en", "pt-BR"]);
}

// -- Validation -------------------------------------------------------------------------------

async fn field_errors(app: &TestApp, body: serde_json::Value) -> serde_json::Value {
    let response = app
        .post("/shop/signup")
        .json(&body)
        .await
        .assert_status(422);
    response.json_value()["errors"].clone()
}

fn bad_signup() -> serde_json::Value {
    json!({ "email": "x", "name": "a", "nick": "a", "password": "a", "age": 1 })
}

#[rwfw_macros::test]
async fn validation_without_app_locale_reads_as_before() {
    let app = boot(None).await;
    assert_eq!(
        field_errors(&app, bad_signup()).await,
        json!({
            "email": ["Invalid value for email"],
            "name": ["The name needs 3 letters."],
            "nick": ["Invalid value for nick"],
            "password": ["Password is too short"],
        })
    );
    assert_eq!(
        field_errors(&app, json!({ "name": "abc" })).await,
        json!({ "email": ["The email field is required."] })
    );
    let mut body = bad_signup();
    body["age"] = json!("old");
    assert_eq!(
        field_errors(&app, body).await,
        json!({ "age": ["Invalid value for age"] })
    );
}

#[rwfw_macros::test]
async fn validation_in_pt_br() {
    let app = boot(Some("pt-BR")).await;
    let expected = json!({
        "email": ["Informe um e-mail válido no campo E-mail."],
        "name": ["O campo name pede 3 letras."],
        "nick": ["O campo nick está com um tamanho fora do permitido."],
        "password": ["Password is too short"],
    });
    assert_eq!(field_errors(&app, bad_signup()).await, expected);
    let precognitive = app
        .post("/shop/signup")
        .header("precognition", "true")
        .json(&bad_signup())
        .await
        .assert_status(422);
    assert_eq!(precognitive.json_value()["errors"], expected);
    assert_eq!(
        field_errors(&app, json!({ "name": "abc" })).await,
        json!({ "email": ["Preencha o campo E-mail."] })
    );
    let mut body = bad_signup();
    body["age"] = json!("old");
    assert_eq!(
        field_errors(&app, body).await,
        json!({ "age": ["O campo age tem um valor inválido."] })
    );
}

#[rwfw_macros::test]
async fn a_validation_error_built_by_hand_translates_its_keys() {
    let app = boot(None).await;
    app.get("/shop/manual")
        .await
        .assert_status(422)
        .assert_json("/errors/email", json!(["Taken.", "Plain text."]))
        .assert_json("/errors/title", json!(["Invalid value for title"]));
    app.get("/shop/manual")
        .header("x-lang", "pt-BR")
        .await
        .assert_status(422)
        .assert_json("/errors/email", json!(["Já existe.", "Plain text."]))
        .assert_json("/errors/title", json!(["Preencha o campo title."]));
}

// -- Error pages ------------------------------------------------------------------------------

async fn page(app: &TestApp, path: &str, status: u16, title: &str, text: &str, home: &str) {
    app.get(path)
        .header(header::ACCEPT.as_str(), "text/html")
        .await
        .assert_status(status)
        .assert_select_text("h1", title)
        .assert_see(text)
        .assert_select_text("nav a", home);
}

#[rwfw_macros::test]
async fn the_error_pages_in_both_languages() {
    let app = boot(None).await;
    let text = "The page you asked for does not exist.";
    page(&app, "/shop/nope", 404, "Page not found", text, "Home").await;
    let text = "What you tried to change is in another state now.";
    page(
        &app,
        "/shop/archived",
        409,
        "Archived project",
        text,
        "Home",
    )
    .await;
    page(&app, "/shop/unnamed", 409, "This changed", text, "Home").await;

    let app = boot(Some("pt-BR")).await;
    let text = "A página que você pediu não existe.";
    page(
        &app,
        "/shop/nope",
        404,
        "Página não encontrada",
        text,
        "Início",
    )
    .await;
    let text = "O que você tentou mudar está diferente agora.";
    page(
        &app,
        "/shop/archived",
        409,
        "Projeto arquivado",
        text,
        "Início",
    )
    .await;
    page(&app, "/shop/unnamed", 409, "Algo mudou", text, "Início").await;
}

// -- Storage, the bell and the upload ---------------------------------------------------------

#[rwfw_macros::test]
async fn the_storage_field_errors_in_both_languages() {
    let cases = [
        (
            "too_large",
            "the file is larger than 5 bytes",
            "O arquivo passa do limite de 5 bytes.",
        ),
        (
            "type_not_allowed",
            "files of type text/plain are not accepted",
            "Arquivos do tipo text/plain não são aceitos.",
        ),
        (
            "type_mismatch",
            "the file is not image/png",
            "O arquivo não é do tipo image/png.",
        ),
        ("empty", "the file is empty", "O arquivo está vazio."),
        (
            "not_pending",
            "the upload is no longer pending: send it again",
            "Este envio expirou. Envie o arquivo de novo.",
        ),
        (
            "invalid_ticket",
            "the upload ticket is invalid",
            "Não deu para validar este envio. Envie o arquivo de novo.",
        ),
        (
            "upload_missing",
            "the file was not uploaded",
            "O arquivo não foi enviado.",
        ),
        (
            "upload_mismatch",
            "the uploaded file does not match what was declared",
            "O arquivo enviado não é o mesmo que foi escolhido.",
        ),
    ];
    let app = boot(None).await;
    app.get("/shop/storage/too_many_tickets")
        .await
        .assert_status(429)
        .assert_json(
            "/errors/cover/0",
            "too many uploads waiting: finish or discard the ones in progress",
        );
    app.get("/shop/storage/too_many_tickets")
        .header("x-lang", "pt-BR")
        .await
        .assert_status(429)
        .assert_json(
            "/errors/cover/0",
            "Há envios demais esperando. Termine ou descarte os que estão em andamento.",
        );
    for (kind, en, pt) in cases {
        let path = format!("/shop/storage/{kind}");
        app.get(&path)
            .await
            .assert_status(422)
            .assert_json("/errors/cover/0", en);
        app.get(&path)
            .header("x-lang", "pt-BR")
            .await
            .assert_status(422)
            .assert_json("/errors/cover/0", pt);
    }
}

#[rwfw_macros::test]
async fn the_bell_and_the_upload_in_both_languages() {
    let app = boot(None).await;
    app.get("/shop/widgets")
        .await
        .assert_ok()
        .assert_see("data-empty=\"The file is empty.\"")
        .assert_see("data-failed=\"The upload failed. Try again.\"")
        .assert_see("data-uploading=\"Uploading…\"")
        .assert_see("data-busy=\"Wait for the upload to finish.\"")
        .assert_see("<noscript>Uploading a file needs JavaScript.</noscript>");
    app.get("/shop/bell/2")
        .await
        .assert_ok()
        .assert_see("aria-label=\"Notifications: 2 new\"")
        .assert_see("<button type=\"submit\">Mark all as read</button>");
    app.get("/shop/bell/0")
        .await
        .assert_ok()
        .assert_see("aria-label=\"Notifications\"")
        .assert_see("No notifications.");

    app.get("/shop/widgets")
        .header("x-lang", "pt-BR")
        .await
        .assert_ok()
        .assert_see("data-empty=\"O arquivo está vazio.\"")
        .assert_see("data-busy=\"Espere o envio terminar.\"");
    app.get("/shop/bell/1")
        .header("x-lang", "pt-BR")
        .await
        .assert_ok()
        .assert_see("aria-label=\"Notificações: 1 nova\"")
        .assert_see("Marcar todas como lidas");
    app.get("/shop/bell/0")
        .header("x-lang", "pt-BR")
        .await
        .assert_ok()
        .assert_see("Nenhuma notificação.");
}

// -- The messages of a file field ------------------------------------------------------------

#[rwfw_macros::test]
async fn the_form_and_the_put_of_an_upload_speak_the_locale() {
    let app = boot(None).await;
    let file = |form: Multipart, name: &str| form.file(name, "a.txt", "text/plain", "a");
    let many =
        |name: &str, count: usize| (0..count).fold(Multipart::new(), |form, _| file(form, name));
    let long = "a".repeat(65 * 1024);
    let cases = [
        (
            Multipart::new(),
            "main",
            "choose a file",
            "Escolha um arquivo.",
        ),
        (
            file(Multipart::new(), "other"),
            "other",
            "this field does not take a file",
            "Este campo não aceita arquivo.",
        ),
        (
            many("main", 2),
            "main",
            "send one file",
            "Envie um arquivo só.",
        ),
        (
            many("docs", 3),
            "docs",
            "send at most 2 files",
            "Envie no máximo 2 arquivos.",
        ),
        (
            Multipart::new().text("title", &long),
            "title",
            "the text is longer than 64 KiB",
            "O texto passa de 64 KiB.",
        ),
    ];
    for (form, field, en, pt) in cases {
        let pointer = format!("/errors/{field}/0");
        app.post("/shop/attach")
            .accept_json()
            .multipart(form.clone())
            .await
            .assert_status(422)
            .assert_json(&pointer, en);
        app.post("/shop/attach")
            .accept_json()
            .header("x-lang", "pt-BR")
            .multipart(form)
            .await
            .assert_status(422)
            .assert_json(&pointer, pt);
    }

    let url = app.get("/shop/ticket").await.assert_ok().text();
    for (language, message) in [
        ("en", "the file does not match its upload ticket"),
        (
            "pt-BR",
            "O arquivo não é o mesmo que foi escolhido. Envie o arquivo de novo.",
        ),
    ] {
        app.put(&url)
            .header("x-lang", language)
            .header("content-length", "1")
            .body("a", "text/plain")
            .await
            .assert_status(400)
            .assert_json("/errors/file/0", message);
    }
}

// -- The framework's own routes ---------------------------------------------------------------

#[rwfw_macros::test]
async fn the_bell_route_takes_the_locale_of_the_request_and_of_the_user() {
    let app = boot(None).await;
    sign_in(&app).await;
    let bell = "/__rwfw/notifications/bell";
    app.get(bell)
        .await
        .assert_ok()
        .assert_header("content-language", "en")
        .assert_see("No notifications.");
    app.get(bell)
        .header("x-lang", "pt-BR")
        .await
        .assert_ok()
        .assert_header("content-language", "pt-BR")
        .assert_see("Nenhuma notificação.");
    app.get(bell)
        .header("x-user-lang", "pt-BR")
        .await
        .assert_ok()
        .assert_header("content-language", "pt-BR")
        .assert_see("Nenhuma notificação.");
}

async fn say(app: &TestApp, header: (&str, &str)) -> String {
    let page = app
        .get("/shop/greeter")
        .header(header.0, header.1)
        .await
        .assert_ok()
        .text();
    let marker = "data-reactive-token=\"";
    let rest = &page[page.find(marker).expect("a token") + marker.len()..];
    let token = &rest[..rest.find('"').expect("the end of the token")];
    assert!(page.contains("Português (Brasil) / first"), "{page}");
    app.post("/__rwfw/reactive/actions")
        .header(header.0, header.1)
        .json(&json!({ "token": token, "act": "say", "params": {} }))
        .await
        .assert_ok()
        .text()
}

#[rwfw_macros::test]
async fn a_reactive_action_speaks_the_language_of_its_page() {
    let app = boot(None).await;
    let answer = say(&app, ("x-lang", "pt-BR")).await;
    assert!(answer.contains("Português (Brasil) / pt-BR"), "{answer}");
    sign_in(&app).await;
    let answer = say(&app, ("x-user-lang", "pt-BR")).await;
    assert!(answer.contains("Português (Brasil) / pt-BR"), "{answer}");
}

// -- Mail -------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_mail_without_app_locale_is_the_one_from_before() {
    let app = boot(None).await;
    let mail = app.mail().render(hello("ana@example.com", None)).await;
    let html = mail.html().unwrap();
    assert!(html.contains("<html lang=\"en\">"), "{html}");
    assert!(!html.contains("the en file"), "{html}");
    assert!(html.contains("<title>English: Ana</title>"), "{html}");
    assert_eq!(mail.subject(), "English: Ana");
    assert_eq!(mail.header("Content-Language"), None);

    // The Mailable's own `en` does take the file of `en`.
    let mail = app
        .mail()
        .render(hello("ana@example.com", Some("en")))
        .await;
    assert!(mail.html().unwrap().contains("the en file"));
}

#[rwfw_macros::test]
async fn a_mail_takes_app_locale() {
    let app = boot(Some("pt-BR")).await;
    let mail = app.mail().render(hello("ana@example.com", None)).await;
    let html = mail.html().unwrap();
    assert!(html.contains("<html lang=\"pt-BR\">"), "{html}");
    assert_eq!(mail.subject(), "Português (Brasil): Ana");
    assert_eq!(mail.header("Content-Language"), Some("pt-BR"));
}

#[rwfw_macros::test]
async fn a_queued_mail_takes_the_locale_of_who_enqueued_it() {
    let app = boot(None).await;
    app.get("/shop/send/a@example.com")
        .header("x-lang", "pt-BR")
        .await
        .assert_ok();
    app.get("/shop/send_as_app/b@example.com")
        .header("x-lang", "pt-BR")
        .await
        .assert_ok();
    app.jobs().drain().await;
    let asked = app.mail().last_to("a@example.com");
    assert_eq!(asked.subject(), "Português (Brasil): Ana");
    assert_eq!(asked.header("Content-Language"), Some("pt-BR"));
    // Sent inside `Locale::scope` with `app.locale`.
    assert_eq!(
        app.mail().last_to("b@example.com").subject(),
        "English: Ana"
    );
}

#[rwfw_macros::test]
async fn a_subject_with_a_line_break_adds_no_header() {
    let app = boot(None).await;
    let mut value = hello("ana@example.com", None);
    value.name = "x\r\nBcc: evil@example.com\0".into();
    let mail = app.mail().render(value).await;
    assert_eq!(mail.subject(), "English: x  Bcc: evil@example.com");
    assert!(mail.bcc().is_empty());
    assert!(
        !mail
            .envelope_recipients()
            .iter()
            .any(|to| to.contains("evil"))
    );
}
