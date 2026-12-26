//! The `api-tokens:*` commands of support.

use rwfw_core::app::RwfwApp;
use rwfw_core::process::run_api_tokens_for_test;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestUser, UserFactory};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::model::*;

/// An author of the project 1, signed in.
async fn author(app: &TestApp) -> TestUser {
    let user = UserFactory::new().create(app).await;
    app.grant(user.id, &project(1, false), ProjectRole::Author)
        .await;
    app.sign_in(user.id).await;
    user
}

/// A token of the project 1, made on its page: the id and the value.
async fn make(app: &TestApp, name: &str, personal: bool) -> (Uuid, String) {
    let response = app
        .post("/ak/manage/1")
        .json(&json!({ "name": name, "role": "author", "personal": personal }))
        .await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
    let body: Value = response.json();
    (
        body["id"].as_str().unwrap().parse().unwrap(),
        body["value"].as_str().unwrap().to_string(),
    )
}

async fn command(app: &TestApp, line: &[&str]) -> String {
    run_api_tokens_for_test(app.state(), line).await.unwrap()
}

async fn refused(app: &TestApp, line: &[&str]) -> String {
    match run_api_tokens_for_test(app.state(), line).await {
        Ok(out) => panic!("{line:?} should fail: {out}"),
        Err(error) => error.to_string(),
    }
}

/// The line of the token `id` in a list.
#[track_caller]
fn line_of(out: &str, id: Uuid) -> &str {
    let id = id.to_string();
    out.lines()
        .find(|line| line.starts_with(&id))
        .unwrap_or_else(|| panic!("{id} is not in {out}"))
}

#[rwfw_macros::test]
async fn the_command_lists_the_tokens_and_no_hash() {
    let app = app().await;
    let ana = author(&app).await;
    let (of_project, value) = make(&app, "Site agent", false).await;
    let (hers, _) = make(&app, "Laptop", true).await;

    let out = command(&app, &["api-tokens:list"]).await;
    let line = line_of(&out, of_project);
    for part in ["live", "Site agent", "ak_project/1", "author", "resource"] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(line.contains(&ana.email), "{line}");
    assert!(line.contains(&value[..7]), "{line}");
    assert!(line_of(&out, hers).contains("Laptop"), "{out}");
    assert!(!out.contains(&value), "{out}");
    assert!(!out.contains(&rwfw_core::auth::token_hash(&value)), "{out}");

    let by_email = command(&app, &["api-tokens:list", "--user", &ana.email]).await;
    assert!(by_email.contains(&hers.to_string()), "{by_email}");
    assert!(!by_email.contains(&of_project.to_string()), "{by_email}");
    let id = ana.id.to_string();
    let by_id = command(&app, &["api-tokens:list", "--user", &id]).await;
    assert_eq!(by_id, by_email);

    let none = command(&app, &["api-tokens:list", "--kind", "workspace"]).await;
    assert_eq!(none, "No token to list.\n");
    let none = command(&app, &["api-tokens:list", "--tenant", "9"]).await;
    assert_eq!(none, "No token to list.\n");

    rwfw_core::auth::mark_credentials_changed(app.db(), ana.id)
        .await
        .unwrap();
    let out = command(&app, &["api-tokens:list"]).await;
    assert!(
        line_of(&out, hers).contains("stopped (credentials)"),
        "{out}"
    );
}

#[rwfw_macros::test]
async fn the_resource_of_a_uuid_is_found_with_its_hyphens() {
    let app = app().await;
    author(&app).await;
    let workspace = Uuid::from_u128(0xabc);
    let response = app
        .post(&format!("/ak/w/{workspace}/false/agent"))
        .json(&json!({}))
        .await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());

    let typed = workspace.to_string();
    let out = command(&app, &["api-tokens:list", "--resource", &typed]).await;
    assert!(
        out.contains(&format!("workspace/{}", workspace.simple())),
        "{out}"
    );
}

#[rwfw_macros::test]
async fn the_command_revokes_and_says_nobody_was_told() {
    let app = app().await;
    author(&app).await;
    let (id, value) = make(&app, "Site agent", false).await;
    let typed = id.to_string();

    let line = ["api-tokens:revoke", &typed, "--reason", "leaked"];
    let out = command(&app, &line).await;
    assert!(out.starts_with("Revoked token"), "{out}");
    assert!(out.contains("Nobody was told."), "{out}");
    app.get("/ak/projects/1/view")
        .bearer(&value)
        .await
        .assert_status(401);
    let reason: String = sql!("SELECT revoked_reason FROM rwfw_api_tokens WHERE id = {id}")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "revoked_reason")
        .unwrap();
    assert_eq!(reason, "leaked");

    let again = command(&app, &line).await;
    assert!(again.contains("was already revoked"), "{again}");
    assert!(again.contains("Nobody was told."), "{again}");

    let listed = command(&app, &["api-tokens:list"]).await;
    assert_eq!(listed, "No token to list.\n");
    let all = command(&app, &["api-tokens:list", "--all"]).await;
    assert!(line_of(&all, id).contains("revoked"), "{all}");

    let unknown = Uuid::from_u128(1).to_string();
    let error = refused(&app, &["api-tokens:revoke", &unknown]).await;
    assert_eq!(error, format!("no token has the id {unknown}"));
    let error = refused(&app, &["api-tokens:revoke", "x"]).await;
    assert_eq!(error, "the id of a token is a UUID, not `x`");
}

#[rwfw_macros::test]
async fn in_production_it_revokes_only_with_force() {
    let app = builder()
        .boot(
            async |config| {
                let config = config.with_override("env", "production")?;
                declared(RwfwApp::new(config)).build().await
            },
            run_migrations,
        )
        .await;
    // Straight into the table: only the command is under test here.
    let id = Uuid::from_u128(7);
    raw_token(&app, id, "author").await;
    let typed = id.to_string();

    let error = refused(&app, &["api-tokens:revoke", &typed]).await;
    assert!(error.contains("--force"), "{error}");
    let listed = command(&app, &["api-tokens:list"]).await;
    assert!(line_of(&listed, id).contains("live"), "{listed}");

    let out = command(&app, &["api-tokens:revoke", &typed, "--force"]).await;
    assert!(out.starts_with("Revoked token"), "{out}");
}

#[rwfw_macros::test]
async fn the_commands_fail_when_the_tokens_are_off() {
    let app = app_of(builder().config("api_tokens.enabled", false)).await;
    let id = Uuid::from_u128(1).to_string();
    for line in [
        &["api-tokens:list"][..],
        &["api-tokens:revoke", id.as_str()],
    ] {
        let error = refused(&app, line).await;
        assert!(error.contains("api_tokens.enabled"), "{error}");
    }
}
