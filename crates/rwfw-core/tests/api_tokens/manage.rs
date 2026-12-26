//! Creating, rotating, revoking and listing: who may, and what is left.

use chrono::Duration;
use rwfw_core::api_tokens::{self, Target};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestResponse, TestUser, UserFactory};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::model::*;

/// Someone with `role` on the project 1, signed in.
async fn someone(app: &TestApp, role: ProjectRole) -> TestUser {
    let user = UserFactory::new().create(app).await;
    app.grant(user.id, &project(1, false), role).await;
    app.sign_in(user.id).await;
    user
}

async fn make(app: &TestApp, name: &str, role: &str) -> TestResponse {
    app.post("/ak/manage/1")
        .json(&json!({ "name": name, "role": role }))
        .await
}

async fn make_mine(app: &TestApp, name: &str, role: &str) -> TestResponse {
    app.post("/ak/manage/1")
        .json(&json!({ "name": name, "role": role, "personal": true }))
        .await
}

fn made(response: &TestResponse) -> (Uuid, String) {
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
    let body: Value = response.json();
    (
        body["id"].as_str().unwrap().parse().unwrap(),
        body["value"].as_str().unwrap().to_string(),
    )
}

async fn change(app: &TestApp, id: Uuid, what: &str, body: Value) -> TestResponse {
    app.post(&format!("/ak/manage/1/{id}/{what}"))
        .json(&body)
        .await
}

fn seen(value: &str) -> Value {
    json!({ "seen": &value[..7] })
}

async fn serves(app: &TestApp, value: &str) -> bool {
    let response = app.get("/ak/projects/1/view").bearer(value).await;
    match response.status().as_u16() {
        200 => true,
        401 => false,
        other => panic!("{other}: {}", response.text()),
    }
}

/// The token `id` as the page of the project lists it.
async fn listed(app: &TestApp, id: Uuid) -> Value {
    let page: Value = app.get("/ak/manage/1").accept_json().await.json();
    page["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|token| token["id"] == json!(id))
        .unwrap_or_else(|| panic!("{id} is not in {page}"))
        .clone()
}

#[track_caller]
fn field_error(response: &TestResponse, field: &str) {
    assert_eq!(response.status().as_u16(), 422, "{}", response.text());
    let body: Value = response.json();
    assert!(body["errors"][field].is_array(), "{body}");
}

#[track_caller]
fn conflict(response: &TestResponse, code: &str) {
    assert_eq!(response.status().as_u16(), 409, "{}", response.text());
    assert_eq!(response.json::<Value>()["code"], code);
}

async fn new_password(app: &TestApp, user: Uuid) {
    let clock = app.clock();
    clock
        .scope(async {
            rwfw_core::auth::mark_credentials_changed(app.db(), user).await?;
            rwfw_core::auth::revoke_sessions(app.db(), user, None).await
        })
        .await
        .unwrap();
}

// --- creating --------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn whoever_may_creates_and_the_value_shows_once() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Author).await;
    let (id, value) = made(&make(&app, "Site agent", "author").await);
    assert!(value.starts_with("cs_") && value.len() == 55, "{value}");
    assert!(serves(&app, &value).await);

    let token = listed(&app, id).await;
    assert_eq!(token["hint"], json!(&value[..7]));
    assert_eq!(token["state"], "live");
    assert_eq!(token["personal"], json!(false));
    assert_eq!(token["created_by"]["id"], json!(ana.id));
    assert_eq!(token["seen_by"]["email"], json!(ana.email));
    let page = app.get("/ak/manage/1").accept_json().await.text();
    assert!(!page.contains(&value));
    // The database has the hash and not the value.
    let stored: String = sql!("SELECT token_hash FROM rwfw_api_tokens WHERE id = {id}")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "token_hash")
        .unwrap();
    assert_eq!(stored, rwfw_core::auth::token_hash(&value));
}

#[rwfw_macros::test]
async fn nobody_makes_a_token_stronger_than_themselves() {
    let app = app().await;
    someone(&app, ProjectRole::Author).await;
    field_error(&make(&app, "a", "manager").await, "role");
    // The reviewer does less on the project and more on its versions.
    field_error(&make(&app, "a", "reviewer").await, "role");
    made(&make(&app, "a", "author").await);
    let page: Value = app.get("/ak/manage/1").accept_json().await.json();
    assert_eq!(page["roles"], json!(["author"]));

    // The exception the code declares.
    someone(&app, ProjectRole::Manager).await;
    made(&make(&app, "b", "reviewer").await);
    made(&make(&app, "c", "manager").await);

    // Two roles together cover what each alone does not.
    let both = someone(&app, ProjectRole::Author).await;
    app.grant(both.id, &project(1, false), ProjectRole::Reviewer)
        .await;
    made(&make(&app, "d", "reviewer").await);

    // Whoever may not manage them.
    someone(&app, ProjectRole::Reviewer).await;
    make(&app, "e", "reviewer").await.assert_status(403);
    let nobody = UserFactory::new().create(&app).await;
    app.sign_in(nobody.id).await;
    make(&app, "e", "reviewer").await.assert_status(404);
    make_mine(&app, "e", "reviewer").await.assert_status(404);
}

/// Another version of the app, on the same database, knows a role this one does not.
#[rwfw_macros::test]
async fn nobody_touches_a_token_with_a_role_the_code_does_not_know() {
    let app = app().await;
    let id = Uuid::from_u128(9);
    raw_token(&app, id, "publisher").await;
    someone(&app, ProjectRole::Manager).await;
    let token = listed(&app, id).await;
    assert_eq!(token["state"], "stopped");
    assert_eq!(token["why"], "undeclared");
    let ask = json!({ "seen": "cs_abcd" });
    field_error(&change(&app, id, "rotate", ask.clone()).await, "role");
    field_error(&change(&app, id, "keep", ask).await, "role");
    let root = UserFactory::new().admin().create(&app).await;
    app.sign_in(root.id).await;
    let ask = json!({ "seen": "cs_abcd" });
    field_error(&change(&app, id, "rotate", ask).await, "role");
    // Ending it is always possible.
    let ended: bool = change(&app, id, "revoke", json!({})).await.json();
    assert!(ended);
}

#[rwfw_macros::test]
async fn the_global_admin_lends_nothing() {
    let app = app().await;
    let root = UserFactory::new().admin().create(&app).await;
    app.sign_in(root.id).await;
    // It sees the page, and has no role to give.
    let page: Value = app.get("/ak/manage/1").accept_json().await.json();
    assert_eq!(page["roles"], json!([]));
    field_error(&make(&app, "a", "reviewer").await, "role");
    make_mine(&app, "a", "reviewer").await.assert_status(404);
    app.grant(root.id, &project(1, false), ProjectRole::Author)
        .await;
    made(&make(&app, "a", "author").await);
}

#[rwfw_macros::test]
async fn a_personal_token_has_a_role_of_its_owner() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Reviewer).await;
    field_error(&make_mine(&app, "a", "author").await, "role");
    let (id, value) = made(&make_mine(&app, "a", "reviewer").await);
    assert!(serves(&app, &value).await);
    let page: Value = app.get("/ak/my/1").accept_json().await.json();
    assert_eq!(page["tokens"][0]["id"], json!(id));
    assert_eq!(page["tokens"][0]["owner"]["id"], json!(ana.id));

    // Whoever manages the project sees it, and revokes it; nobody else rotates it.
    someone(&app, ProjectRole::Manager).await;
    assert_eq!(listed(&app, id).await["personal"], json!(true));
    let refused = change(&app, id, "rotate", seen(&value)).await;
    assert_eq!(refused.status().as_u16(), 403);
    assert_eq!(refused.json::<Value>()["code"], "not_yours");
    let revoked: bool = change(&app, id, "revoke", json!({})).await.json();
    assert!(revoked);
    assert!(!serves(&app, &value).await);
}

#[rwfw_macros::test]
async fn only_a_session_manages_tokens() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Manager).await;
    let (id, value) = made(&make(&app, "a", "author").await);
    app.sign_out().await;
    app.post("/ak/manage/1")
        .json(&json!({ "name": "b", "role": "author" }))
        .await
        .assert_status(401);
    // A user the code built, with every right and no session.
    let built = |path: String, body: Value| {
        app.post(&path)
            .json(&body)
            .header("x-test-user", &ana.id.to_string())
    };
    let rotate = format!("/ak/manage/1/{id}/rotate");
    for (path, body) in [
        (
            "/ak/manage/1".to_string(),
            json!({ "name": "b", "role": "author" }),
        ),
        (rotate, seen(&value)),
    ] {
        let refused = built(path, body).await;
        assert_eq!(refused.status().as_u16(), 403, "{}", refused.text());
        assert_eq!(refused.json::<Value>()["code"], "session_required");
    }
}

#[rwfw_macros::test]
async fn the_name_and_the_days_are_checked() {
    let app = app().await;
    someone(&app, ProjectRole::Manager).await;
    made(&make(&app, "Site agent", "author").await);
    field_error(&make(&app, " site AGENT ", "author").await, "name");
    field_error(&make(&app, "  ", "author").await, "name");
    field_error(&make(&app, &"x".repeat(101), "author").await, "name");
    // The owner of a personal one is another: the name does not tell it exists.
    made(&make_mine(&app, "Site agent", "manager").await);
    field_error(&make_mine(&app, "site agent", "manager").await, "name");
    for days in [0, 366] {
        let refused = app
            .post("/ak/manage/1")
            .json(&json!({ "name": "d", "role": "author", "days": days }))
            .await;
        field_error(&refused, "days");
    }
    // The name of a revoked one is free again.
    let (id, _) = made(&make(&app, "once", "author").await);
    change(&app, id, "revoke", json!({})).await.assert_ok();
    made(&make(&app, "once", "author").await);
}

#[rwfw_macros::test]
async fn the_creations_of_a_person_are_counted() {
    let app = app().await;
    someone(&app, ProjectRole::Manager).await;
    made(&make(&app, "n0", "author").await);
    for n in 1..20 {
        // What was refused does not count.
        field_error(&make(&app, "n0", "author").await, "name");
        made(&make(&app, &format!("n{n}"), "author").await);
    }
    make(&app, "more", "author").await.assert_status(429);
    app.travel(Duration::hours(2));
    made(&make(&app, "more", "author").await);
}

#[rwfw_macros::test]
async fn a_person_has_twenty_live_tokens_on_a_resource() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Author).await;
    for _ in 0..20 {
        app.my_token(ana.id, &project(1, false), ProjectRole::Author)
            .await;
    }
    conflict(&make_mine(&app, "more", "author").await, "too_many_tokens");
    made(&make(&app, "more", "author").await);
    for _ in 0..29 {
        app.token(&project(1, false), ProjectRole::Author).await;
    }
    conflict(&make(&app, "again", "author").await, "too_many_tokens");
}

#[rwfw_macros::test]
async fn a_resource_without_its_tenant_takes_no_token() {
    let app = tenant_app().await;
    // The project of a tenant whose row lost it.
    let ana = UserFactory::new().create(&app).await;
    run(
        &app,
        sql!("UPDATE ak_projects SET tenant_id = NULL WHERE id = 1"),
    )
    .await;
    app.grant(ana.id, &project(1, false), ProjectRole::Manager)
        .await;
    app.sign_in(ana.id).await;
    make(&app, "a", "author").await.assert_status(500);
}

// --- rotating --------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_rotation_ends_the_old_value() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Manager).await;
    let (id, first) = made(&make(&app, "a", "author").await);
    let rotated = change(&app, id, "rotate", seen(&first)).await;
    let (same, second) = made(&rotated);
    assert_eq!(same, id);
    assert!(!serves(&app, &first).await);
    assert!(serves(&app, &second).await);
    // A second click, with what the page showed before.
    conflict(
        &change(&app, id, "rotate", seen(&first)).await,
        "already_rotated",
    );
    assert!(serves(&app, &second).await);
    assert_eq!(listed(&app, id).await["seen_by"]["id"], json!(ana.id));
}

#[rwfw_macros::test]
async fn the_old_value_lasts_the_hours_asked_and_no_more() {
    let app = app().await;
    someone(&app, ProjectRole::Manager).await;
    let (id, first) = made(&make(&app, "a", "author").await);
    let overlap = |value: &str, hours: u32| json!({ "seen": &value[..7], "overlap": hours });
    for hours in [0, 25] {
        field_error(
            &change(&app, id, "rotate", overlap(&first, hours)).await,
            "overlap",
        );
    }
    let (_, second) = made(&change(&app, id, "rotate", overlap(&first, 24)).await);
    assert!(serves(&app, &first).await && serves(&app, &second).await);
    assert!(listed(&app, id).await["overlap_until"].is_string());

    // Rotating again within the hours ends the oldest at once.
    let (_, third) = made(&change(&app, id, "rotate", overlap(&second, 2)).await);
    assert!(!serves(&app, &first).await);
    assert!(serves(&app, &second).await && serves(&app, &third).await);
    app.travel(Duration::hours(3));
    assert!(!serves(&app, &second).await);
    assert!(serves(&app, &third).await);

    // "It leaked" ends every one before, whatever the hours.
    let leaked = json!({ "seen": &third[..7], "overlap": 24, "leaked": true });
    let (_, fourth) = made(&change(&app, id, "rotate", leaked).await);
    assert!(!serves(&app, &third).await);
    assert!(serves(&app, &fourth).await);
}

/// Whoever still has the value that ended does not spend the calls of the new one.
#[rwfw_macros::test]
async fn the_calls_of_a_value_that_ended_count_apart() {
    let app = app_of(builder().config("api_tokens.per_token", 3)).await;
    someone(&app, ProjectRole::Manager).await;
    let (id, first) = made(&make(&app, "a", "author").await);
    let how = json!({ "seen": &first[..7], "overlap": 1 });
    let (_, second) = made(&change(&app, id, "rotate", how).await);
    app.travel(Duration::hours(2));
    let ask = |value: &str| app.get("/ak/projects/1/view").bearer(value);
    for _ in 0..3 {
        ask(&first).await.assert_status(401);
    }
    ask(&first).await.assert_status(429);
    ask(&second).await.assert_ok();
}

#[rwfw_macros::test]
async fn the_validity_starts_again_with_the_same_length() {
    let app = app().await;
    app.freeze();
    let ana = someone(&app, ProjectRole::Manager).await;
    let asked = app
        .post("/ak/manage/1")
        .json(&json!({ "name": "a", "role": "author", "days": 10 }))
        .await;
    let (id, first) = made(&asked);
    app.travel(Duration::days(9));
    // The session of then is over.
    app.sign_in(ana.id).await;
    let state = listed(&app, id).await;
    assert_eq!(state["state"], "expiring");
    // The old value never goes past its own end.
    let how = json!({ "seen": &first[..7], "overlap": 24 });
    let (_, second) = made(&change(&app, id, "rotate", how).await);
    let ends = app.now() + Duration::days(10);
    let expires: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(listed(&app, id).await["expires_at"].clone()).unwrap();
    assert!((expires - ends).num_seconds().abs() < 2, "{expires} {ends}");
    app.travel(Duration::days(10) + Duration::seconds(5));
    app.sign_in(ana.id).await;
    assert!(!serves(&app, &second).await);
    assert_eq!(listed(&app, id).await["state"], "expired");
    conflict(&change(&app, id, "rotate", seen(&second)).await, "ended");
}

#[rwfw_macros::test]
async fn after_a_change_of_password_a_rotation_always_cuts() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Author).await;
    let (id, first) = made(&make_mine(&app, "a", "author").await);
    new_password(&app, ana.id).await;
    assert!(!serves(&app, &first).await);
    app.sign_in(ana.id).await;
    let page: Value = app.get("/ak/my/1").accept_json().await.json();
    assert_eq!(page["tokens"][0]["state"], "stopped");
    assert_eq!(page["tokens"][0]["why"], "credentials");
    let how = json!({ "seen": &first[..7], "overlap": 24, "personal": true });
    let (_, second) = made(&change(&app, id, "rotate", how).await);
    assert!(!serves(&app, &first).await, "the dead value came back");
    assert!(serves(&app, &second).await);
}

// --- in review ---------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_token_of_the_resource_goes_on_marked_for_review() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Manager).await;
    let (id, value) = made(&make(&app, "a", "author").await);
    new_password(&app, ana.id).await;
    let bo = someone(&app, ProjectRole::Manager).await;
    assert!(serves(&app, &value).await);
    assert_eq!(listed(&app, id).await["state"], "review");

    // Someone looks at it and keeps it.
    change(&app, id, "keep", json!({})).await.assert_ok();
    assert_eq!(listed(&app, id).await["state"], "live");

    // The value of the hours of overlap counts by whoever saw it.
    let (_, second) = made(
        &change(
            &app,
            id,
            "rotate",
            json!({ "seen": &value[..7], "overlap": 2 }),
        )
        .await,
    );
    assert_eq!(listed(&app, id).await["seen_by"]["id"], json!(bo.id));
    new_password(&app, ana.id).await;
    assert_eq!(listed(&app, id).await["state"], "review");
    app.travel(Duration::hours(3));
    assert_eq!(listed(&app, id).await["state"], "live");
    assert!(serves(&app, &second).await);

    // A deleted account, too, until someone keeps it or rotates.
    let user = bo.id;
    let cy = someone(&app, ProjectRole::Manager).await;
    run(&app, sql!("DELETE FROM auth_users WHERE id = {user}")).await;
    assert_eq!(listed(&app, id).await["state"], "review");
    change(&app, id, "rotate", seen(&second)).await.assert_ok();
    let token = listed(&app, id).await;
    assert_eq!(token["state"], "live");
    assert_eq!(token["seen_by"]["id"], json!(cy.id));
}

#[rwfw_macros::test]
async fn whoever_left_marks_nothing() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Manager).await;
    let (id, value) = made(&make(&app, "a", "author").await);
    someone(&app, ProjectRole::Manager).await;
    let user = ana.id;
    run(
        &app,
        sql!("DELETE FROM rwfw_memberships WHERE user_id = {user}"),
    )
    .await;
    assert!(serves(&app, &value).await);
    let token = listed(&app, id).await;
    assert_eq!(token["state"], "live");
    assert_eq!(token["seen_by"]["id"], json!(ana.id));
}

// --- ending --------------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_revoked_token_keeps_its_row_and_loses_its_hash() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Manager).await;
    let (id, value) = made(&make(&app, "a", "author").await);
    let first: bool = change(&app, id, "revoke", json!({})).await.json();
    let again: bool = change(&app, id, "revoke", json!({})).await.json();
    assert!(first && !again);
    assert!(!serves(&app, &value).await);
    let token = listed(&app, id).await;
    assert_eq!(token["state"], "revoked");
    assert_eq!(token["revoked_by"]["id"], json!(ana.id));
    conflict(&change(&app, id, "rotate", seen(&value)).await, "ended");
    let hashes: i64 =
        sql!("SELECT COUNT(token_hash) + COUNT(previous_hash) AS n FROM rwfw_api_tokens")
            .one(app.db())
            .await
            .unwrap()
            .try_get("", "n")
            .unwrap();
    assert_eq!(hashes, 0);
}

#[rwfw_macros::test]
async fn a_token_is_only_changed_by_its_own_resource() {
    let app = app().await;
    let other = app.token(&project(2, false), ProjectRole::Author).await;
    someone(&app, ProjectRole::Manager).await;
    for what in ["rotate", "revoke", "keep"] {
        change(&app, other.id, what, seen(&other.value))
            .await
            .assert_status(404);
    }
    app.get("/ak/projects/2/view")
        .bearer(&other)
        .await
        .assert_ok();
}

#[rwfw_macros::test]
async fn a_deleted_resource_leaves_no_token_to_the_next() {
    let app = app().await;
    let on = project(1, false);
    let token = app.token(&on, ProjectRole::Author).await;
    let other = app.token(&project(2, false), ProjectRole::Author).await;
    let clock = app.clock();
    let ended = clock
        .scope(api_tokens::forget(app.db(), &Target::of(&on)))
        .await
        .unwrap();
    assert_eq!(ended, 1);
    assert!(!serves(&app, &token.value).await);
    app.get("/ak/projects/2/view")
        .bearer(&other)
        .await
        .assert_ok();
}

/// `authz.forget` ends the tokens with `api_tokens` off too: turned on again, one left there would
/// open whatever took the id.
#[rwfw_macros::test]
async fn a_resource_deleted_with_the_tokens_off_leaves_none() {
    let app = app_of(builder().config("api_tokens.enabled", false)).await;
    raw_token(&app, Uuid::from_u128(9), "author").await;
    someone(&app, ProjectRole::Manager).await;
    app.post("/ak/gives/1/forget").await.assert_ok();
    assert_eq!(unrevoked(&app).await, 0);
}

#[rwfw_macros::test]
async fn the_app_ends_the_tokens_of_whoever_it_removes() {
    let app = app().await;
    let on = project(1, false);
    let ana = someone(&app, ProjectRole::Author).await;
    let personal = app.my_token(ana.id, &on, ProjectRole::Author).await;
    let resource = app.token(&on, ProjectRole::Author).await;
    let clock = app.clock();
    let ended = clock
        .scope(api_tokens::revoke_for(
            app.db(),
            &Target::of(&on),
            ana.id,
            "left the team",
        ))
        .await
        .unwrap();
    assert_eq!(ended, 1);
    // The role is still there: the token is not.
    assert!(!serves(&app, &personal.value).await);
    assert!(serves(&app, &resource.value).await);
}

// --- the person's page -----------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn a_person_sees_what_they_made_everywhere() {
    let app = app().await;
    let ana = someone(&app, ProjectRole::Manager).await;
    let (of_resource, _) = made(&make(&app, "of the project", "author").await);
    let (personal, value) = made(&make_mine(&app, "mine", "manager").await);
    app.grant(ana.id, &project(2, false), ProjectRole::Author)
        .await;
    let elsewhere = app
        .my_token(ana.id, &project(2, false), ProjectRole::Author)
        .await;
    app.token(&project(2, false), ProjectRole::Author).await;

    let mine: Value = app.get("/ak/mine").accept_json().await.json();
    let mut ids: Vec<Uuid> = mine
        .as_array()
        .unwrap()
        .iter()
        .map(|token| token["id"].as_str().unwrap().parse().unwrap())
        .collect();
    let mut wanted = vec![of_resource, personal, elsewhere.id];
    ids.sort();
    wanted.sort();
    assert_eq!(ids, wanted);

    let revoke = |id: Uuid| app.post(&format!("/ak/mine/{id}")).json(&json!({}));
    assert!(revoke(personal).await.json::<bool>());
    assert!(!serves(&app, &value).await);
    // The one of the project is for whoever manages it.
    revoke(of_resource).await.assert_status(404);
}

// --- the app's own rules ------------------------------------------------------------------------------------

#[rwfw_macros::test]
async fn an_app_with_its_own_rules_creates_by_its_kind() {
    let app = app().await;
    let id = Uuid::from_u128(0xca);
    let ana = UserFactory::new().create(&app).await;
    app.sign_in(ana.id).await;
    let make = |personal: bool, role: &str| {
        app.post(&format!("/ak/w/{id}/{personal}/{role}"))
            .json(&json!({}))
    };
    field_error(&make(false, "owner").await, "role");
    let (_, value) = made(&make(false, "agent").await);
    app.get(&format!("/ak/w/{id}"))
        .bearer(&value)
        .await
        .assert_ok();
    // A personal one asks the app's `owner_holds`.
    field_error(&make(true, "agent").await, "role");
    let user = ana.id;
    run(
        &app,
        sql!("INSERT INTO ak_members (workspace, user_id, role) VALUES ({id}, {user}, 'agent')"),
    )
    .await;
    made(&make(true, "agent").await);
}
