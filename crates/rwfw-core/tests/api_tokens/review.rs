//! The notice of the tokens to review, once for each tenant.

use rwfw_core::api_tokens::{ApiTokensNeedReview, notify_review};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestToken, UserFactory};
use sea_orm::TransactionTrait;
use uuid::Uuid;

use crate::model::*;

/// `user` saw the value of `token`, with the password they have now.
async fn saw(app: &TestApp, user: Uuid, token: &TestToken) {
    let id = token.id;
    run(
        app,
        sql!("UPDATE rwfw_api_tokens SET secret_by = {user} WHERE id = {id}"),
    )
    .await;
}

/// The password changes and the app is told, in one transaction.
async fn new_password(app: &TestApp, user: Uuid) {
    let change = async {
        let tx = app.db().begin().await.unwrap();
        rwfw_core::auth::mark_credentials_changed(&tx, user)
            .await
            .unwrap();
        notify_review(app.state(), &tx, user).await;
        tx.commit().await.unwrap();
    };
    app.clock().scope(change).await;
}

fn told(app: &TestApp) -> Vec<ApiTokensNeedReview> {
    let told = app.state().get::<Told>().unwrap();
    let mut told = std::mem::take(&mut *told.lock().unwrap());
    told.sort_by(|a, b| a.tokens[0].tenant.cmp(&b.tokens[0].tenant));
    told
}

#[rwfw_macros::test]
async fn each_tenant_is_told_of_its_own() {
    let app = tenant_app().await;
    let ana = UserFactory::new().create(&app).await;
    let first = app.token(&project(1, true), ProjectRole::Author).await;
    let second = app.token(&project(2, true), ProjectRole::Author).await;
    let other = app.token(&project(3, true), ProjectRole::Reviewer).await;
    for token in [&first, &second, &other] {
        saw(&app, ana.id, token).await;
    }
    // Not theirs, and a personal one, which stops instead.
    app.token(&project(1, true), ProjectRole::Author).await;
    app.grant(ana.id, &project(1, true), ProjectRole::Author)
        .await;
    let personal = app
        .my_token(ana.id, &project(1, true), ProjectRole::Author)
        .await;
    saw(&app, ana.id, &personal).await;

    new_password(&app, ana.id).await;
    assert!(told(&app).is_empty(), "it comes after the change");
    app.jobs().drain().await;
    let told = told(&app);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told.iter().all(|event| event.user == ana.id));
    let mut ids: Vec<_> = told[0].tokens.iter().map(|token| token.id).collect();
    ids.sort();
    let mut expected = [first.id, second.id];
    expected.sort();
    assert_eq!(ids, expected);
    let token = &told[1].tokens[0];
    assert_eq!((token.id, token.role.as_str()), (other.id, "reviewer"));
    assert_eq!(token.tenant.as_deref(), Some("2"));
    assert_eq!(token.kind, "ak_project");
    assert_eq!(token.target().resource::<i64>().unwrap(), 3);
}

#[rwfw_macros::test]
async fn nobody_is_told_of_what_was_seen_to_since() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    saw(&app, ana.id, &token).await;
    new_password(&app, ana.id).await;
    // Revoked before the job ran.
    let id = token.id;
    let revoke = async {
        let now = rwfw_core::sql::Sql::now();
        run(
            &app,
            sql!(
                "UPDATE rwfw_api_tokens SET revoked_at = {now}, token_hash = NULL WHERE id = {id}"
            ),
        )
        .await;
    };
    app.clock().scope(revoke).await;
    app.jobs().drain().await;
    assert!(told(&app).is_empty());

    // And no job for whoever saw nothing.
    let bo = UserFactory::new().create(&app).await;
    new_password(&app, bo.id).await;
    assert!(app.jobs().drain().await.is_empty());
}

/// A change of password that rolls back tells nobody.
#[rwfw_macros::test]
async fn a_change_undone_tells_nobody() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    saw(&app, ana.id, &token).await;
    let change = async {
        let tx = app.db().begin().await.unwrap();
        rwfw_core::auth::mark_credentials_changed(&tx, ana.id)
            .await
            .unwrap();
        notify_review(app.state(), &tx, ana.id).await;
        tx.rollback().await.unwrap();
    };
    app.clock().scope(change).await;
    assert!(app.jobs().drain().await.is_empty());
}
