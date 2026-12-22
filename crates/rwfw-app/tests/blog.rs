//! M4: blog module served via the View engine (Hotwire) — public list,
//! authenticated create with CSRF, a form with errors going back to its page (R12), live
//! validation that never creates a post (R13), and update and delete from forms with `_method`
//! (R06), which work with and without Turbo.
//!
//! Each test gets the app in memory on a database of its own (R14): SQLite by default,
//! Postgres with `RWFW_TEST_DATABASE_URL`. A post or a user that only sets the scene comes
//! from a factory (R14a).

use mod_blog::events::{PostCreated, PostDeleted, PostUpdated};
use mod_blog::factories::PostFactory;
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

/// The token of the list's `<x-stream>`.
/// The token of the page's own `<x-stream>`: a signed-in page also has the bell's, on the
/// user's channel, which reloads the bell's frame alone.
fn list_token(page: &str) -> String {
    let marker = "<rwfw-stream channel=\"";
    page.match_indices(marker)
        .map(|(at, _)| &page[at..at + page[at..].find('>').unwrap()])
        .find(|element| !element.contains("frame=\"rwfw-bell-"))
        .map(|element| {
            let start = marker.len();
            element[start..start + element[start..].find('"').unwrap()].to_string()
        })
        .expect("the page has an <x-stream>")
}

/// The list is a live page on `blog.posts`: anyone may listen, as anyone may read it. A new
/// post is the event `PostCreated`, whose message names the channel, and the list's refresh
/// asks only for its block `posts` (R24).
#[rwfw_macros::test]
async fn the_list_listens_to_new_posts(app: TestApp) {
    let page = app.get("/blog/posts").await.assert_ok();
    let token = list_token(&page.text());
    assert!(token.contains(".blog.posts."), "{token}");
    assert_eq!(page.header("cache-control"), Some("private"));
    page.assert_select(r#"rwfw-stream[block="posts"]"#);

    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;
    app.sign_in_admin().await;
    app.post("/blog/posts")
        .form(&[("title", "Live Post"), ("body", BODY)])
        .await
        .assert_status(303);
    // The refresh names `blog.posts`; the page asks for its block, which brings the new card
    // at the top, by morph.
    let refresh = stream.assert_refresh().await;
    assert_eq!(refresh.channels(), Some(vec!["blog.posts".to_string()]));
    app.events()
        .assert_dispatched_times::<PostCreated>(1)
        .assert_not_dispatched::<PostUpdated>();
    let answer = app.get("/blog/posts").blocks(&["posts"]).await.assert_ok();
    assert!(
        answer.block("posts").contains("Live Post"),
        "{}",
        answer.text()
    );
}

/// The block `posts` comes alone also when the list is empty: its one element holds the note.
#[rwfw_macros::test]
async fn the_empty_list_is_a_block_too(app: TestApp) {
    let answer = app.get("/blog/posts").blocks(&["posts"]).await.assert_ok();
    let block = answer.block("posts");
    assert!(
        block.trim_start().starts_with("<div id=\"posts\""),
        "{block}"
    );
    assert!(block.contains("No posts yet"), "{block}");
}

/// An edit is `PostUpdated`: the lists refresh, and so does the post's own page, a live page on
/// `blog.posts.{post_id}`.
#[rwfw_macros::test]
async fn an_edit_refreshes_the_post_page(app: TestApp) {
    app.sign_in_admin().await;
    let location = a_post(&app, "Before").await;
    let page = app.get(&location).await.assert_ok();
    let token = list_token(&page.text());
    let id = location.rsplit('/').next().unwrap();
    assert!(token.contains(&format!(".blog.posts.{id}.")), "{token}");

    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;
    app.put(&location)
        .form(&[("title", "After"), ("body", BODY)])
        .await
        .assert_redirect(&location);
    let refresh = stream.assert_refresh().await;
    assert_eq!(refresh.channels(), Some(vec![format!("blog.posts.{id}")]));
    let id: i32 = id.parse().unwrap();
    app.events()
        .assert_dispatched_where::<PostUpdated>(|event| event.post_id == id)
        .assert_not_dispatched::<PostCreated>();
    app.get(&location).await.assert_see_text("After");
}

/// Two instances of the app on one database: a post created on one refreshes a list open on
/// the other. On SQLite each instance has a bus of its own, so this runs on Postgres.
#[rwfw_macros::test]
async fn a_post_from_another_instance_refreshes_the_list(app: TestApp) {
    if app.db().get_database_backend() != sea_orm::DatabaseBackend::Postgres {
        return;
    }
    let other = app.another_instance(rwfw_app::build_router).await;
    let token = app.channel_token("blog.posts", &[], None);
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;

    other.sign_in_admin().await;
    other
        .post("/blog/posts")
        .form(&[("title", "From the other one"), ("body", BODY)])
        .await
        .assert_status(303);
    stream.assert_refresh().await;
}

#[rwfw_macros::test]
async fn delete_post(app: TestApp) {
    app.sign_in_admin().await;
    let location = a_post(&app, "To Delete").await;

    app.delete(&location).await.assert_redirect("/blog/posts");
    app.events().assert_dispatched_times::<PostDeleted>(1);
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
