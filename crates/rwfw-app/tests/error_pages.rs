//! The error pages with the real app (R38, stage B): a signed-in user's error page has `auth`
//! and never the `csrf_token`, and the app's own routes answer with the stable code.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::routing::get;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::error::AppError;
use rwfw_core::module::Module;
use rwfw_core::routes::declare;
use rwfw_core::testing::{TestApp, UserFactory};

/// A `web/` with an error template that shows what the page got, one per call: the tests run in
/// parallel.
fn web() -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rwfw_app_error_pages_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let templates = dir.join("templates/errors");
    std::fs::create_dir_all(&templates).unwrap();
    std::fs::write(
        templates.join("default.html.j2"),
        "{{ status }}|{{ code }}|{% if auth %}{{ auth.user.email }}{% else %}nobody{% endif %}\
         |csrf=[{{ csrf_token }}]|{{ message }}",
    )
    .unwrap();
    dir
}

/// A route whose error the app lets a cache keep.
struct Stored;

impl Module for Stored {
    fn name(&self) -> &str {
        "stored"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new().route(
            declare("/gone"),
            get(|| async {
                (
                    [("cache-control", "public, max-age=60")],
                    AppError::NotFound("gone".into()),
                )
            }),
        )
    }
}

async fn boot() -> TestApp {
    let web = web();
    TestApp::builder()
        .boot(
            async move |config| {
                let mut app = RwfwApp::new(config).web_root(web);
                for module in rwfw_app::registered_modules() {
                    app = app.module(module);
                }
                app.module(Box::new(Stored)).build().await
            },
            rwfw_app::run_migrations,
        )
        .await
}

#[tokio::test]
async fn a_handler_error_for_a_signed_in_user_has_auth_and_never_the_csrf_token() {
    let app = boot().await;
    let user = UserFactory::new()
        .email("ana@example.com")
        .create(&app)
        .await;
    app.sign_in(user.id).await;

    // A user without `blog.posts.view`: the handler answers `AppError::Forbidden`.
    let page = app
        .get("/blog/posts/1")
        .header("accept", "text/html")
        .send()
        .await;
    assert_eq!(page.status().as_u16(), 403);
    assert_eq!(page.text(), "403|forbidden|ana@example.com|csrf=[]|");

    // The JSON keeps its text and gets the code.
    let json = app.get("/blog/posts/1").accept_json().send().await;
    assert_eq!(json.status().as_u16(), 403);
    assert_eq!(
        json.json_value()["error"],
        "Missing permission: blog.posts.view"
    );
    assert_eq!(json.json_value()["code"], "forbidden");

    // Nobody signed in: `auth` is empty.
    app.sign_out().await;
    let anonymous = app
        .get("/nowhere")
        .header("accept", "text/html")
        .send()
        .await;
    assert_eq!(anonymous.status().as_u16(), 404);
    assert_eq!(anonymous.text(), "404|not_found|nobody|csrf=[]|");
}

/// The page says who is signed in, so a shared cache never keeps it, whatever the app said.
#[tokio::test]
async fn the_page_of_a_signed_in_user_is_never_stored() {
    let app = boot().await;
    let gone = async |app: &TestApp| {
        app.get("/stored/gone")
            .header("accept", "text/html")
            .send()
            .await
    };
    let anonymous = gone(&app).await;
    assert_eq!(anonymous.text(), "404|not_found|nobody|csrf=[]|");
    assert_eq!(
        anonymous.header("cache-control"),
        Some("public, max-age=60")
    );
    let user = UserFactory::new()
        .email("ana@example.com")
        .create(&app)
        .await;
    app.sign_in(user.id).await;
    let own = gone(&app).await;
    assert_eq!(own.text(), "404|not_found|ana@example.com|csrf=[]|");
    assert_eq!(own.header("cache-control"), Some("no-store"));
}
