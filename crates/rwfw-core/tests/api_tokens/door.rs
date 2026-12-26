//! What a request with a token meets: the door, the marked routes, and what it may do there.

use axum::http::{Method, StatusCode};
use rwfw_core::authz::testing::assert_filter_matches_token;
use rwfw_core::sql::sql;
use rwfw_core::testing::{Multipart, TestApp, TestResponse, TestToken, UserFactory};
use sea_orm::ConnectionTrait;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::model::*;

#[track_caller]
fn code(response: &TestResponse, status: u16, code: &str) {
    assert_eq!(response.status().as_u16(), status, "{}", response.text());
    let body: Value = response.json();
    assert_eq!(body["code"], code, "{body}");
}

/// The 401 every token that does not serve gets.
#[track_caller]
fn invalid(response: &TestResponse) {
    code(response, 401, "invalid_token");
    let challenge = response.header("www-authenticate").unwrap_or_default();
    assert!(challenge.starts_with("Bearer"), "{challenge}");
    assert_eq!(response.header("set-cookie"), None);
}

async fn ask(app: &TestApp, path: &str, token: &TestToken) -> TestResponse {
    app.get(path).bearer(token).await
}

// --- power -------------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_token_does_what_its_role_allows_and_the_type_frees() {
    let app = app().await;
    let author = app.token(&project(1, false), ProjectRole::Author).await;
    ask(&app, "/ak/projects/1/view", &author).await.assert_ok();
    ask(&app, "/ak/projects/1/publish", &author)
        .await
        .assert_ok();
    // Its role allows it and the type does not free it.
    let refused = ask(&app, "/ak/projects/1/manage_keys", &author).await;
    code(&refused, 403, "insufficient_scope");
    // Neither its role nor the type.
    let refused = ask(&app, "/ak/projects/1/invite", &author).await;
    code(&refused, 403, "insufficient_scope");

    let manager = app.token(&project(1, false), ProjectRole::Manager).await;
    let refused = ask(&app, "/ak/projects/1/invite", &manager).await;
    code(&refused, 403, "insufficient_scope");
    let reviewer = app.token(&project(1, false), ProjectRole::Reviewer).await;
    let refused = ask(&app, "/ak/projects/1/publish", &reviewer).await;
    code(&refused, 403, "insufficient_scope");

    // The child goes by the type of the child.
    ask(&app, "/ak/versions/11/sign", &reviewer)
        .await
        .assert_ok();
    let refused = ask(&app, "/ak/versions/11/sign", &author).await;
    code(&refused, 403, "insufficient_scope");
    let refused = ask(&app, "/ak/versions/11/delete", &manager).await;
    code(&refused, 403, "insufficient_scope");
}

#[rwfw_macros::test]
async fn a_token_sees_one_resource() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Manager).await;
    for path in [
        "/ak/projects/2/view",
        "/ak/versions/12/view",
        "/ak/projects/9/view",
    ] {
        ask(&app, path, &token).await.assert_status(404);
    }
    let listed: Vec<i64> = ask(&app, "/ak/list/view", &token).await.json();
    assert_eq!(listed, [1]);
    // What the type does not free is in no list.
    let listed: Vec<i64> = ask(&app, "/ak/list/invite", &token).await.json();
    assert!(listed.is_empty());
}

#[rwfw_macros::test]
async fn the_filter_agrees_with_the_check() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    let made = ana.id;
    run(
        &app,
        sql!("UPDATE ak_projects SET created_by = {made} WHERE id = 1"),
    )
    .await;
    app.grant(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let mut tokens = vec![
        app.my_token(ana.id, &project(1, false), ProjectRole::Author)
            .await,
    ];
    for id in 1..=3 {
        for role in [ProjectRole::Manager, ProjectRole::Reviewer] {
            tokens.push(app.token(&project(id, false), role).await);
        }
    }
    for token in &tokens {
        for action in [
            ProjectAction::View,
            ProjectAction::Publish,
            ProjectAction::Approve,
            ProjectAction::Invite,
        ] {
            assert_filter_matches_token::<Project>(&app, token, action).await;
        }
        for action in [
            VersionAction::View,
            VersionAction::Sign,
            VersionAction::Delete,
        ] {
            assert_filter_matches_token::<Version>(&app, token, action).await;
        }
    }
}

#[rwfw_macros::test]
async fn the_rules_of_the_type_run_for_a_token() {
    let app = app().await;
    let archived = app.token(&project(3, false), ProjectRole::Author).await;
    code(
        &ask(&app, "/ak/projects/3/publish", &archived).await,
        409,
        "archived",
    );

    // "Who made it does not approve it" holds through the owner's token; two empty authors are
    // not the same person.
    let ana = UserFactory::new().create(&app).await;
    app.grant(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let personal = app
        .my_token(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let resource = app.token(&project(1, false), ProjectRole::Author).await;
    ask(&app, "/ak/projects/1/approve", &personal)
        .await
        .assert_ok();
    let made = ana.id;
    run(
        &app,
        sql!("UPDATE ak_projects SET created_by = {made} WHERE id = 1"),
    )
    .await;
    code(
        &ask(&app, "/ak/projects/1/approve", &personal).await,
        403,
        "own_project",
    );
    ask(&app, "/ak/projects/1/approve", &resource)
        .await
        .assert_ok();
    run(&app, sql!("UPDATE ak_projects SET created_by = NULL")).await;
    ask(&app, "/ak/projects/1/approve", &resource)
        .await
        .assert_ok();
}

#[rwfw_macros::test]
async fn a_token_gives_and_takes_no_access() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Manager).await;
    for what in ["grant", "revoke", "forget", "keys", "mine"] {
        let refused = app
            .post(&format!("/ak/gives/1/{what}"))
            .bearer(&token)
            .await;
        code(&refused, 403, "insufficient_scope");
    }
    ask(&app, "/ak/who", &token).await.assert_ok();
}

#[rwfw_macros::test]
async fn the_record_names_the_token_and_not_its_owner() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    app.grant(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let token = app
        .my_token(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let acted: Value = ask(&app, "/ak/acted/1", &token).await.json();
    assert_eq!(
        acted,
        json!({ "user": null, "token": token.id, "signed_in": null })
    );
}

// --- who it is -----------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn the_extractor_gives_the_token_and_a_401_to_anyone_else() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    app.grant(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let token = app
        .my_token(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let who: Value = ask(&app, "/ak/who", &token).await.json();
    assert_eq!(who["id"], json!(token.id));
    assert_eq!(who["owner"], json!(ana.id));
    assert_eq!(who["role"], "author");
    assert_eq!(who["resource"], 1);
    assert!(!who["debug"].as_str().unwrap().contains(&token.value));

    // Neither is sent to the login: it is a program's route.
    let nobody = app.get("/ak/who").await;
    code(&nobody, 401, "invalid_token");
    app.sign_in(ana.id).await;
    let signed_in = app.get("/ak/who").await;
    code(&signed_in, 401, "invalid_token");
    assert_eq!(signed_in.header("www-authenticate"), Some("Bearer"));
    // Where both enter.
    assert!(!app.get("/ak/maybe").await.json::<bool>());
    assert!(ask(&app, "/ak/maybe", &token).await.json::<bool>());
}

#[rwfw_macros::test]
async fn the_cookie_next_to_a_token_counts_for_nothing() {
    let app = app().await;
    let ana = UserFactory::new().admin().create(&app).await;
    app.grant(ana.id, &project(2, false), ProjectRole::Manager)
        .await;
    app.sign_in(ana.id).await;
    let session = app
        .cookie(rwfw_core::auth::SESSION_COOKIE)
        .expect("a session");
    let cookie = format!("{}={session}", rwfw_core::auth::SESSION_COOKIE);
    let token = app.token(&project(1, false), ProjectRole::Author).await;

    app.get("/ak/projects/2/view").await.assert_ok();
    app.get("/ak/projects/2/view")
        .bearer(&token)
        .header("cookie", &cookie)
        .await
        .assert_status(404);
    let acted: Value = app
        .get("/ak/acted/1")
        .bearer(&token)
        .header("cookie", &cookie)
        .await
        .json();
    assert_eq!(acted["signed_in"], Value::Null);
    // Nor on a route without `.tokens()`, where the token is nobody.
    let plain = app
        .get("/ak/plain/2/view")
        .bearer(&token)
        .header("cookie", &cookie)
        .await;
    assert_eq!(plain.status().as_u16(), 401);
    assert_eq!(plain.header("set-cookie"), None);
    // A wrong token does not fall back to the session.
    let wrong = format!("cs_{}", "a".repeat(52));
    invalid(
        &app.get("/ak/projects/2/view")
            .bearer(&wrong)
            .header("cookie", &cookie)
            .await,
    );
}

/// An account that has to confirm its email is refused by itself, and not with a token.
#[rwfw_macros::test]
async fn a_pending_accounts_cookie_next_to_a_token_counts_for_nothing() {
    let app = app_of(builder().config("auth.email_confirmation", "required")).await;
    let ana = UserFactory::new().unverified().create(&app).await;
    app.sign_in(ana.id).await;
    let name = rwfw_core::auth::SESSION_COOKIE;
    let cookie = format!("{name}={}", app.cookie(name).expect("a session"));
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    // To the page that asks for the confirmation.
    app.get("/ak/projects/1/view").await.assert_status(303);
    app.get("/ak/projects/1/view")
        .bearer(&token)
        .header("cookie", &cookie)
        .await
        .assert_ok();
}

#[rwfw_macros::test]
async fn a_guests_cookie_next_to_a_token_counts_for_nothing() {
    let app = app().await;
    app.guest(&project(2, false), ProjectRole::Reviewer).await;
    let name = rwfw_core::authz::guests::cookie_name(app.config());
    let cookie = format!("{name}={}", app.cookie(name).unwrap());
    let token = app.token(&project(1, false), ProjectRole::Reviewer).await;
    // The two orders of `.guests()` and `.tokens()`.
    for path in ["both", "other"] {
        app.get(&format!("/ak/{path}/2/view")).await.assert_ok();
        let page = format!("/ak/{path}/1/view");
        app.get(&page)
            .bearer(&token)
            .header("cookie", &cookie)
            .await
            .assert_ok();
        app.get(&format!("/ak/{path}/2/view"))
            .bearer(&token)
            .header("cookie", &cookie)
            .await
            .assert_status(404);
    }
}

#[rwfw_macros::test]
async fn a_bearer_of_another_form_is_the_apps() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    app.grant(ana.id, &project(1, false), ProjectRole::Manager)
        .await;
    app.sign_in(ana.id).await;
    let session = app.cookie(rwfw_core::auth::SESSION_COOKIE).unwrap();
    let cookie = format!("{}={session}", rwfw_core::auth::SESSION_COOKIE);
    let close = format!("cs_{}", "a".repeat(51));
    for value in ["device-abc", "xx_123", close.as_str()] {
        // The cookie still counts, and the CSRF check with it.
        app.get("/ak/projects/1/view")
            .bearer(value)
            .header("cookie", &cookie)
            .await
            .assert_ok();
        let forged = app
            .delete("/ak/projects/1/view")
            .bearer(value)
            .header("cookie", &cookie)
            .await;
        assert_eq!(forged.status().as_u16(), 403);
        // Without a session: a 401 in JSON, never the login page.
        let refused = app.get("/ak/person").bearer(value).await;
        code(&refused, 401, "unauthorized");
        assert!(refused.header("www-authenticate").is_some());
    }
}

#[rwfw_macros::test]
async fn two_authorizations_are_a_400() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    let url = app.serve().await;
    let head = format!(
        "GET /ak/projects/1/view HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\
         authorization: Bearer {}\r\nauthorization: Bearer other\r\n\r\n",
        token.value
    );
    let answer = crate::races::raw(&url, &head).await;
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
}

// --- HTTP ----------------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_program_needs_no_csrf_and_gets_no_page() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    // Outside `/api`, with each kind of body.
    app.delete("/ak/projects/1/view")
        .bearer(&token)
        .await
        .assert_ok();
    app.post("/ak/projects/1/view")
        .body("plain", "text/plain")
        .bearer(&token)
        .await
        .assert_ok();
    app.post("/ak/projects/1/view")
        .multipart(Multipart::new().text("a", "b"))
        .bearer(&token)
        .await
        .assert_ok();
    // A route that wants a person: the token serves, so it is not a 401.
    code(
        &ask(&app, "/ak/person", &token).await,
        403,
        "insufficient_scope",
    );
    // Without `.tokens()` it is nobody, and never sent to the login.
    let plain = ask(&app, "/ak/plain/1/view", &token).await;
    assert_eq!(plain.status().as_u16(), 401);
    let plain = app.delete("/ak/plain/1/view").bearer(&token).await;
    assert_eq!(plain.status().as_u16(), 401);
    let plain = ask(&app, "/ak/plain-who", &token).await;
    assert_eq!(plain.status().as_u16(), 401);
}

#[rwfw_macros::test]
async fn an_answer_to_a_token_stays_in_no_cache_and_sets_no_cookie() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    for path in ["/ak/projects/1/view", "/ak/projects/2/view", "/ak/cookie"] {
        let response = ask(&app, path, &token).await;
        assert_eq!(
            response.header("cache-control"),
            Some("private, no-store"),
            "{path}"
        );
        assert_eq!(response.header("set-cookie"), None, "{path}");
    }
}

#[rwfw_macros::test]
async fn a_route_that_checks_nothing_is_a_500() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    let forgot = ask(&app, "/ak/forgets", &token).await;
    assert_eq!(forgot.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(forgot.text().contains(".tokens()"), "{}", forgot.text());
    app.get("/ak/forgets").await.assert_ok();
    ask(&app, "/ak/who", &token).await.assert_ok();
}

#[rwfw_macros::test]
async fn a_websocket_is_not_for_a_token() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    let url = app.serve().await;
    let head = |more: &str| {
        format!(
            "GET /ak/socket HTTP/1.1\r\nhost: localhost\r\nconnection: upgrade\r\n\
             upgrade: websocket\r\nsec-websocket-version: 13\r\n\
             sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n{more}\r\n"
        )
    };
    let answer = crate::races::raw(&url, &head("")).await;
    assert!(answer.starts_with("HTTP/1.1 101"), "{answer}");
    let bearer = format!("authorization: Bearer {}\r\n", token.value);
    let answer = crate::races::raw(&url, &head(&bearer)).await;
    assert!(answer.starts_with("HTTP/1.1 500"), "{answer}");
}

#[rwfw_macros::test]
async fn an_input_takes_a_token_where_it_asks_for_a_resource() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Reviewer).await;
    let body = json!({ "text": "hi" });
    let post = |path: &str| app.post(path).json(&body).bearer(&token);
    post("/ak/note/1").await.assert_ok();
    assert_eq!(notes(&app).await, 1);
    post("/ak/note/2").await.assert_status(404);
    // Anyone may, and yet a token's answer says why it checked nothing.
    post("/ak/anyone").await.assert_status(500);
    post("/ak/anyone/said").await.assert_ok();
    code(&post("/ak/authenticated").await, 403, "insufficient_scope");
    code(&post("/ak/permitted").await, 403, "insufficient_scope");
}

// --- when it stops ---------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn every_token_that_does_not_serve_gets_the_same_answer() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    app.grant(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let revoked = app.token(&project(1, false), ProjectRole::Author).await;
    let id = revoked.id;
    let at = rwfw_core::sql::Sql::time(app.now());
    run(
        &app,
        sql!("UPDATE rwfw_api_tokens SET revoked_at = {at}, token_hash = NULL WHERE id = {id}"),
    )
    .await;
    let lost = app
        .my_token(ana.id, &project(1, false), ProjectRole::Manager)
        .await;
    let expired = app.token(&project(1, false), ProjectRole::Author).await;
    app.travel(chrono::Duration::days(91));
    let mut answers = Vec::new();
    for value in [
        format!("cs_{}", "a".repeat(52)),
        revoked.value,
        lost.value,
        expired.value,
    ] {
        let response = app.get("/ak/projects/1/view").bearer(&value).await;
        invalid(&response);
        let challenge = response.header("www-authenticate").map(str::to_string);
        answers.push((response.text(), challenge));
    }
    assert!(answers.iter().all(|answer| *answer == answers[0]));
}

#[rwfw_macros::test]
async fn a_personal_token_follows_its_owner() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    let on = project(1, false);
    app.grant(ana.id, &on, ProjectRole::Author).await;
    let token = app.my_token(ana.id, &on, ProjectRole::Author).await;
    let view = || async { ask(&app, "/ak/projects/1/view", &token).await };
    view().await.assert_ok();

    // Another role is not this one; the role back brings the token back.
    app.grant(ana.id, &on, ProjectRole::Manager).await;
    let user = ana.id;
    let role_gone = sql!("DELETE FROM rwfw_memberships WHERE user_id = {user} AND role = 'author'");
    run(&app, role_gone).await;
    invalid(&view().await);
    app.grant(ana.id, &on, ProjectRole::Author).await;
    view().await.assert_ok();

    // Out of the project, and in again.
    run(
        &app,
        sql!("DELETE FROM rwfw_memberships WHERE user_id = {user}"),
    )
    .await;
    invalid(&view().await);
    app.grant(ana.id, &on, ProjectRole::Author).await;
    view().await.assert_ok();

    // A change of password or of email ends it for good.
    let marked = app.clock();
    marked
        .scope(rwfw_core::auth::mark_credentials_changed(app.db(), user))
        .await
        .unwrap();
    invalid(&view().await);

    let token = app.my_token(ana.id, &on, ProjectRole::Author).await;
    ask(&app, "/ak/projects/1/view", &token).await.assert_ok();
    run(&app, sql!("DELETE FROM auth_users WHERE id = {user}")).await;
    invalid(&ask(&app, "/ak/projects/1/view", &token).await);
}

#[rwfw_macros::test]
async fn a_pending_owner_has_no_token() {
    let app = app_of(builder().config("auth.email_confirmation", "required")).await;
    let ana = UserFactory::new().unverified().create(&app).await;
    app.grant(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    let token = app
        .my_token(ana.id, &project(1, false), ProjectRole::Author)
        .await;
    invalid(&ask(&app, "/ak/projects/1/view", &token).await);
}

#[rwfw_macros::test]
async fn the_calls_of_a_token_are_counted() {
    let app = app_of(builder().config("api_tokens.per_token", 3)).await;
    let on = project(1, false);
    let token = app.token(&on, ProjectRole::Author).await;
    let other = app.token(&on, ProjectRole::Author).await;
    for _ in 0..3 {
        ask(&app, "/ak/projects/1/view", &token).await.assert_ok();
    }
    let limited = ask(&app, "/ak/projects/1/view", &token).await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.header("retry-after").is_some());
    ask(&app, "/ak/projects/1/view", &other).await.assert_ok();
}

/// A limit of the app's own, which the layer counts by the token and not by the address.
#[rwfw_macros::test]
async fn a_limit_by_user_counts_each_token() {
    let app = app().await;
    let on = project(1, false);
    let token = app.token(&on, ProjectRole::Author).await;
    let other = app.token(&on, ProjectRole::Author).await;
    for _ in 0..2 {
        ask(&app, "/ak/counted", &token).await.assert_ok();
    }
    ask(&app, "/ak/counted", &token).await.assert_status(429);
    ask(&app, "/ak/counted", &other).await.assert_ok();
}

#[rwfw_macros::test]
async fn the_last_use_is_written_at_most_every_five_minutes() {
    let app = app().await;
    app.freeze();
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    let id = token.id;
    let used = || async {
        let row = sql!("SELECT last_used_at FROM rwfw_api_tokens WHERE id = {id}")
            .one(app.db())
            .await
            .unwrap();
        rwfw_core::sql::get_time(&row, "last_used_at").unwrap()
    };
    assert_eq!(used().await, None);
    ask(&app, "/ak/projects/1/view", &token).await.assert_ok();
    let first = used().await.expect("a use");
    app.travel(chrono::Duration::minutes(4));
    ask(&app, "/ak/projects/1/view", &token).await.assert_ok();
    assert_eq!(used().await, Some(first));
    app.travel(chrono::Duration::minutes(2));
    ask(&app, "/ak/projects/1/view", &token).await.assert_ok();
    assert!(used().await > Some(first));
}

// --- the tenant ------------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_token_has_its_own_tenant() {
    let app = tenant_app().await;
    let token = app.token(&project(1, true), ProjectRole::Author).await;
    let scope: Value = ask(&app, "/ak/o/1/scope", &token).await.json();
    assert_eq!(scope, json!({ "tenant": "1", "user": null }));
    // A path without the tenant gets the token's.
    let scope: Value = ask(&app, "/ak/scope", &token).await.json();
    assert_eq!(scope, json!({ "tenant": "1", "user": null }));
    ask(&app, "/ak/o/2/scope", &token).await.assert_status(404);
    let listed: Vec<i64> = ask(&app, "/ak/pool-list", &token).await.json();
    assert_eq!(listed, [1]);

    let body = json!({ "text": "hi" });
    app.post("/ak/o/1/note/1")
        .json(&body)
        .bearer(&token)
        .await
        .assert_ok();
    app.post("/ak/o/2/note/1")
        .json(&body)
        .bearer(&token)
        .await
        .assert_status(404);
    app.post("/ak/o/2/note/3")
        .json(&body)
        .bearer(&token)
        .await
        .assert_status(404);
    assert_eq!(notes(&app).await, 1);
}

/// The check says what the list says, also for a child that leaves its tenant out.
#[rwfw_macros::test]
async fn a_child_without_a_tenant_follows_its_root() {
    let app = tenant_app().await;
    let token = app.token(&project(1, true), ProjectRole::Author).await;
    ask(&app, "/ak/sketches/11", &token).await.assert_ok();
    ask(&app, "/ak/sketches/12", &token)
        .await
        .assert_status(404);
    ask(&app, "/ak/sketches/13", &token)
        .await
        .assert_status(404);
    assert_filter_matches_token::<Sketch>(&app, &token, SketchAction::View).await;
}

#[rwfw_macros::test]
async fn an_id_used_again_in_another_tenant_does_not_open() {
    let app = tenant_app().await;
    let token = app.token(&project(1, true), ProjectRole::Author).await;
    ask(&app, "/ak/projects/1/view", &token).await.assert_ok();
    run(
        &app,
        sql!("UPDATE ak_projects SET tenant_id = '2' WHERE id = 1"),
    )
    .await;
    ask(&app, "/ak/projects/1/view", &token)
        .await
        .assert_status(404);
}

// --- a server of tools -------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_tool_runs_apart_from_the_request() {
    let app = tenant_app().await;
    let token = app.token(&project(1, true), ProjectRole::Author).await;
    let tool = |what: &str| {
        app.post(&format!("/ak/tool/{what}"))
            .json(&json!({}))
            .bearer(&token)
    };
    let done: Value = tool("works").await.json();
    assert_eq!(done, json!({ "project": 1 }));
    assert_eq!(notes(&app).await, 1);

    code(&tool("fails").await, 409, "tool_failed");
    let postgres = app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres;
    // On SQLite each statement commits on its own, as in a request.
    assert_eq!(notes(&app).await, if postgres { 1 } else { 2 });

    let reviewer = app.token(&project(1, true), ProjectRole::Reviewer).await;
    let refused = app
        .post("/ak/tool/works")
        .json(&json!({}))
        .bearer(&reviewer)
        .await;
    code(&refused, 403, "insufficient_scope");
}

/// Two connections of the same pool for one request would, with enough of them, wait for each
/// other: it is an error at the first, and only where a request holds one.
#[rwfw_macros::test]
async fn a_tool_does_not_run_inside_the_requests_transaction() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    let postgres = app.db().get_database_backend() == sea_orm::DatabaseBackend::Postgres;
    ask(&app, "/ak/mixed/open", &token)
        .await
        .assert_status(if postgres { 500 } else { 200 });
    ask(&app, "/ak/mixed/ended", &token).await.assert_ok();
}

// --- the app's own rules ------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn an_app_with_its_own_rules_reads_the_token() {
    let app = app().await;
    let id = Uuid::from_u128(0xca);
    let ana = UserFactory::new().create(&app).await;
    let user = ana.id;
    run(
        &app,
        sql!("INSERT INTO ak_members (workspace, user_id, role) VALUES ({id}, {user}, 'agent')"),
    )
    .await;
    let resource = app.token_on(&workspace(id), "reader").await;
    let personal = app.my_token_on(user, &workspace(id), "agent").await;
    let path = format!("/ak/w/{id}");
    let read: Value = ask(&app, &path, &resource).await.json();
    assert_eq!(read, json!({ "role": "reader", "owner": null }));
    let read: Value = ask(&app, &path, &personal).await.json();
    assert_eq!(read, json!({ "role": "agent", "owner": user }));
    let other = format!("/ak/w/{}", Uuid::from_u128(0xcb));
    ask(&app, &other, &resource).await.assert_status(404);

    // `owner_holds` says no; the token of the resource goes on.
    run(&app, sql!("DELETE FROM ak_members")).await;
    invalid(&ask(&app, &path, &personal).await);
    ask(&app, &path, &resource).await.assert_ok();
    // A token of a workspace opens no project.
    ask(&app, "/ak/projects/1/view", &resource)
        .await
        .assert_status(404);
}

// --- off --------------------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn off_a_bearer_is_nobodys() {
    let app = app_of(TestApp::builder().config("database.runtime_role", ROLE)).await;
    let wrong = format!("cs_{}", "a".repeat(52));
    // As before the version: the login page for a page, and `.tokens()` does nothing.
    let page = app.get("/ak/person").bearer(&wrong).await;
    assert_eq!(page.status(), StatusCode::SEE_OTHER);
    app.get("/ak/forgets").bearer(&wrong).await.assert_ok();
    let method = Method::DELETE;
    let forged = app
        .request(method, "/ak/projects/1/view")
        .bearer(&wrong)
        .await;
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);
}
