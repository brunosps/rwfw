//! Apps of another shape: a scope resolver of their own, roles through a team, another host; and
//! what the framework serves by itself.

use axum::Router;
use axum::routing::get;
use rwfw_core::api_tokens::Tokens;
use rwfw_core::app::RwfwApp;
use rwfw_core::authz::Memberships;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use rwfw_core::scope::{Scope, ScopeResolver};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse, UserFactory};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::model::*;

/// The app's own: the tenant of a header, whoever asks, and `x-everything` for all of them.
struct Header;

impl ScopeResolver for Header {
    async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
        if auth.header("x-everything").is_some() {
            return Ok(Scope::unscoped("support"));
        }
        // It may know a token, and does not have to.
        let seen = auth.token().is_some().to_string();
        let mut scope = Scope::new().set("app.token", seen);
        if let Some(tenant) = auth.header("x-org") {
            scope = scope.tenant(tenant);
        }
        if let Some(user) = auth.user() {
            scope = scope.user(user.id);
        }
        Ok(scope)
    }
}

async fn header_app() -> TestApp {
    builder()
        .boot(
            async |config| declared(RwfwApp::new(config)).scope(Header).build().await,
            run_migrations,
        )
        .await
}

#[rwfw_macros::test]
async fn a_resolver_of_the_app_does_not_choose_the_tenant_of_a_token() {
    let app = header_app().await;
    let token = app.token(&project(1, true), ProjectRole::Author).await;
    let ana = UserFactory::new().create(&app).await;
    app.sign_in(ana.id).await;
    let theirs = json!({ "tenant": "1", "user": null });
    for other in [None, Some("2")] {
        let mut request = app.get("/ak/scope").bearer(&token);
        if let Some(other) = other {
            request = request.header("x-org", other);
        }
        let scope: Value = request.await.json();
        assert_eq!(scope, theirs, "{other:?}");
    }
    let everything = app
        .get("/ak/scope")
        .bearer(&token)
        .header("x-everything", "1")
        .await;
    everything.assert_status(500);
}

#[rwfw_macros::test]
async fn a_resource_says_its_tenant_or_that_it_has_none() {
    let make = async |app: &TestApp, body: Value| -> TestResponse {
        let ana = UserFactory::new().create(app).await;
        app.grant(ana.id, &project(1, false), ProjectRole::Manager)
            .await;
        app.sign_in(ana.id).await;
        app.post("/ak/manage/1").json(&body).await
    };
    let plain = json!({ "name": "a", "role": "author" });
    let none = json!({ "name": "b", "role": "author", "no_tenant": true });

    // The framework cannot know what a resolver of the app gives: the app says it.
    let app = header_app().await;
    seed(&app, false).await;
    make(&app, plain.clone()).await.assert_status(500);
    make(&app, none.clone()).await.assert_ok();

    // Where the requests have a tenant, there is no saying it.
    let app = tenant_app().await;
    let on = 1_i64;
    run(
        &app,
        sql!("UPDATE ak_projects SET tenant_id = NULL WHERE id = {on}"),
    )
    .await;
    make(&app, plain).await.assert_status(500);
    make(&app, none).await.assert_status(500);
}

// --- a role through a team -------------------------------------------------------------------------------

async fn team_app() -> TestApp {
    let app = builder()
        .boot(
            async |config| {
                RwfwApp::new(config)
                    .module(Box::new(Ak))
                    .resource::<Project>(
                        Memberships::table("ak_team_roles")
                            .resource("project_id")
                            .user("user_id")
                            .role("role")
                            .groups(
                                "team_id",
                                Memberships::groups("ak_team_members", "team_id", "user_id"),
                            ),
                    )
                    .resource::<Version>(Memberships::root())
                    .resource::<Org>(Memberships::framework())
                    .build()
                    .await
            },
            run_migrations,
        )
        .await;
    seed(&app, false).await;
    app
}

#[rwfw_macros::test]
async fn a_personal_token_stops_with_the_team_and_serves_again_with_it() {
    let app = team_app().await;
    let ana = UserFactory::new().create(&app).await;
    let user = ana.id;
    run(
        &app,
        sql!("INSERT INTO ak_team_roles (project_id, team_id, role) VALUES (1, 7, 'author')"),
    )
    .await;
    let join = sql!("INSERT INTO ak_team_members (team_id, user_id) VALUES (7, {user})");
    run(&app, join.clone()).await;
    let token = app
        .my_token(user, &project(1, false), ProjectRole::Author)
        .await;
    let ask = || app.get("/ak/projects/1/publish").bearer(&token);
    ask().await.assert_ok();
    run(
        &app,
        sql!("DELETE FROM ak_team_members WHERE user_id = {user}"),
    )
    .await;
    ask().await.assert_status(401);
    run(&app, join).await;
    ask().await.assert_ok();
}

// --- another host -----------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn another_host_has_no_door() {
    let app = with_host(builder()).await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    let ask = || app.get("/ak/scope").header("host", "mcp.example.com");
    ask().bearer(&token).await.assert_status(500);
    ask().await.assert_status(500);
    // Off, the mark does nothing there either.
    let off = with_host(TestApp::builder().config("database.runtime_role", ROLE)).await;
    let response = off.get("/ak/scope").header("host", "mcp.example.com").await;
    response.assert_status(401);
}

async fn with_host(builder: TestAppBuilder) -> TestApp {
    let app = builder
        .boot(
            async |config: AppConfig| {
                let tools = Router::new().route("/ak/scope", get(seen_scope)).tokens();
                declared(RwfwApp::new(config))
                    .host("mcp.example.com", tools)
                    .build()
                    .await
            },
            run_migrations,
        )
        .await;
    seed(&app, false).await;
    app
}

// --- what the framework serves ------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn no_stream_and_no_socket_open_for_a_token() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    for path in ["/ak/live-data", "/__rwfw/stream"] {
        app.get(path).bearer(&token).await.assert_status(403);
    }
    let url = app.serve().await;
    let head = format!(
        "GET /ak/live-socket HTTP/1.1\r\nhost: localhost\r\nconnection: upgrade\r\n\
         upgrade: websocket\r\nsec-websocket-version: 13\r\n\
         sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\nauthorization: Bearer {}\r\n\r\n",
        token.value
    );
    let answer = crate::races::raw(&url, &head).await;
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
}

#[rwfw_macros::test]
async fn an_upload_ticket_belongs_to_its_token() {
    let builder = builder()
        .config("app.url", "https://shop.example.com/")
        .config("storage.default", "files")
        .config("storage.disks.files.driver", "memory");
    let app = app_of(builder).await;
    let on = project(1, false);
    let token = app.token(&on, ProjectRole::Author).await;
    let other = app.token(&on, ProjectRole::Author).await;
    let text = b"a note";
    let request = json!({
        "filename": "note.txt", "content_type": "text/plain", "byte_size": text.len(),
    });
    let ticket: Value = app
        .post("/ak/upload")
        .json(&request)
        .bearer(&token)
        .await
        .json();
    // The URL is signed: whoever sends the bytes needs no token.
    let sent = app
        .put(ticket["url"].as_str().unwrap())
        .without_csrf()
        .body(text.as_slice(), "text/plain")
        .header("content-length", &text.len().to_string())
        .send()
        .await;
    assert!(sent.status().is_success(), "{}", sent.text());

    let confirm = |by| app.post("/ak/uploaded").json(&ticket["token"]).bearer(by);
    let refused = confirm(&other).await;
    assert!(refused.status().is_client_error(), "{}", refused.text());
    confirm(&token).await.assert_ok();
}

/// A key of a project does not turn into one of the app's other resources with the same id.
#[rwfw_macros::test]
async fn a_type_is_part_of_the_resource() {
    let app = app().await;
    let id = Uuid::from_u128(1);
    let of_workspace = app.token_on(&workspace(id), "agent").await;
    let of_project = app.token(&project(1, false), ProjectRole::Author).await;
    app.get("/ak/projects/1/view")
        .bearer(&of_workspace)
        .await
        .assert_status(404);
    app.get(&format!("/ak/w/{id}"))
        .bearer(&of_project)
        .await
        .assert_status(404);
}
