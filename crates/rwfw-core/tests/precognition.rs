//! Live validation (R13) in a real app: a request with `Precognition: true` gets the validation
//! of its `#[input]` and never reaches the handler; `check = ...` runs on submit and live.

use axum::Router;
use axum::body::Body;
use axum::extract::{Form, Request};
use axum::http::StatusCode;
use axum::http::header::{ACCEPT, CONTENT_TYPE, COOKIE, HOST, LOCATION, REFERER, SET_COOKIE};
use axum::middleware::Next;
use axum::response::Response;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::CurrentUser;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use rwfw_core::module::Module;
use rwfw_core::view::shared::SharedProps;
use rwfw_macros::input;
use sea_orm::{ConnectionTrait, Statement};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use tower::ServiceExt;
use validator::Validate;

/// The emails the costly part of [`not_taken`] looked up.
static LOOKED_UP: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[input(authorize = anyone, check = not_taken)]
#[derive(Debug, serde::Deserialize, Validate)]
struct Signup {
    #[validate(length(min = 3, message = "Name is too short"))]
    name: String,
    #[validate(email(message = "Email is invalid"))]
    email: String,
    #[serde(default)]
    #[allow(dead_code)]
    age: Option<i32>,
}

/// `ad…` names are reserved; `taken…` emails exist. `boom` breaks.
async fn not_taken(input: &Signup, auth: &mut Authorize<'_>) -> Result<(), AppError> {
    let mut errors = HashMap::new();
    if input.name.starts_with("ad") {
        errors.insert("name".to_string(), vec!["Name is reserved".to_string()]);
    }
    if input.name == "boom" {
        return Err(AppError::Internal(anyhow::anyhow!("the lookup failed")));
    }
    if auth.validates("email") {
        LOOKED_UP.lock().unwrap().push(input.email.clone());
        if input.email.starts_with("taken") {
            errors.insert("email".to_string(), vec!["Email already taken".to_string()]);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(AppError::Validation(errors))
    }
}

#[input(authorize = can("notes.create"))]
#[derive(Debug, serde::Deserialize, Validate)]
struct Note {
    #[validate(length(min = 1, message = "Text is required"))]
    #[allow(dead_code)]
    text: String,
}

#[derive(serde::Deserialize)]
struct Legacy {
    #[allow(dead_code)]
    title: Option<String>,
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
            .route("/signup", post(|_: Signup| async { "signed up" }))
            .route("/signup/{id}", put(|_: Signup| async { "updated" }))
            .route("/notes", post(|_: Note| async { "noted" }))
            .route(
                "/legacy",
                post(|Form(_): Form<Legacy>| async { "the handler ran" }),
            )
            .layer(axum::middleware::from_fn(test_user))
    }

    fn api_routes(&self) -> Option<Router<AppState>> {
        Some(Router::new().route(
            "/signup",
            axum::routing::post(|_: Signup| async { "signed up" }),
        ))
    }
}

async fn page(axum::Extension(shared): axum::Extension<SharedProps>) -> axum::Json<Value> {
    axum::Json(shared.0)
}

/// `x-test-user: perm1,perm2` signs a user in for the request.
async fn test_user(mut request: Request, next: Next) -> Response {
    if let Some(permissions) = request
        .headers()
        .get("x-test-user")
        .and_then(|value| value.to_str().ok())
    {
        let permissions = permissions
            .split(',')
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect::<Vec<String>>();
        request.extensions_mut().insert(
            CurrentUser::new(uuid::Uuid::nil(), "Ana", "ana@example.test").permissions(permissions),
        );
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

/// How a test sends the form.
#[derive(Default)]
struct Send<'a> {
    precognitive: bool,
    only: Option<&'a str>,
    user: Option<&'a str>,
    flash: Option<&'a str>,
    csrf_header: bool,
}

impl App {
    async fn new() -> Self {
        let path = std::env::temp_dir().join(format!("rwfw-precog-{}.db", uuid::Uuid::new_v4()));
        let config = AppConfig::for_test_sqlite(path.to_str().unwrap()).unwrap();
        let db = rwfw_core::db::connect(&config).await.unwrap();
        rwfw_core::migration::run_pending_migrations(&db, &[])
            .await
            .unwrap();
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

    /// A form of `/t/page`, as the precognition controller or the browser sends it.
    async fn form(&self, method: &str, path: &str, body: &str, how: Send<'_>) -> Response {
        let mut cookies = vec!["rwfw_csrf=tok".to_string()];
        if let Some(token) = how.flash {
            cookies.push(format!("rwfw_flash={token}"));
        }
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "localhost")
            .header(REFERER, "http://localhost/t/page")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(COOKIE, cookies.join("; "));
        if how.csrf_header {
            request = request.header("x-csrf-token", "tok");
        }
        if how.precognitive {
            request = request
                .header("precognition", "true")
                .header(ACCEPT, "application/json");
        } else {
            request = request.header(ACCEPT, "text/html, application/xhtml+xml");
        }
        if let Some(only) = how.only {
            request = request.header("precognition-validate-only", only);
        }
        if let Some(user) = how.user {
            request = request.header("x-test-user", user);
        }
        self.send(request.body(Body::from(body.to_string())).unwrap())
            .await
    }

    async fn page(&self, flash: &str) -> Value {
        let request = Request::builder()
            .uri("/t/page")
            .header(HOST, "localhost")
            .header(COOKIE, format!("rwfw_flash={flash}"))
            .body(Body::empty())
            .unwrap();
        json(self.send(request).await).await.1
    }

    async fn stored(&self) -> usize {
        self.db
            .query_all(Statement::from_string(
                self.db.get_database_backend(),
                "SELECT data FROM rwfw_flash".to_string(),
            ))
            .await
            .unwrap()
            .len()
    }
}

fn live<'a>(only: Option<&'a str>) -> Send<'a> {
    Send {
        precognitive: true,
        only,
        csrf_header: true,
        ..Send::default()
    }
}

async fn json(response: Response) -> (Response, Value) {
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (Response::from_parts(parts, Body::empty()), value)
}

fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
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

fn assert_precognitive(response: &Response) {
    assert_eq!(header(response, "precognition"), Some("true"));
    assert_eq!(header(response, "vary"), Some("Precognition"));
    assert_eq!(header(response, "cache-control"), Some("no-store"));
    assert!(flash_cookie(response).is_none());
}

#[tokio::test]
async fn a_valid_form_gets_204_and_the_handler_does_not_run() {
    let app = App::new().await;
    let response = app
        .form(
            "POST",
            "/t/signup",
            "_csrf=tok&name=Ana&email=ana%40example.test",
            live(Some("name,email")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_precognitive(&response);
    assert_eq!(header(&response, "precognition-success"), Some("true"));
    assert_eq!(app.stored().await, 0);
}

#[tokio::test]
async fn an_invalid_form_gets_the_errors_of_the_fields_asked_for() {
    let app = App::new().await;
    let body = "name=Al&email=bad";

    let (response, errors) = json(
        app.form("POST", "/t/signup", body, live(Some("name")))
            .await,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_precognitive(&response);
    assert!(header(&response, "precognition-success").is_none());
    assert_eq!(
        errors,
        serde_json::json!({ "errors": { "name": ["Name is too short"] } })
    );

    // Without the list, every field.
    let (_, errors) = json(app.form("POST", "/t/signup", body, live(None)).await).await;
    assert_eq!(
        errors["errors"]["email"],
        serde_json::json!(["Email is invalid"])
    );
    assert_eq!(
        errors["errors"]["name"],
        serde_json::json!(["Name is too short"])
    );

    // A field that is fine and one that is not asked for: 204.
    let response = app
        .form(
            "POST",
            "/t/signup",
            "name=Ana&email=bad",
            live(Some("name")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.stored().await, 0, "nothing goes back to the page");
}

#[tokio::test]
async fn check_runs_live_and_on_submit_after_the_validation() {
    let app = App::new().await;
    let email = format!("taken-{}@example.test", uuid::Uuid::new_v4());
    let body = format!("name=ad&email={}", email.replace('@', "%40"));

    let (response, errors) = json(
        app.form("POST", "/t/signup", &body, live(Some("name,email")))
            .await,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        errors["errors"]["name"],
        serde_json::json!(["Name is too short", "Name is reserved"])
    );
    assert_eq!(
        errors["errors"]["email"],
        serde_json::json!(["Email already taken"])
    );

    // Submitted, it goes back to the page with the same errors.
    let response = app
        .form(
            "POST",
            "/t/signup",
            &body,
            Send {
                csrf_header: true,
                ..Send::default()
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let token = flash_cookie(&response).unwrap();
    let token = token
        .trim_start_matches("rwfw_flash=")
        .split(';')
        .next()
        .unwrap();
    let page = app.page(token).await;
    assert_eq!(page["errors"]["email"], "Email already taken");
    assert_eq!(page["errors"]["name"], "Name is too short");
}

#[tokio::test]
async fn check_can_skip_a_field_nobody_asked_for() {
    let app = App::new().await;
    let skipped = format!("taken-{}@example.test", uuid::Uuid::new_v4());
    let body = format!("name=Ana&email={}", skipped.replace('@', "%40"));
    let response = app
        .form("POST", "/t/signup", &body, live(Some("name")))
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!LOOKED_UP.lock().unwrap().contains(&skipped));

    let asked = format!("free-{}@example.test", uuid::Uuid::new_v4());
    let body = format!("name=Ana&email={}", asked.replace('@', "%40"));
    let response = app
        .form("POST", "/t/signup", &body, live(Some("email")))
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(LOOKED_UP.lock().unwrap().contains(&asked));
}

#[tokio::test]
async fn another_error_of_check_answers_as_usual() {
    let app = App::new().await;
    let response = app
        .form(
            "POST",
            "/t/signup",
            "name=boom&email=a%40b.test",
            live(Some("name")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(header(&response, "precognition"), Some("true"));
}

#[tokio::test]
async fn authorization_comes_first_and_answers_json() {
    let app = App::new().await;
    let response = app
        .form("POST", "/t/notes", "text=", live(Some("text")))
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(header(&response, "precognition"), Some("true"));

    let response = app
        .form(
            "POST",
            "/t/notes",
            "text=",
            Send {
                user: Some("other"),
                ..live(Some("text"))
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = app
        .form(
            "POST",
            "/t/notes",
            "text=",
            Send {
                user: Some("notes.create"),
                ..live(Some("text"))
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_route_with_form_refuses_the_request_before_its_handler() {
    let app = App::new().await;
    let (response, _) = json(
        app.form("POST", "/t/legacy", "title=Hi", live(Some("title")))
            .await,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(header(&response, "precognition").is_none());

    // The same form, submitted, reaches it.
    let response = app
        .form(
            "POST",
            "/t/legacy",
            "title=Hi",
            Send {
                csrf_header: true,
                ..Send::default()
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn live_validation_leaves_the_flash_for_the_page() {
    let app = App::new().await;
    let response = app
        .form(
            "POST",
            "/t/signup",
            "name=&email=a%40b.test",
            Send {
                csrf_header: true,
                ..Send::default()
            },
        )
        .await;
    let cookie = flash_cookie(&response).unwrap();
    let token = cookie
        .trim_start_matches("rwfw_flash=")
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let response = app
        .form(
            "POST",
            "/t/signup",
            "name=Ana&email=a%40b.test",
            Send {
                flash: Some(&token),
                ..live(Some("name"))
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(flash_cookie(&response).is_none());
    assert_eq!(app.stored().await, 1);

    let page = app.page(&token).await;
    assert_eq!(page["errors"]["name"], "Name is too short");
}

#[tokio::test]
async fn the_csrf_field_of_the_body_still_counts() {
    let app = App::new().await;
    let without_header = Send {
        csrf_header: false,
        ..live(Some("name"))
    };
    let response = app
        .form(
            "POST",
            "/t/signup",
            "_csrf=tok&name=Ana&email=a%40b.test",
            without_header,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let response = app
        .form(
            "POST",
            "/t/signup",
            "name=Ana&email=a%40b.test",
            Send {
                csrf_header: false,
                ..live(Some("name"))
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_put_form_and_a_json_api_work_too() {
    let app = App::new().await;
    let response = app
        .form(
            "POST",
            "/t/signup/1",
            "_method=put&_csrf=tok&name=Al&email=a%40b.test",
            live(Some("name")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_precognitive(&response);

    let request = Request::builder()
        .method("POST")
        .uri("/api/t/signup")
        .header(CONTENT_TYPE, "application/json")
        .header("precognition", "true")
        .header("precognition-validate-only", "email")
        .body(Body::from(r#"{"name":"","email":"bad"}"#))
        .unwrap();
    let (response, errors) = json(app.send(request).await).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        errors,
        serde_json::json!({ "errors": { "email": ["Email is invalid"] } })
    );
}

#[tokio::test]
async fn a_value_that_does_not_fit_answers_even_outside_the_list() {
    let app = App::new().await;
    let (response, errors) = json(
        app.form(
            "POST",
            "/t/signup",
            "name=Ana&email=a%40b.test&age=many",
            live(Some("name")),
        )
        .await,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        errors["errors"]["age"],
        serde_json::json!(["Invalid value for age"])
    );
}

#[tokio::test]
async fn without_the_header_a_form_works_as_before() {
    let app = App::new().await;
    let response = app
        .form(
            "POST",
            "/t/signup",
            "name=Ana&email=ana%40example.test",
            Send {
                csrf_header: true,
                ..Send::default()
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(header(&response, "precognition").is_none());
    assert!(response.headers().get(LOCATION).is_none());
}

#[tokio::test]
async fn a_live_pages_refresh_leaves_the_flash_for_the_page() {
    // R23: the refresh of `stream.js` GETs the page with `X-Rwfw-Refresh`; the flash may be the
    // answer to a form sent from another tab, so it stays for that tab's page.
    let app = App::new().await;
    let response = app
        .form(
            "POST",
            "/t/signup",
            "name=&email=a%40b.test",
            Send {
                csrf_header: true,
                ..Send::default()
            },
        )
        .await;
    let cookie = flash_cookie(&response).unwrap();
    let token = cookie
        .trim_start_matches("rwfw_flash=")
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let refresh = Request::builder()
        .uri("/t/page")
        .header(HOST, "localhost")
        .header(COOKIE, format!("rwfw_flash={token}"))
        .header("x-rwfw-refresh", "1")
        .body(Body::empty())
        .unwrap();
    let response = app.send(refresh).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(flash_cookie(&response).is_none());
    assert_eq!(app.stored().await, 1);

    let page = app.page(&token).await;
    assert_eq!(page["errors"]["name"], "Name is too short");
}
