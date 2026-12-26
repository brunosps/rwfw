//! What happens while a request runs: the token, or whoever asks for one, stops in the middle.

use std::sync::Arc;
use std::time::Duration;

use rwfw_core::api_tokens::{Target, forget, revoke_for};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestResponse, TestToken, UserFactory};
use sea_orm::{ConnectionTrait, DatabaseBackend, TransactionTrait};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

use crate::model::*;

/// More than any step takes, so a lock that never ends fails here and not in the harness.
const SOON: Duration = Duration::from_secs(20);

/// Send `head` to `url` as it is and read the start of the answer.
pub async fn raw(url: &str, head: &str) -> String {
    let mut socket = connect(url).await;
    socket.write_all(head.as_bytes()).await.unwrap();
    answer(&mut socket).await
}

async fn connect(url: &str) -> TcpStream {
    TcpStream::connect(url.trim_start_matches("http://"))
        .await
        .unwrap()
}

async fn answer(socket: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 4096];
    let read = async {
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            let count = socket.read(&mut buffer).await.unwrap();
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
    };
    tokio::time::timeout(SOON, read).await.expect("an answer");
    String::from_utf8_lossy(&bytes).into_owned()
}

fn is_postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == DatabaseBackend::Postgres
}

fn gate(app: &TestApp) -> Arc<Gate> {
    app.state().get::<Gate>().unwrap()
}

/// What stops a token.
#[derive(Clone, Copy, Debug)]
enum End {
    Revoked,
    Leaked,
    Password,
    Role,
}

async fn end(app: &TestApp, token: &TestToken, owner: Uuid, how: End) {
    let id = token.id;
    let stop = async {
        match how {
            End::Revoked => {
                let now = rwfw_core::sql::Sql::now();
                sql!(
                    "UPDATE rwfw_api_tokens SET revoked_at = {now}, token_hash = NULL \
                      WHERE id = {id}"
                )
                .execute(app.db())
                .await
                .unwrap();
            }
            End::Leaked => {
                sql!("UPDATE rwfw_api_tokens SET token_hash = 'another' WHERE id = {id}")
                    .execute(app.db())
                    .await
                    .unwrap();
            }
            End::Password => rwfw_core::auth::mark_credentials_changed(app.db(), owner)
                .await
                .unwrap(),
            End::Role => {
                sql!("DELETE FROM rwfw_memberships WHERE user_id = {owner}")
                    .execute(app.db())
                    .await
                    .unwrap();
            }
        }
    };
    // It never waits for the request that is running.
    tokio::time::timeout(SOON, app.clock().scope(stop))
        .await
        .unwrap_or_else(|_| panic!("{how:?} waited for the request"));
}

async fn author(app: &TestApp) -> (Uuid, TestToken) {
    let ana = UserFactory::new().create(app).await;
    let on = project(1, false);
    app.grant(ana.id, &on, ProjectRole::Author).await;
    (ana.id, app.my_token(ana.id, &on, ProjectRole::Author).await)
}

#[track_caller]
fn stopped(response: &TestResponse, how: End) {
    assert_eq!(
        response.status().as_u16(),
        401,
        "{how:?}: {}",
        response.text()
    );
    assert_eq!(response.json::<Value>()["code"], "invalid_token");
}

/// The handler wrote and has not answered: the commit reads the token again. Postgres only, where
/// a request is a transaction.
#[rwfw_macros::test]
async fn a_token_that_stops_before_the_commit_writes_nothing() {
    let app = app().await;
    if !is_postgres(&app) {
        return;
    }
    for how in [End::Revoked, End::Leaked, End::Password, End::Role] {
        let (owner, token) = author(&app).await;
        let gate = gate(&app);
        let request = tokio::spawn(
            app.post("/ak/slow/1")
                .json(&json!({}))
                .bearer(&token)
                .send(),
        );
        tokio::time::timeout(SOON, gate.entered.notified())
            .await
            .expect("the handler");
        end(&app, &token, owner, how).await;
        gate.go.notify_one();
        stopped(&request.await.unwrap(), how);
        assert_eq!(notes(&app).await, 0, "{how:?}");
    }
    // And one that goes on serving writes.
    let (_, token) = author(&app).await;
    let gate = gate(&app);
    gate.go.notify_one();
    app.post("/ak/slow/1")
        .json(&json!({}))
        .bearer(&token)
        .await
        .assert_ok();
    assert_eq!(notes(&app).await, 1);
}

/// A tool of an MCP server, in a task apart, reads the token again before its own commit.
#[rwfw_macros::test]
async fn a_tool_whose_token_stops_writes_nothing() {
    let app = app().await;
    if !is_postgres(&app) {
        return;
    }
    let (owner, token) = author(&app).await;
    let gate = gate(&app);
    let request = tokio::spawn(
        app.post("/ak/tool/waits")
            .json(&json!({}))
            .bearer(&token)
            .send(),
    );
    tokio::time::timeout(SOON, gate.entered.notified())
        .await
        .expect("the tool");
    end(&app, &token, owner, End::Revoked).await;
    gate.go.notify_one();
    stopped(&request.await.unwrap(), End::Revoked);
    assert_eq!(notes(&app).await, 0);
}

/// The body comes in two halves and the token stops between them, on both databases. The
/// revocation waits for nobody.
#[rwfw_macros::test]
async fn a_body_that_ends_after_the_token_writes_nothing() {
    let app = app().await;
    let url = app.serve().await;
    for how in [End::Revoked, End::Leaked, End::Password, End::Role] {
        let (owner, token) = author(&app).await;
        let body = r#"{"text":"half and half"}"#;
        let (first, second) = body.split_at(8);
        let head = format!(
            "POST /ak/note/1 HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\
             content-type: application/json\r\ncontent-length: {}\r\n\
             authorization: Bearer {}\r\n\r\n{first}",
            body.len(),
            token.value
        );
        let mut socket = connect(&url).await;
        socket.write_all(head.as_bytes()).await.unwrap();
        // The door has seen the token once its use is written.
        let id = token.id;
        let mut used = false;
        for _ in 0..400 {
            used = sql!(
                "SELECT 1 AS used FROM rwfw_api_tokens WHERE id = {id} AND last_used_at IS NOT NULL"
            )
            .optional(app.db())
            .await
            .unwrap()
            .is_some();
            if used {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(used, "{how:?}: the request never came to the door");
        end(&app, &token, owner, how).await;
        socket.write_all(second.as_bytes()).await.unwrap();
        let answer = answer(&mut socket).await;
        assert!(answer.starts_with("HTTP/1.1 401"), "{how:?}: {answer}");
        assert_eq!(notes(&app).await, 0, "{how:?}");
    }
}

/// Whoever asks for a token loses the session, or the role, while the request runs.
#[rwfw_macros::test]
async fn whoever_stops_in_the_middle_creates_nothing() {
    let app = app().await;
    for (personal, password) in [(false, true), (true, true), (false, false), (true, false)] {
        let ana = UserFactory::new().create(&app).await;
        app.grant(ana.id, &project(1, false), ProjectRole::Author)
            .await;
        app.sign_in(ana.id).await;
        let gate = gate(&app);
        let ask = json!({ "name": "late", "role": "author", "personal": personal, "wait": true });
        let request = tokio::spawn(app.post("/ak/manage/1").json(&ask).send());
        tokio::time::timeout(SOON, gate.entered.notified())
            .await
            .expect("the handler");
        let user = ana.id;
        let stop = async {
            if password {
                rwfw_core::auth::mark_credentials_changed(app.db(), user)
                    .await
                    .unwrap();
                rwfw_core::auth::revoke_sessions(app.db(), user, None)
                    .await
                    .unwrap();
            } else {
                sql!("DELETE FROM rwfw_memberships WHERE user_id = {user}")
                    .execute(app.db())
                    .await
                    .unwrap();
            }
        };
        tokio::time::timeout(SOON, app.clock().scope(stop))
            .await
            .expect("it waits for nobody");
        gate.go.notify_one();
        let refused = request.await.unwrap();
        let status = refused.status().as_u16();
        let expected = match (password, personal) {
            (true, _) => 401,
            (false, true) => 422,
            // The action is asked again: the project is no longer seen.
            (false, false) => 404,
        };
        assert_eq!(status, expected, "{}", refused.text());
        let made: i64 = sql!("SELECT COUNT(*) AS n FROM rwfw_api_tokens")
            .one(app.db())
            .await
            .unwrap()
            .try_get("", "n")
            .unwrap();
        assert_eq!(made, 0, "personal {personal}, password {password}");
    }
}

#[rwfw_macros::test]
async fn of_twenty_at_once_one_wins() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    app.grant(ana.id, &project(1, false), ProjectRole::Manager)
        .await;
    app.sign_in(ana.id).await;
    let ask = json!({ "name": "the same", "role": "author" });
    let all = (0..20).map(|_| app.post("/ak/manage/1").json(&ask).send());
    let answers = futures_util::future::join_all(all).await;
    let made: Vec<_> = answers
        .iter()
        .filter(|answer| answer.status().as_u16() == 200)
        .collect();
    assert_eq!(made.len(), 1);
    assert!(
        answers
            .iter()
            .all(|answer| matches!(answer.status().as_u16(), 200 | 422)),
        "{:?}",
        answers.iter().map(TestResponse::status).collect::<Vec<_>>()
    );

    let body: Value = made[0].json();
    let (id, value) = (
        body["id"].as_str().unwrap(),
        body["value"].as_str().unwrap(),
    );
    let ask = json!({ "seen": &value[..7] });
    let path = format!("/ak/manage/1/{id}/rotate");
    // The hour of the creation is over: what a person makes in one is counted.
    app.travel(chrono::Duration::hours(2));
    let all = (0..20).map(|_| app.post(&path).json(&ask).send());
    let answers = futures_util::future::join_all(all).await;
    let rotated: Vec<_> = answers
        .iter()
        .filter(|answer| answer.status().as_u16() == 200)
        .collect();
    assert_eq!(rotated.len(), 1);
    let last: Value = rotated[0].json();
    app.get("/ak/projects/1/view")
        .bearer(last["value"].as_str().unwrap())
        .await
        .assert_ok();
}

/// Fifty calls of one token, with one of them holding its row, leave a connection for a page.
#[rwfw_macros::test]
async fn the_calls_of_a_token_do_not_wait_for_each_other() {
    let app = app().await;
    if !is_postgres(&app) {
        return;
    }
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    let gate = gate(&app);
    let open = tokio::spawn(
        app.post("/ak/slow/1")
            .json(&json!({}))
            .bearer(&token)
            .send(),
    );
    tokio::time::timeout(SOON, gate.entered.notified())
        .await
        .expect("the handler");
    let id = token.id;
    run(
        &app,
        sql!("UPDATE rwfw_api_tokens SET last_used_at = NULL WHERE id = {id}"),
    )
    .await;
    let calls = (0..50).map(|_| app.get("/ak/projects/1/view").bearer(&token).send());
    let answers = tokio::time::timeout(SOON, futures_util::future::join_all(calls))
        .await
        .expect("the calls end while a write is open");
    assert!(answers.iter().all(|answer| answer.status().is_success()));
    app.get("/ak/maybe").await.assert_ok();
    gate.go.notify_one();
    open.await.unwrap().assert_ok();
}

/// A row of the app's points to the token, and the request that wrote it is still running: ending
/// the token waits for nobody, and the request then writes nothing. Postgres only.
#[rwfw_macros::test]
async fn an_owner_ends_a_token_that_is_writing() {
    let app = app().await;
    if !is_postgres(&app) {
        return;
    }
    for what in ["revoke", "rotate"] {
        let (owner, token) = author(&app).await;
        app.sign_in(owner).await;
        let gate = gate(&app);
        let request = tokio::spawn(
            app.post("/ak/slow/1")
                .json(&json!({}))
                .bearer(&token)
                .send(),
        );
        tokio::time::timeout(SOON, gate.entered.notified())
            .await
            .expect("the handler");
        let ask = json!({ "personal": true, "seen": &token.value[..7], "leaked": true });
        let end = app
            .post(&format!("/ak/manage/1/{}/{what}", token.id))
            .json(&ask)
            .send();
        tokio::time::timeout(SOON, end)
            .await
            .expect("it waits for nobody")
            .assert_ok();
        gate.go.notify_one();
        stopped(&request.await.unwrap(), End::Leaked);
        assert_eq!(notes(&app).await, 0, "{what}");
    }
}

/// The end came first and its transaction is still open: the commit waits to know, and writes
/// nothing. One that read without the lock would write after the end. Postgres only.
#[rwfw_macros::test]
async fn a_commit_waits_for_an_end_that_is_running() {
    let app = app().await;
    if !is_postgres(&app) {
        return;
    }
    for how in [End::Revoked, End::Password] {
        let (owner, token) = author(&app).await;
        let gate = gate(&app);
        let request = tokio::spawn(
            app.post("/ak/slow/1")
                .json(&json!({}))
                .bearer(&token)
                .send(),
        );
        tokio::time::timeout(SOON, gate.entered.notified())
            .await
            .expect("the handler");
        let (id, now) = (token.id, rwfw_core::sql::Sql::time(app.now()));
        let tx = app.db().begin().await.unwrap();
        let end = match how {
            End::Revoked => sql!(
                "UPDATE rwfw_api_tokens SET revoked_at = {now}, token_hash = NULL WHERE id = {id}"
            ),
            _ => sql!("UPDATE auth_users SET credentials_changed_at = {now} WHERE id = {owner}"),
        };
        end.execute(&tx).await.unwrap();
        gate.go.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!request.is_finished(), "{how:?}: it did not wait");
        tx.commit().await.unwrap();
        let response = tokio::time::timeout(SOON, request)
            .await
            .expect("an answer")
            .unwrap();
        stopped(&response, how);
        assert_eq!(notes(&app).await, 0, "{how:?}");
    }
}

/// Whoever ends all the tokens of a resource, or of a person there, ends the one that is being
/// created too. Postgres only: SQLite runs one at a time.
#[rwfw_macros::test]
async fn an_end_waits_for_a_creation_that_is_running() {
    let app = app().await;
    if !is_postgres(&app) {
        return;
    }
    for personal in [false, true] {
        let ana = UserFactory::new().create(&app).await;
        let on = project(1, false);
        app.grant(ana.id, &on, ProjectRole::Author).await;
        app.sign_in(ana.id).await;
        let gate = gate(&app);
        let ask = json!({ "name": "late", "role": "author", "personal": personal, "hold": true });
        let request = tokio::spawn(app.post("/ak/manage/1").json(&ask).send());
        tokio::time::timeout(SOON, gate.entered.notified())
            .await
            .expect("the handler");
        let (theirs, user) = (app.clone(), ana.id);
        let end = tokio::spawn(async move {
            let target = Target::of(&project(1, false));
            let clock = theirs.clock();
            let end = async {
                if personal {
                    revoke_for(theirs.db(), &target, user, "left").await
                } else {
                    forget(theirs.db(), &target).await
                }
            };
            clock.scope(end).await.unwrap()
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!end.is_finished(), "personal {personal}: it did not wait");
        gate.go.notify_one();
        request.await.unwrap().assert_ok();
        let ended = tokio::time::timeout(SOON, end)
            .await
            .expect("the end")
            .unwrap();
        assert_eq!(ended, 1, "personal {personal}");
        assert_eq!(unrevoked(&app).await, 0, "personal {personal}");
    }
}

/// The global `admin` opens the page of the tokens, and may be gone when the token is asked for.
#[rwfw_macros::test]
async fn whoever_is_no_longer_admin_creates_nothing() {
    let app = app().await;
    let root = UserFactory::new().admin().create(&app).await;
    app.grant(root.id, &project(1, false), ProjectRole::Reviewer)
        .await;
    app.sign_in(root.id).await;
    let gate = gate(&app);
    let ask = json!({ "name": "late", "role": "reviewer", "wait": true });
    let request = tokio::spawn(app.post("/ak/manage/1").json(&ask).send());
    tokio::time::timeout(SOON, gate.entered.notified())
        .await
        .expect("the handler");
    let user = root.id;
    run(
        &app,
        sql!("DELETE FROM auth_user_roles WHERE user_id = {user}"),
    )
    .await;
    gate.go.notify_one();
    request.await.unwrap().assert_status(403);
    assert_eq!(unrevoked(&app).await, 0);
}
