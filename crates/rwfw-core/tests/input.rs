//! `#[input]` in a real app (R12): authorization, the body, validation, and a form that fails
//! going back to its page with `errors` and `old` through the `rwfw_flash` table. The app runs
//! in the test harness (R14), with a factory of its own: the core has no `build_router`.

use axum::Router;
use axum::extract::Request;
use axum::http::Method;
use axum::http::header::SET_COOKIE;
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::CurrentUser;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use rwfw_core::migration::MigrationReport;
use rwfw_core::module::Module;
use rwfw_core::testing::{TestApp, TestRequest, TestResponse};
use rwfw_core::view::RedirectExt;
use rwfw_core::view::shared::SharedProps;
use rwfw_macros::input;
use sea_orm::{ConnectionTrait, Statement};
use serde_json::{Value, json};
use std::collections::HashMap;
use validator::Validate;

#[input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
struct Contact {
    #[validate(length(min = 1, message = "Name is required"))]
    name: String,
    #[validate(email(message = "Email is invalid"))]
    email: String,
    #[serde(default)]
    #[allow(dead_code)]
    password: String,
}

#[input(authorize = can("notes.create"))]
#[derive(Debug, serde::Deserialize, Validate)]
struct Note {
    #[validate(length(min = 1, message = "Text is required"))]
    text: String,
}

#[input(authorize = authenticated)]
#[derive(Debug, serde::Deserialize, Validate)]
struct Profile {
    #[allow(dead_code)]
    name: String,
}

async fn owns_post(auth: &mut Authorize<'_>) -> Result<bool, AppError> {
    let id: i32 = auth.path().await?;
    Ok(auth.user().is_some() && id == 7)
}

#[input(authorize = owns_post)]
#[derive(Debug, serde::Deserialize, Validate)]
struct EditPost {
    #[allow(dead_code)]
    title: String,
}

struct Pages;

#[async_trait::async_trait]
impl Module for Pages {
    fn name(&self) -> &str {
        "t"
    }

    fn routes(&self) -> Router<AppState> {
        use axum::routing::{get, post, put};
        Router::new()
            .route("/page", get(page))
            .route(
                "/contact",
                post(|input: Contact| async move {
                    Redirect::to("/t/thanks").with_success(format!("Thanks, {}", input.name))
                }),
            )
            .route(
                "/signup",
                post(|input: Contact| async move {
                    let taken = HashMap::from([(
                        "email".to_string(),
                        vec![format!("{} is already registered", input.email)],
                    )]);
                    Err::<Response, _>(AppError::Validation(taken))
                }),
            )
            .route("/notes", post(|_: Note| async { "noted" }))
            .route("/profile", post(|_: Profile| async { "saved" }))
            .route("/posts/{id}", put(|_: EditPost| async { "edited" }))
            .route(
                "/own",
                post(|| async {
                    (
                        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                        "the handler's own page",
                    )
                }),
            )
            .layer(axum::middleware::from_fn(test_user))
    }

    fn api_routes(&self) -> Option<Router<AppState>> {
        Some(Router::new().route(
            "/contact",
            axum::routing::post(|_: Contact| async { "sent" }),
        ))
    }
}

/// What a page gets: the shared props.
async fn page(axum::Extension(shared): axum::Extension<SharedProps>) -> axum::Json<Value> {
    axum::Json(shared.0)
}

/// `x-test-user: perm1,perm2` signs a user in for the request.
async fn test_user(mut request: Request, next: Next) -> Response {
    let permissions = request
        .headers()
        .get("x-test-user")
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        });
    if let Some(permissions) = permissions {
        request.extensions_mut().insert(
            CurrentUser::new(uuid::Uuid::nil(), "Ana", "ana@example.test").permissions(permissions),
        );
    }
    next.run(request).await
}

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Pages)).build().await
}

/// The framework's tables, `rwfw_flash` among them; `Pages` has none of its own.
async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let report = rwfw_core::migration::run_pending_migrations(&db, &[]).await;
    let _ = db.close().await;
    report
}

/// No table at all: a form error has no `rwfw_flash` to go to.
async fn run_no_migrations(_: &AppConfig) -> anyhow::Result<MigrationReport> {
    Ok(MigrationReport::default())
}

async fn app() -> TestApp {
    TestApp::boot(build_router, run_migrations).await
}

async fn app_without_tables() -> TestApp {
    TestApp::boot(build_router, run_no_migrations).await
}

/// A form Turbo posts from `/t/page`; `user` signs in a user with these permissions.
fn post_form(
    app: &TestApp,
    method: Method,
    path: &str,
    body: &str,
    user: Option<&str>,
) -> TestRequest {
    let request = app
        .request(method, path)
        .from("/t/page")
        .accept_turbo_stream()
        .body(body.to_string(), "application/x-www-form-urlencoded");
    match user {
        Some(user) => request.header("x-test-user", user),
        None => request,
    }
}

/// The props `/t/page` got.
async fn page_props(app: &TestApp) -> Value {
    app.get("/t/page").await.assert_ok().json_value()
}

/// The `rwfw_flash` cookie the response sets, attributes included.
fn flash_cookie(response: &TestResponse) -> Option<String> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("rwfw_flash="))
        .map(str::to_string)
}

async fn stored(app: &TestApp) -> Vec<String> {
    let db = app.db();
    db.query_all(Statement::from_string(
        db.get_database_backend(),
        "SELECT data FROM rwfw_flash".to_string(),
    ))
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.try_get::<String>("", "data").unwrap())
    .collect()
}

#[rwfw_macros::test(app = app)]
async fn a_form_with_errors_goes_back_to_its_page_with_errors_and_old(app: TestApp) {
    post_form(
        &app,
        Method::POST,
        "/t/contact",
        "_csrf=tok&name=&email=not-an-email&password=hunter2",
        None,
    )
    .await
    .assert_status(303)
    .assert_redirect("/t/page")
    .assert_errors(&["name", "email"]);
    // The cookie holds a random token (hex), never what was sent.
    let token = app.cookie("rwfw_flash").expect("the flash cookie");
    assert!(!token.contains("not-an-email"));

    let stored = stored(&app).await;
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].contains("hunter2") && !stored[0].contains("_csrf"));

    let page = page_props(&app).await;
    assert_eq!(page["errors"]["name"], "Name is required");
    assert_eq!(page["errors"]["email"], "Email is invalid");
    assert_eq!(page["old"], json!({ "name": "", "email": "not-an-email" }));
    // The page took the flash and cleared the cookie.
    assert_eq!(app.cookie("rwfw_flash"), None);

    // The same token again finds nothing: the page showed the row (it stays, bound to that
    // render, for the stream's refresh), so the cookie's token no longer reads it (R37).
    app.set_cookie("rwfw_flash", &token);
    let again = page_props(&app).await;
    assert_eq!(again["errors"], json!({}));
    assert_eq!(again["old"], json!({}));
}

#[rwfw_macros::test(app = app)]
async fn a_valid_form_reaches_the_handler_and_its_flash_reaches_the_next_page(app: TestApp) {
    post_form(
        &app,
        Method::POST,
        "/t/contact",
        "name=Ana&email=ana%40example.test",
        None,
    )
    .await
    .assert_status(303)
    .assert_redirect("/t/thanks")
    .assert_flash("success", "Thanks, Ana")
    .assert_no_errors();
    let page = page_props(&app).await;
    assert_eq!(page["flash"]["success"], "Thanks, Ana");
    assert_eq!(page["errors"], json!({}));
}

#[rwfw_macros::test(app = app)]
async fn an_error_from_the_handler_goes_back_the_same_way(app: TestApp) {
    post_form(
        &app,
        Method::POST,
        "/t/signup",
        "name=Ana&email=ana%40example.test&password=x",
        None,
    )
    .await
    .assert_status(303)
    .assert_errors(&["email"]);
    let page = page_props(&app).await;
    assert_eq!(
        page["errors"]["email"],
        "ana@example.test is already registered"
    );
    assert_eq!(page["old"]["email"], "ana@example.test");
    assert!(page["old"].get("password").is_none());
}

#[rwfw_macros::test(app = app)]
async fn the_back_field_names_the_page(app: TestApp) {
    post_form(
        &app,
        Method::POST,
        "/t/contact",
        "_back=%2Ft%2Fother%3Fstep%3D2&name=",
        None,
    )
    .await
    .assert_redirect("/t/other?step=2");
    post_form(
        &app,
        Method::POST,
        "/t/contact",
        "_back=https%3A%2F%2Fevil.test%2F&name=",
        None,
    )
    .await
    .assert_redirect("/t/page");
}

#[rwfw_macros::test(app = app)]
async fn a_prefetch_leaves_the_errors_for_the_page(app: TestApp) {
    post_form(
        &app,
        Method::POST,
        "/t/contact",
        "name=&email=a%40b.test",
        None,
    )
    .await
    .assert_errors(&["name"]);
    let token = app.cookie("rwfw_flash").expect("the flash cookie");

    let prefetched = app
        .get("/t/page")
        .header("x-sec-purpose", "prefetch")
        .await
        .assert_ok();
    assert_eq!(prefetched.json_value()["errors"], json!({}));
    assert_eq!(flash_cookie(&prefetched), None);
    assert_eq!(app.cookie("rwfw_flash"), Some(token));

    let page = page_props(&app).await;
    assert_eq!(page["errors"]["name"], "Name is required");
}

#[rwfw_macros::test(app = app)]
async fn an_api_gets_422_json(app: TestApp) {
    let response = app
        .post("/api/t/contact")
        .json(&json!({ "name": "", "email": "bad" }))
        .await
        .assert_unprocessable()
        .assert_json("/errors/name", json!(["Name is required"]))
        .assert_errors(&["name", "email"]);
    assert_eq!(flash_cookie(&response), None);

    // A form body that asks for JSON gets JSON too.
    app.post("/t/contact")
        .accept_json()
        .form(&[("name", "")])
        .await
        .assert_unprocessable();
    assert!(stored(&app).await.is_empty());
}

#[rwfw_macros::test(app = app)]
async fn authorization_comes_first(app: TestApp) {
    post_form(&app, Method::POST, "/t/notes", "text=", None)
        .await
        .assert_status(303)
        .assert_redirect("/auth/login?return_to=%2Ft%2Fpage");

    // Without the permission the body is never validated: 403, not the missing text.
    post_form(&app, Method::POST, "/t/notes", "text=", Some("other"))
        .await
        .assert_forbidden();
    assert!(stored(&app).await.is_empty());

    post_form(
        &app,
        Method::POST,
        "/t/notes",
        "text=hi",
        Some("notes.create"),
    )
    .await
    .assert_ok();

    app.post("/t/profile")
        .json(&json!({ "name": "Ana" }))
        .await
        .assert_status(401);
    post_form(&app, Method::POST, "/t/profile", "name=Ana", Some(""))
        .await
        .assert_ok();
}

#[rwfw_macros::test(app = app)]
async fn a_rule_of_the_app_reads_the_route(app: TestApp) {
    post_form(&app, Method::PUT, "/t/posts/7", "title=x", Some(""))
        .await
        .assert_ok();
    post_form(&app, Method::PUT, "/t/posts/8", "title=x", Some(""))
        .await
        .assert_forbidden();
    post_form(&app, Method::PUT, "/t/posts/7", "title=x", None)
        .await
        .assert_redirect("/auth/login?return_to=%2Ft%2Fpage");
}

#[rwfw_macros::test(app = app)]
async fn a_page_the_handler_renders_itself_is_left_alone(app: TestApp) {
    let response = post_form(&app, Method::POST, "/t/own", "a=1", None)
        .await
        .assert_unprocessable()
        .assert_see("the handler's own page");
    assert_eq!(flash_cookie(&response), None);
}

#[rwfw_macros::test(app = app_without_tables)]
async fn without_the_migration_a_form_error_stays_a_422(app: TestApp) {
    let response = post_form(&app, Method::POST, "/t/contact", "name=", None)
        .await
        .assert_unprocessable();
    assert_eq!(flash_cookie(&response), None);
    let response = post_form(
        &app,
        Method::POST,
        "/t/contact",
        "name=Ana&email=ana%40example.test",
        None,
    )
    .await
    .assert_status(303);
    assert_eq!(flash_cookie(&response), None);
}

#[allow(dead_code)]
fn handlers_take_the_input_last(input: Contact) -> impl IntoResponse {
    input.name
}
