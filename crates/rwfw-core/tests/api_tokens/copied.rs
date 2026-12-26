//! An app that had a table of keys of its own: the statement of `UPGRADING.md`, as it is written
//! there, and the values people already have.

use rwfw_core::auth::token_hash;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::UserFactory;
use sea_orm::{ConnectionTrait, DatabaseBackend};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::model::*;

/// The statement of the guide, for the type this app declares.
fn statement() -> String {
    let guide = concat!(env!("CARGO_MANIFEST_DIR"), "/../../UPGRADING.md");
    let guide = std::fs::read_to_string(guide).unwrap();
    let from = guide.find("INSERT INTO rwfw_api_tokens").unwrap();
    let length = guide[from..].find("```").unwrap();
    let statement = &guide[from..from + length];
    assert!(statement.contains("'project',"), "{statement}");
    statement.replace("'project',", "'workspace',")
}

/// Postgres only, as the statement says.
#[rwfw_macros::test]
async fn the_keys_of_an_app_are_copied_and_nobody_changes_theirs() {
    let app = tenant_app().await;
    if app.db().get_database_backend() != DatabaseBackend::Postgres {
        return;
    }
    let ana = UserFactory::new().create(&app).await;
    let workspace = Uuid::from_u128(0xca);
    let user = ana.id;
    run(
        &app,
        sql!("INSERT INTO ak_members (workspace, user_id, role) VALUES ({workspace}, {user}, 'agent')"),
    )
    .await;
    app.db()
        .execute_unprepared(
            "CREATE TABLE agent_tokens (id UUID PRIMARY KEY, organization_id BIGINT NOT NULL,
                project_id UUID NOT NULL, role TEXT NOT NULL, name TEXT NOT NULL,
                token_sha256 TEXT NOT NULL, hint TEXT NOT NULL, created_by UUID,
                personal BOOLEAN NOT NULL, created_at TIMESTAMPTZ NOT NULL,
                rotated_at TIMESTAMPTZ, expires_at TIMESTAMPTZ NOT NULL,
                last_used_at TIMESTAMPTZ, revoked_at TIMESTAMPTZ, revoked_by UUID)",
        )
        .await
        .unwrap();
    // A value of an alphabet of the app's own: letters and all the digits.
    let value = |digit: char| format!("cs_{}{digit}", "k9".repeat(25) + "x");
    let keys = [
        (1_u128, "site", false, false, value('0')),
        (2, "laptop", true, false, value('1')),
        (3, "old", false, true, value('8')),
    ];
    let now = app.clock().now();
    let fill = async {
        for (id, name, personal, revoked, value) in &keys {
            let id = Uuid::from_u128(*id);
            let (hash, hint) = (token_hash(value), value[..7].to_string());
            // Made 100 days ago and rotated 60 ago, for 90 days: 30 are left.
            let at = |days| Sql::time(now + chrono::Duration::days(days));
            let (made, rotated, used, end) = (at(-100), at(-60), at(-1), at(30));
            let revoked = if *revoked {
                sql!("{used}")
            } else {
                sql!("NULL")
            };
            run(
                &app,
                sql!(
                    "INSERT INTO agent_tokens VALUES ({id}, 1, {workspace}, 'agent', {name}, \
                        {hash}, {hint}, {user}, {personal}, {made}, {rotated}, {end}, {used}, \
                        {revoked}, NULL)"
                ),
            )
            .await;
        }
    };
    app.clock().scope(fill).await;
    app.db().execute_unprepared(&statement()).await.unwrap();

    let dates = sql!(
        "SELECT COUNT(*) AS n FROM rwfw_api_tokens \
          WHERE expires_at - secret_at = INTERVAL '90 days' AND last_used_at IS NOT NULL"
    );
    let kept: i64 = dates.one(app.db()).await.unwrap().try_get("", "n").unwrap();
    assert_eq!(kept, 3, "a rotation gives the 90 days again");

    let ask = |value: &str| app.get(&format!("/ak/w/{workspace}")).bearer(value);
    let site: Value = ask(&keys[0].4).await.json();
    assert_eq!(site, json!({ "role": "agent", "owner": null }));
    let laptop: Value = ask(&keys[1].4).await.json();
    assert_eq!(laptop, json!({ "role": "agent", "owner": user }));
    ask(&keys[2].4).await.assert_status(401);

    // They are the framework's from here on.
    rwfw_core::auth::mark_credentials_changed(app.db(), user)
        .await
        .unwrap();
    ask(&keys[1].4).await.assert_status(401);
    ask(&keys[0].4).await.assert_ok();
}
