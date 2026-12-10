//! M4: blog module served via the View engine (Hotwire) — public list,
//! authenticated create with CSRF, a form with errors going back to its page (R12), live
//! validation that never creates a post (R13), and update and delete from forms with `_method`
//! (R06), which work with and without Turbo.
//!
//! Each test gets the app in memory on a database of its own (R14): SQLite by default,
//! Postgres with `RWFW_TEST_DATABASE_URL`. A post or a user that only sets the scene comes
//! from a factory (R14a).

use mod_blog::factories::PostFactory;
use rwfw_core::bus::Message;
use rwfw_core::testing::{TestApp, UserFactory};
use sea_orm::ConnectionTrait as _;
use serde_json::json;

const BODY: &str = "A body long enough to pass validation.";

#[rwfw_macros::test]
async fn blog_redirects_to_posts(app: TestApp) {
    app.get("/blog").await.assert_redirect("/blog/posts");
}

#[rwfw_macros::test]
async fn post_list_is_public(app: TestApp) {
    app.get("/blog/posts")
        .await
        .assert_ok()
        .assert_see_text("Posts")
        // Anonymous visitors see the sign-in prompt instead of the New Post button.
        .assert_see_text("Sign in")
        .assert_dont_select(r#"a[href="/blog/posts/create"]"#);
}

#[rwfw_macros::test]
async fn post_list_shows_the_posts(app: TestApp) {
    let posts = PostFactory::new().create_many(&app, 3).await;

    let page = app.get("/blog/posts").await.assert_ok();
    let page = posts
        .iter()
        .fold(page, |page, post| page.assert_see_text(&post.title));
    page.assert_select_count("#posts article", 3);
}

#[rwfw_macros::test]
async fn create_post_then_show(app: TestApp) {
    app.sign_in_admin().await;

    let created = app
        .post("/blog/posts")
        .form(&[
            ("title", "Hotwire Rocks"),
            ("body", "A nice long post body that exceeds ten characters."),
        ])
        .await
        .assert_status(303);
    let location = created.header("location").unwrap().to_string();
    assert!(location.starts_with("/blog/posts/"), "{location}");
    app.assert_database_has("blog_posts", json!({"title": "Hotwire Rocks"}))
        .await;

    created
        .follow()
        .await
        .assert_ok()
        .assert_see_text("Hotwire Rocks")
        // Authenticated => edit/delete controls present.
        .assert_select(r#"input[type="hidden"][name="_method"][value="delete"]"#);
}

#[rwfw_macros::test]
async fn create_post_with_errors_goes_back_to_the_form(app: TestApp) {
    app.sign_in_admin().await;

    app.post("/blog/posts")
        .from("/blog/posts/create")
        .form(&[("title", "Kept Title"), ("body", "short")])
        .await
        .assert_redirect("/blog/posts/create")
        .assert_errors(&["body"])
        .follow()
        .await
        .assert_ok()
        .assert_select_text(
            r#"[data-precognition-error-for="body"]"#,
            "at least 10 characters",
        )
        .assert_select(r#"input[name="title"][value="Kept Title"]"#);

    app.assert_database_count("blog_posts", 0).await;
}

/// Live validation (R13): the form asks for it, and a request with `Precognition: true` gets the
/// errors of the fields it names, or 204, without creating the post.
#[rwfw_macros::test]
async fn live_validation_answers_without_creating_the_post(app: TestApp) {
    app.sign_in_admin().await;

    app.get("/blog/posts/create")
        .await
        .assert_select(r#"form[data-controller="precognition"]"#)
        .assert_select(r#"[data-precognition-error-for="title"][hidden]"#)
        .assert_select(r#"[aria-describedby="body-error"]"#);

    let live = |only: &str| {
        app.post("/blog/posts")
            .header("precognition", "true")
            .header("precognition-validate-only", only)
            .accept_json()
            .form(&[("title", "Never Created"), ("body", "short")])
    };

    live("title")
        .await
        .assert_no_content()
        .assert_header("precognition-success", "true")
        .assert_header("precognition", "true");

    live("title,body")
        .await
        .assert_unprocessable()
        .assert_header("precognition", "true")
        .assert_errors(&["body"])
        .assert_json(
            "",
            json!({ "errors": { "body": ["Body must be at least 10 characters"] } }),
        );

    app.assert_database_count("blog_posts", 0).await;
}

/// `blog.posts.create` is checked by the input itself: a signed-in user without it is refused
/// before the form is read (until R12 the handler only asked for a login).
#[rwfw_macros::test]
async fn create_post_needs_the_permission(app: TestApp) {
    let reader = UserFactory::new().create(&app).await;
    app.sign_in(reader.id).await;

    app.post("/blog/posts")
        .form(&[("title", ""), ("body", "")])
        .await
        .assert_forbidden();
}

#[rwfw_macros::test]
async fn a_user_with_the_permission_creates_a_post(app: TestApp) {
    let writer = UserFactory::new()
        .permission("blog.posts.create")
        .create(&app)
        .await;
    app.sign_in(writer.id).await;

    app.post("/blog/posts")
        .form(&[("title", "By a writer"), ("body", BODY)])
        .await
        .assert_status(303);
    app.assert_database_has(
        "blog_posts",
        json!({"title": "By a writer", "author_id": writer.id.to_string()}),
    )
    .await;
}

/// The SSE stream needs a real connection: `app.serve()` runs the same app on a port, and a
/// post created in memory reaches the stream opened over TCP through the bus.
#[rwfw_macros::test]
async fn sse_stream_broadcasts_new_post(app: TestApp) {
    app.sign_in_admin().await;
    let url = app.serve().await;
    let mut stream = SseClient::open(&url, "/blog/posts/stream", None).await;
    assert!(
        stream.content_type.contains("text/event-stream"),
        "ct: {}",
        stream.content_type
    );

    app.post("/blog/posts")
        .form(&[
            ("title", "Live Post"),
            ("body", "Streamed in real time over SSE."),
        ])
        .await
        .assert_status(303);

    stream.wait_for("Live Post").await;
    assert!(
        stream
            .received
            .contains(r#"<turbo-stream action="prepend" target="posts">"#),
        "received: {:?}",
        stream.received
    );
}

/// The first event has a name (Turbo ignores it), an id and data, so every browser keeps the
/// id and sends it back as `Last-Event-ID` when it reconnects.
#[rwfw_macros::test]
async fn sse_stream_opens_with_a_named_event(app: TestApp) {
    let url = app.serve().await;
    let mut stream = SseClient::open(&url, "/blog/posts/stream", None).await;
    stream.wait_for("\n\n").await;
    let first = stream.received.split("\n\n").next().unwrap_or_default();
    let mut lines: Vec<&str> = first.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, ["data: 0", "event: rwfw-open", "id: 0"], "{first:?}");
}

/// A reconnection may have missed posts: the stream refreshes the page.
#[rwfw_macros::test]
async fn sse_stream_refreshes_a_reconnection(app: TestApp) {
    let url = app.serve().await;
    let mut stream = SseClient::open(&url, "/blog/posts/stream", Some("0")).await;
    stream.wait_for(REFRESH).await;
}

/// The page says how many posts it shows; another count now means it missed one.
#[rwfw_macros::test]
async fn sse_stream_refreshes_when_the_total_changed(app: TestApp) {
    PostFactory::new()
        .title("Before the page")
        .create(&app)
        .await;
    let url = app.serve().await;

    let mut stale = SseClient::open(&url, "/blog/posts/stream?total=0", None).await;
    stale.wait_for(REFRESH).await;

    // The same count: no refresh before the next post's card.
    let mut current = SseClient::open(&url, "/blog/posts/stream?total=1", None).await;
    app.sign_in_admin().await;
    app.post("/blog/posts")
        .form(&[("title", "After the page"), ("body", BODY)])
        .await
        .assert_status(303);
    current.wait_for("After the page").await;
    assert!(
        !current.received.contains(REFRESH),
        "received: {:?}",
        current.received
    );
}

/// A gap of the bus (messages may have been lost) refreshes the page.
#[rwfw_macros::test]
async fn sse_stream_refreshes_on_a_gap(app: TestApp) {
    let bus = app.bus().await;
    let url = app.serve().await;
    let mut stream = SseClient::open(&url, "/blog/posts/stream", None).await;
    bus.gap().await;
    stream.wait_for(REFRESH).await;
}

/// Anyone on the database can publish on `blog.posts`: an id that is not a post's is skipped.
#[rwfw_macros::test]
async fn sse_stream_skips_an_id_that_is_not_a_post(app: TestApp) {
    let bus = app.bus().await;
    let url = app.serve().await;
    let mut stream = SseClient::open(&url, "/blog/posts/stream", None).await;
    for id in ["not-a-number", "999999"] {
        bus.app_bus()
            .publish(Message::new(mod_blog::POSTS_CHANNEL, id))
            .await
            .expect("publish");
    }
    app.sign_in_admin().await;
    app.post("/blog/posts")
        .form(&[("title", "The real one"), ("body", BODY)])
        .await
        .assert_status(303);
    stream.wait_for("The real one").await;
    assert_eq!(
        stream.received.matches("<turbo-stream").count(),
        1,
        "received: {:?}",
        stream.received
    );
}

/// Two instances of the app on one database: a post created on one reaches a stream open on
/// the other. On SQLite each instance has a bus of its own, so this runs on Postgres.
#[rwfw_macros::test]
async fn sse_stream_gets_a_post_from_another_instance(app: TestApp) {
    if app.db().get_database_backend() != sea_orm::DatabaseBackend::Postgres {
        return;
    }
    let other = app.another_instance(rwfw_app::build_router).await;
    let url = app.serve().await;
    let mut stream = SseClient::open(&url, "/blog/posts/stream", None).await;

    other.sign_in_admin().await;
    other
        .post("/blog/posts")
        .form(&[("title", "From the other one"), ("body", BODY)])
        .await
        .assert_status(303);
    stream.wait_for("From the other one").await;
}

const REFRESH: &str = r#"<turbo-stream action="refresh">"#;

/// An SSE stream of the served app, read as text.
struct SseClient {
    response: reqwest::Response,
    content_type: String,
    received: String,
}

impl SseClient {
    /// Open `path`; the headers come once the stream subscribed to the bus.
    async fn open(url: &str, path: &str, last_event_id: Option<&str>) -> Self {
        let mut request = reqwest::Client::new().get(format!("{url}{path}"));
        if let Some(id) = last_event_id {
            request = request.header("Last-Event-ID", id);
        }
        let response = request.send().await.expect("GET the stream");
        assert_eq!(response.status().as_u16(), 200, "GET {path}");
        let content_type = response.headers()["content-type"]
            .to_str()
            .unwrap()
            .to_string();
        Self {
            response,
            content_type,
            received: String::new(),
        }
    }

    /// Read until `text` arrived, up to 5 s.
    #[track_caller]
    fn wait_for<'a>(&'a mut self, text: &'a str) -> impl Future<Output = ()> + 'a {
        let caller = std::panic::Location::caller();
        async move {
            let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !self.received.contains(text) {
                    match self.response.chunk().await.expect("read a chunk") {
                        Some(chunk) => self.received.push_str(&String::from_utf8_lossy(&chunk)),
                        None => return,
                    }
                }
            })
            .await;
            assert!(
                outcome.is_ok() && self.received.contains(text),
                "{caller}: no {text:?} on the stream in 5s; received: {:?}",
                self.received
            );
        }
    }
}

#[rwfw_macros::test]
async fn delete_post(app: TestApp) {
    app.sign_in_admin().await;
    let location = a_post(&app, "To Delete").await;

    app.delete(&location).await.assert_redirect("/blog/posts");
    app.get(&location).await.assert_not_found();
    app.assert_database_missing("blog_posts", json!({"title": "To Delete"}))
        .await;
}

/// A post written by a factory, for a test about what comes after; returns its URL.
async fn a_post(app: &TestApp, title: &str) -> String {
    let post = PostFactory::new().title(title).create(app).await;
    format!("/blog/posts/{}", post.id)
}

#[rwfw_macros::test]
async fn the_edit_form_updates_with_a_method_field(app: TestApp) {
    app.sign_in_admin().await;
    let location = a_post(&app, "Before").await;
    let edit = format!("{location}/edit");

    app.get(&edit)
        .await
        .assert_select(r#"input[type="hidden"][name="_method"][value="put"]"#);

    // The form as a browser without Turbo sends it: POST, no CSRF header, the `_csrf` field.
    let token = app
        .cookie("rwfw_csrf")
        .expect("the edit page set the CSRF cookie");
    app.post(&location)
        .without_csrf()
        .form(&[
            ("_csrf", token.as_str()),
            ("_method", "put"),
            ("title", "After"),
            ("body", "The body after the edit, long enough."),
        ])
        .await
        .assert_redirect(&location)
        .follow()
        .await
        .assert_see_text("After")
        .assert_see_text("The body after the edit");

    // Without the token the PUT is refused like any form post.
    app.post(&location)
        .without_csrf()
        .form(&[
            ("_method", "put"),
            ("title", "Hacked"),
            ("body", "No token in this form at all."),
        ])
        .await
        .assert_forbidden();

    // A failed validation goes back to the edit form, with what was typed.
    app.post(&location)
        .from(&edit)
        .form(&[("_method", "put"), ("title", ""), ("body", "x")])
        .await
        .assert_redirect(&edit)
        .assert_errors(&["title", "body"])
        .follow()
        .await
        .assert_select(r#"input[name="_method"][value="put"]"#)
        .assert_see_text("Title is required")
        .assert_select_text("textarea[name=body]", "x");

    // The old update route is gone.
    app.post(&edit)
        .form(&[("title", "Old"), ("body", "The old route took this.")])
        .await
        .assert_status(405);
}

#[rwfw_macros::test]
async fn the_delete_form_deletes_with_a_method_field(app: TestApp) {
    app.sign_in_admin().await;
    let location = a_post(&app, "Short lived").await;

    app.get(&location).await.assert_ok();
    let token = app
        .cookie("rwfw_csrf")
        .expect("the page set the CSRF cookie");
    app.post(&location)
        .without_csrf()
        .form(&[("_csrf", token.as_str()), ("_method", "delete")])
        .await
        .assert_redirect("/blog/posts");
    app.get(&location).await.assert_not_found();
}

/// The post's time comes from the app's clock (R14).
#[rwfw_macros::test]
async fn a_post_is_stamped_with_the_app_clock(app: TestApp) {
    let at = chrono::DateTime::parse_from_rfc3339("2030-05-06T07:08:09Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    // Frozen first, so the clock stays exactly at `at`.
    app.freeze();
    app.travel_to(at);
    // Signed in after the travel: a session from before it would have expired.
    app.sign_in_admin().await;
    app.post("/blog/posts")
        .form(&[("title", "From the future"), ("body", BODY)])
        .await
        .assert_status(303);

    let backend = app.db().get_database_backend();
    let row = app
        .db()
        .query_one(sea_orm::Statement::from_string(
            backend,
            "SELECT created_at FROM blog_posts".to_string(),
        ))
        .await
        .unwrap()
        .unwrap();
    let created: chrono::DateTime<chrono::FixedOffset> = row.try_get("", "created_at").unwrap();
    assert_eq!(created.with_timezone(&chrono::Utc), at);
}
