//! `#[input]` in a real app (R12): authorization, the body, validation, and a form that fails
//! going back to its page with `errors` and `old` through the `rwfw_flash` table.

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::http::header::{ACCEPT, CONTENT_TYPE, COOKIE, HOST, LOCATION, REFERER, SET_COOKIE};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::CurrentUser;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use rwfw_core::module::Module;
use rwfw_core::view::RedirectExt;
use rwfw_core::view::shared::SharedProps;
use rwfw_macros::input;
use sea_orm::{ConnectionTrait, Statement};
use serde_json::Value;
use std::collections::HashMap;
use tower::ServiceExt;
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
                post(|| async { (StatusCode::UNPROCESSABLE_ENTITY, "the handler's own page") }),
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
        request.extensions_mut().insert(CurrentUser {
            id: uuid::Uuid::nil(),
            name: "Ana".into(),
            email: "ana@example.test".into(),
            roles: vec![],
            permissions,
        });
    }
    next.run(request).await
}

struct App {
    router: Router,
    db: sea_orm::DatabaseConnection,
    _file: TempDb,
}

struct TempDb(std::path::PathBuf);

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

impl App {
    async fn new(migrated: bool) -> Self {
        let path = std::env::temp_dir().join(format!("rwfw-input-{}.db", uuid::Uuid::new_v4()));
        let config = AppConfig::for_test_sqlite(path.to_str().unwrap()).unwrap();
        let db = rwfw_core::db::connect(&config).await.unwrap();
        if migrated {
            rwfw_core::migration::run_pending_migrations(&db, &[])
                .await
                .unwrap();
        }
        let router = RwfwApp::new(config)
            .module(Box::new(Pages))
            .build()
            .await
            .unwrap();
        Self {
            router,
            db,
            _file: TempDb(path),
        }
    }

    async fn send(&self, request: Request) -> Response {
        self.router.clone().oneshot(request).await.unwrap()
    }

    /// A form posted by Turbo from `/t/page`.
    async fn post_form(
        &self,
        method: &str,
        path: &str,
        body: &str,
        user: Option<&str>,
    ) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "localhost")
            .header(REFERER, "http://localhost/t/page")
            .header(
                ACCEPT,
                "text/vnd.turbo-stream.html, text/html, application/xhtml+xml",
            )
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(COOKIE, "rwfw_csrf=tok")
            .header("x-csrf-token", "tok");
        if let Some(user) = user {
            request = request.header("x-test-user", user);
        }
        self.send(request.body(Body::from(body.to_string())).unwrap())
            .await
    }

    /// The page, as the browser asks for it after the redirect.
    async fn page(&self, flash: Option<&str>, prefetch: bool) -> (Value, Response) {
        let mut request = Request::builder().uri("/t/page").header(HOST, "localhost");
        if let Some(token) = flash {
            request = request.header(COOKIE, format!("rwfw_flash={token}"));
        }
        if prefetch {
            request = request.header("x-sec-purpose", "prefetch");
        }
        let response = self.send(request.body(Body::empty()).unwrap()).await;
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let json = serde_json::from_slice(&bytes).unwrap();
        (json, Response::from_parts(parts, Body::empty()))
    }

    async fn stored(&self) -> Vec<String> {
        self.db
            .query_all(Statement::from_string(
                self.db.get_database_backend(),
                "SELECT data FROM rwfw_flash".to_string(),
            ))
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.try_get::<String>("", "data").unwrap())
            .collect()
    }
}

fn flash_cookie(response: &Response) -> Option<String> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("rwfw_flash="))
        .map(str::to_string)
}

fn token(response: &Response) -> String {
    let cookie = flash_cookie(response).expect("flash cookie");
    cookie
        .trim_start_matches("rwfw_flash=")
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

fn location(response: &Response) -> &str {
    response.headers()[LOCATION].to_str().unwrap()
}

#[tokio::test]
async fn a_form_with_errors_goes_back_to_its_page_with_errors_and_old() {
    let app = App::new(true).await;
    let response = app
        .post_form(
            "POST",
            "/t/contact",
            "_csrf=tok&name=&email=bad&password=hunter2",
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/t/page");
    let token = token(&response);
    assert!(!flash_cookie(&response).unwrap().contains("bad"));

    let stored = app.stored().await;
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].contains("hunter2") && !stored[0].contains("_csrf"));

    let (page, response) = app.page(Some(&token), false).await;
    assert_eq!(page["errors"]["name"], "Name is required");
    assert_eq!(page["errors"]["email"], "Email is invalid");
    assert_eq!(
        page["old"],
        serde_json::json!({ "name": "", "email": "bad" })
    );
    assert!(flash_cookie(&response).unwrap().contains("Max-Age=0"));

    let (again, _) = app.page(Some(&token), false).await;
    assert_eq!(again["errors"], serde_json::json!({}));
    assert_eq!(again["old"], serde_json::json!({}));
}

#[tokio::test]
async fn a_valid_form_reaches_the_handler_and_its_flash_reaches_the_next_page() {
    let app = App::new(true).await;
    let response = app
        .post_form(
            "POST",
            "/t/contact",
            "name=Ana&email=ana%40example.test",
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/t/thanks");
    let (page, _) = app.page(Some(&token(&response)), false).await;
    assert_eq!(page["flash"]["success"], "Thanks, Ana");
    assert_eq!(page["errors"], serde_json::json!({}));
}

#[tokio::test]
async fn an_error_from_the_handler_goes_back_the_same_way() {
    let app = App::new(true).await;
    let response = app
        .post_form(
            "POST",
            "/t/signup",
            "name=Ana&email=ana%40example.test&password=x",
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let (page, _) = app.page(Some(&token(&response)), false).await;
    assert_eq!(
        page["errors"]["email"],
        "ana@example.test is already registered"
    );
    assert_eq!(page["old"]["email"], "ana@example.test");
    assert!(page["old"].get("password").is_none());
}

#[tokio::test]
async fn the_back_field_names_the_page() {
    let app = App::new(true).await;
    let response = app
        .post_form(
            "POST",
            "/t/contact",
            "_back=%2Ft%2Fother%3Fstep%3D2&name=",
            None,
        )
        .await;
    assert_eq!(location(&response), "/t/other?step=2");
    let response = app
        .post_form(
            "POST",
            "/t/contact",
            "_back=https%3A%2F%2Fevil.test%2F&name=",
            None,
        )
        .await;
    assert_eq!(location(&response), "/t/page");
}

#[tokio::test]
async fn a_prefetch_leaves_the_errors_for_the_page() {
    let app = App::new(true).await;
    let response = app
        .post_form("POST", "/t/contact", "name=&email=a%40b.test", None)
        .await;
    let token = token(&response);
    let (prefetched, response) = app.page(Some(&token), true).await;
    assert_eq!(prefetched["errors"], serde_json::json!({}));
    assert!(flash_cookie(&response).is_none());
    let (page, _) = app.page(Some(&token), false).await;
    assert_eq!(page["errors"]["name"], "Name is required");
}

#[tokio::test]
async fn an_api_gets_422_json() {
    let app = App::new(true).await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/t/contact")
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"name":"","email":"bad"}"#))
        .unwrap();
    let response = app.send(request).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(flash_cookie(&response).is_none());
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["errors"]["name"],
        serde_json::json!(["Name is required"])
    );

    // A form body that asks for JSON gets JSON too.
    let request = Request::builder()
        .method("POST")
        .uri("/t/contact")
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(COOKIE, "rwfw_csrf=tok")
        .header("x-csrf-token", "tok")
        .body(Body::from("name="))
        .unwrap();
    let response = app.send(request).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(app.stored().await.is_empty());
}

#[tokio::test]
async fn authorization_comes_first() {
    let app = App::new(true).await;

    let response = app.post_form("POST", "/t/notes", "text=", None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/auth/login?return_to=%2Ft%2Fpage");

    // Without the permission the body is never validated: 403, not the missing text.
    let response = app
        .post_form("POST", "/t/notes", "text=", Some("other"))
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(app.stored().await.is_empty());

    let response = app
        .post_form("POST", "/t/notes", "text=hi", Some("notes.create"))
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let request = Request::builder()
        .method("POST")
        .uri("/t/profile")
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"name":"Ana"}"#))
        .unwrap();
    assert_eq!(app.send(request).await.status(), StatusCode::UNAUTHORIZED);
    let response = app
        .post_form("POST", "/t/profile", "name=Ana", Some(""))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_rule_of_the_app_reads_the_route() {
    let app = App::new(true).await;
    let mine = app
        .post_form("PUT", "/t/posts/7", "title=x", Some(""))
        .await;
    assert_eq!(mine.status(), StatusCode::OK);
    let other = app
        .post_form("PUT", "/t/posts/8", "title=x", Some(""))
        .await;
    assert_eq!(other.status(), StatusCode::FORBIDDEN);
    let anonymous = app.post_form("PUT", "/t/posts/7", "title=x", None).await;
    assert_eq!(location(&anonymous), "/auth/login?return_to=%2Ft%2Fpage");
}

#[tokio::test]
async fn a_page_the_handler_renders_itself_is_left_alone() {
    let app = App::new(true).await;
    let response = app.post_form("POST", "/t/own", "a=1", None).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(flash_cookie(&response).is_none());
}

#[tokio::test]
async fn without_the_migration_a_form_error_stays_a_422() {
    let app = App::new(false).await;
    let response = app.post_form("POST", "/t/contact", "name=", None).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(flash_cookie(&response).is_none());
    let response = app
        .post_form(
            "POST",
            "/t/contact",
            "name=Ana&email=ana%40example.test",
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(flash_cookie(&response).is_none());
}

#[allow(dead_code)]
fn handlers_take_the_input_last(input: Contact) -> impl IntoResponse {
    input.name
}
