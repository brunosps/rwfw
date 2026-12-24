//! R33, stage C: the harness of an app's tests, `TestApp::grant` and
//! `authz::testing::assert_filter_matches`. SQLite by default; Postgres (with row-level security
//! on the things) with `RWFW_TEST_DATABASE_URL`.

use std::panic::AssertUnwindSafe;

use axum::Router;
use futures_util::FutureExt;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::authz::testing::{assert_filter_matches, assert_filter_matches_in};
use rwfw_core::authz::{self, Denied, Load, Memberships, Policy, Resource, Who};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::TestApp;
use sea_orm::ConnectionTrait;
use serde_json::json;
use uuid::Uuid;

/// The runtime role of the Postgres run, which the policies keep to their tenant.
const ROLE: &str = "rwfw_authz_harness_runtime";

const ANA: Uuid = Uuid::from_u128(0xa1); // owner of the things 1 and 2
const BEN: Uuid = Uuid::from_u128(0xa2); // reader of the thing 1
const TENANT: &str = "t1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
enum ThingRole {
    Owner,
    Reader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
enum ThingAction {
    View,
    Edit,
}

fn allowed(role: ThingRole, action: ThingAction) -> bool {
    match action {
        ThingAction::View => true,
        ThingAction::Edit => role == ThingRole::Owner,
    }
}

fn unlocked(locked: bool, action: ThingAction) -> Result<(), Denied> {
    if locked && action == ThingAction::Edit {
        return Err(Denied::conflict("thing_locked", "It is locked."));
    }
    Ok(())
}

async fn locked_of(db: &impl ConnectionTrait, id: i64) -> Result<Option<bool>, AppError> {
    let row = sql!("SELECT locked FROM ah_things WHERE id = {id}")
        .optional(db)
        .await?;
    Ok(match row {
        Some(row) => Some(rwfw_core::sql::get_bool(&row, "locked")?),
        None => None,
    })
}

/// A lock that cuts in the check and in the filter.
struct Thing {
    id: i64,
    locked: bool,
}

impl Resource for Thing {
    const KIND: &'static str = "ah_thing";
    const TABLE: &'static str = "ah_things";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
}

impl Policy for Thing {
    type Root = Self;
    type Role = ThingRole;
    type Action = ThingAction;
    const VIEW: ThingAction = ThingAction::View;

    fn allows(role: ThingRole, action: ThingAction) -> bool {
        allowed(role, action)
    }

    fn refine(&self, _: &Who<ThingRole>, action: ThingAction) -> Result<(), Denied> {
        unlocked(self.locked, action)
    }

    fn refine_sql(_: &Who<ThingRole>, action: ThingAction, alias: &'static str) -> Option<Sql> {
        (action == ThingAction::Edit).then(|| sql!("NOT {alias:raw}.locked"))
    }
}

impl Load for Thing {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Thing>, AppError> {
        Ok(locked_of(db, id).await?.map(|locked| Thing { id, locked }))
    }
}

/// The same rows and the same lock, with the `refine_sql` forgotten.
struct Leaky {
    id: i64,
    locked: bool,
}

impl Resource for Leaky {
    const KIND: &'static str = "ah_leaky";
    const TABLE: &'static str = "ah_things";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
}

impl Policy for Leaky {
    type Root = Self;
    type Role = ThingRole;
    type Action = ThingAction;
    const VIEW: ThingAction = ThingAction::View;

    fn allows(role: ThingRole, action: ThingAction) -> bool {
        allowed(role, action)
    }

    fn refine(&self, _: &Who<ThingRole>, action: ThingAction) -> Result<(), Denied> {
        unlocked(self.locked, action)
    }
}

impl Load for Leaky {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Leaky>, AppError> {
        Ok(locked_of(db, id).await?.map(|locked| Leaky { id, locked }))
    }
}

/// A type whose memberships are in the framework's table, with a tenant.
struct Shelf {
    id: i64,
}

impl Resource for Shelf {
    const KIND: &'static str = "ah_shelf";
    const TABLE: &'static str = "ah_shelves";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
    fn tenant(&self) -> Option<String> {
        Some(TENANT.to_string())
    }
}

impl Policy for Shelf {
    type Root = Self;
    type Role = ThingRole;
    type Action = ThingAction;
    const VIEW: ThingAction = ThingAction::View;

    fn allows(role: ThingRole, action: ThingAction) -> bool {
        allowed(role, action)
    }
}

impl Load for Shelf {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Shelf>, AppError> {
        let row = sql!("SELECT id FROM ah_shelves WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|_| Shelf { id }))
    }
}

const POSTGRES: &str = "
CREATE TABLE ah_things (id BIGINT PRIMARY KEY, locked BOOLEAN NOT NULL DEFAULT FALSE,
    tenant_id TEXT NOT NULL);
SELECT rwfw_protect('ah_things', 'tenant_id');
CREATE TABLE ah_thing_roles (thing_id BIGINT NOT NULL, user_id UUID NOT NULL, role TEXT NOT NULL);
CREATE INDEX ah_thing_roles_user ON ah_thing_roles (user_id);
CREATE INDEX ah_thing_roles_thing ON ah_thing_roles (thing_id);
CREATE TABLE ah_shelves (id BIGINT PRIMARY KEY);
";

const SQLITE: &str = "
CREATE TABLE ah_things (id INTEGER PRIMARY KEY, locked INTEGER NOT NULL DEFAULT 0,
    tenant_id TEXT NOT NULL);
CREATE TABLE ah_thing_roles (thing_id INTEGER NOT NULL, user_id BLOB NOT NULL, role TEXT NOT NULL);
CREATE TABLE ah_shelves (id INTEGER PRIMARY KEY);
";

struct Ah;

#[async_trait::async_trait]
impl Module for Ah {
    fn name(&self) -> &str {
        "ah"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612240301",
            "create_ah_tables",
            POSTGRES,
            SQLITE,
        )]
    }
}

fn thing_roles() -> rwfw_core::authz::TableMemberships {
    Memberships::table("ah_thing_roles")
        .resource("thing_id")
        .user("user_id")
        .role("role")
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config)
        .module(Box::new(Ah))
        .resource::<Thing>(thing_roles())
        .resource::<Leaky>(thing_roles())
        .resource::<Shelf>(Memberships::framework())
        .build()
        .await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Ah)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn run(app: &TestApp, query: Sql) {
    query.execute(app.db()).await.unwrap();
}

async fn app() -> TestApp {
    let app = TestApp::builder()
        .config("database.runtime_role", ROLE)
        .boot(build, run_migrations)
        .await;
    for (id, locked) in [(1_i64, false), (2, true)] {
        run(
            &app,
            sql!("INSERT INTO ah_things (id, locked, tenant_id) VALUES ({id}, {locked}, {TENANT})"),
        )
        .await;
        run(&app, sql!("INSERT INTO ah_shelves (id) VALUES ({id})")).await;
    }
    for (thing, user, role) in [(1_i64, ANA, "owner"), (2, ANA, "owner"), (1, BEN, "reader")] {
        run(
            &app,
            sql!(
                "INSERT INTO ah_thing_roles (thing_id, user_id, role) \
                 VALUES ({thing}, {user}, {role})"
            ),
        )
        .await;
    }
    app
}

/// The message of the panic `future` ends with.
async fn failure(future: impl Future<Output = ()>) -> String {
    let payload = AssertUnwindSafe(future)
        .catch_unwind()
        .await
        .expect_err("it should have failed");
    payload
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default()
}

#[rwfw_macros::test(app = app)]
async fn grant_writes_the_framework_table_with_the_tenant_of_the_resource(app: TestApp) {
    app.grant(ANA, &Shelf { id: 1 }, ThingRole::Owner).await;
    app.grant(BEN, &Shelf { id: 2 }, ThingRole::Reader).await;
    app.assert_database_has(
        "rwfw_memberships",
        json!({ "resource_kind": "ah_shelf", "resource_id": "1", "role": "owner",
                "tenant_id": TENANT }),
    )
    .await;
    for action in [ThingAction::View, ThingAction::Edit] {
        assert_filter_matches_in::<Shelf>(&app, TENANT, &[ANA, BEN], action).await;
    }
}

#[rwfw_macros::test(app = app)]
async fn the_filter_with_its_refine_sql_matches_find(app: TestApp) {
    for action in [ThingAction::View, ThingAction::Edit] {
        assert_filter_matches::<Thing>(&app, &[ANA, BEN], action).await;
        assert_filter_matches_in::<Thing>(&app, TENANT, &[ANA, BEN], action).await;
    }
}

#[rwfw_macros::test(app = app)]
async fn a_refine_without_its_refine_sql_fails_and_names_the_row(app: TestApp) {
    // The role decides `view`, and nothing cuts it: it agrees.
    assert_filter_matches::<Leaky>(&app, &[ANA, BEN], ThingAction::View).await;
    let message = failure(assert_filter_matches::<Leaky>(
        &app,
        &[ANA, BEN],
        ThingAction::Edit,
    ))
    .await;
    let line =
        format!("user {ANA}, action edit, ah_leaky 2: the filter lists it and find refuses it");
    assert!(message.contains(&line), "{message}");
    assert!(!message.contains(&BEN.to_string()), "{message}");
}

#[rwfw_macros::test(app = app)]
async fn grant_fails_for_a_type_with_a_table_of_its_own(app: TestApp) {
    let thing = Thing {
        id: 1,
        locked: false,
    };
    let message = failure(app.grant(BEN, &thing, ThingRole::Owner)).await;
    assert!(
        message.contains("does not keep its memberships in rwfw_memberships"),
        "{message}"
    );
}
