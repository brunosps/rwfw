//! R17: the tenant scope. On Postgres (`RWFW_TEST_DATABASE_URL`) the app acts as a runtime role
//! and the policies keep each tenant's rows; on SQLite the resolver and the request's rules run,
//! and the database keeps nothing.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use axum::extract::{FromRequestParts, Path, Request, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::CurrentUser;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use rwfw_core::migration::{
    Migration, MigrationReport, run_module_migrations, run_pending_migrations,
};
use rwfw_core::module::Module;
use rwfw_core::scope::{self, Scope, ScopeResolver, ScopedDb, TenantCheck, UserLookup};
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, assert_tenant_tables_protected};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, TransactionTrait};
use serde_json::{Value, json};
use uuid::Uuid;

/// The runtime role of these tests.
const ROLE: &str = "rwfw_scope_test_runtime";
const A: Uuid = Uuid::from_u128(0xa);
const B: Uuid = Uuid::from_u128(0xb);
/// A member of A.
const ANA: Uuid = Uuid::from_u128(0x1);
/// A member of B.
const BIA: Uuid = Uuid::from_u128(0x2);

const POSTGRES_TABLES: &str = "
CREATE TABLE sc_items (id BIGSERIAL PRIMARY KEY, tenant_id TEXT NOT NULL, label TEXT NOT NULL);
CREATE INDEX sc_items_tenant ON sc_items (tenant_id);
SELECT rwfw_protect('sc_items', 'tenant_id');
CREATE TABLE sc_members (tenant_id TEXT NOT NULL, user_id TEXT NOT NULL,
                         PRIMARY KEY (tenant_id, user_id));
CREATE TABLE sc_notes (id BIGSERIAL PRIMARY KEY, owner_id TEXT NOT NULL, body TEXT NOT NULL);
SELECT rwfw_enable('sc_notes');
CREATE POLICY sc_own ON sc_notes
    USING (owner_id = rwfw_user_id()) WITH CHECK (owner_id = rwfw_user_id());
CREATE TABLE sc_calls (id BIGSERIAL PRIMARY KEY, condominio TEXT NOT NULL);
SELECT rwfw_enable('sc_calls');
CREATE POLICY sc_condominio ON sc_calls
    USING (condominio = rwfw_setting('app.condominio'))
    WITH CHECK (condominio = rwfw_setting('app.condominio'));
CREATE TABLE sc_codes (code TEXT NOT NULL,
                       CONSTRAINT sc_codes_unique UNIQUE (code) DEFERRABLE INITIALLY DEFERRED);
INSERT INTO sc_members VALUES
    ('00000000-0000-0000-0000-00000000000a', '00000000-0000-0000-0000-000000000001'),
    ('00000000-0000-0000-0000-00000000000b', '00000000-0000-0000-0000-000000000002');
";

const SQLITE_TABLES: &str = "
CREATE TABLE sc_items (id INTEGER PRIMARY KEY AUTOINCREMENT, tenant_id TEXT NOT NULL,
                       label TEXT NOT NULL);
CREATE TABLE sc_members (tenant_id TEXT NOT NULL, user_id TEXT NOT NULL,
                         PRIMARY KEY (tenant_id, user_id));
CREATE TABLE sc_notes (id INTEGER PRIMARY KEY AUTOINCREMENT, owner_id TEXT NOT NULL,
                       body TEXT NOT NULL);
CREATE TABLE sc_calls (id INTEGER PRIMARY KEY AUTOINCREMENT, condominio TEXT NOT NULL);
CREATE TABLE sc_codes (code TEXT NOT NULL UNIQUE);
INSERT INTO sc_members VALUES
    ('00000000-0000-0000-0000-00000000000a', '00000000-0000-0000-0000-000000000001'),
    ('00000000-0000-0000-0000-00000000000b', '00000000-0000-0000-0000-000000000002');
";

/// The ScopedDb a handler kept, by the key of its test.
static KEPT: LazyLock<Mutex<HashMap<String, ScopedDb>>> = LazyLock::new(Mutex::default);

struct Scoped;

#[async_trait::async_trait]
impl Module for Scoped {
    fn name(&self) -> &str {
        "scoped"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612100101",
            "create_scoped_tables",
            POSTGRES_TABLES,
            SQLITE_TABLES,
        )]
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/items", get(list))
            .route("/items/{label}", post(insert_for_a))
            .route("/scope", get(show_scope))
            .route("/whoami", get(whoami))
            .route("/codes", post(codes))
            .route("/t/{tenant}/items", get(list))
            .route("/t/{tenant}/scope", get(show_scope))
            .route("/t/{tenant}/items/{label}", post(insert_here))
            .route("/t/{tenant}/items/{label}/as/{other}", post(insert_as))
            .route("/t/{tenant}/fail/{label}", post(fail))
            .route("/t/{tenant}/fail500/{label}", post(fail_500))
            .route("/t/{tenant}/panic/{label}", post(panics))
            .route("/t/{tenant}/conflict/{label}", post(conflict))
            .route("/t/{tenant}/commit-then-fail", post(commit_then_fail))
            .route("/t/{tenant}/savepoint", post(savepoint))
            .route("/t/{tenant}/keep/{key}", get(keep))
            .route("/t/{tenant}/spawn", get(spawn_count))
            .route("/t/{tenant}/mixed", get(mixed))
            .route("/t/{tenant}/checked", get(checked))
            .layer(axum::middleware::from_fn(test_user))
    }
}

/// `x-test-user: <uuid>` signs that user in for the request.
async fn test_user(mut request: Request, next: Next) -> Response {
    let user = request
        .headers()
        .get("x-test-user")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uuid>().ok());
    if let Some(id) = user {
        request.extensions_mut().insert(CurrentUser {
            id,
            name: "Test".into(),
            email: "test@example.test".into(),
            roles: vec![],
            permissions: vec![],
        });
    }
    next.run(request).await
}

async fn insert(db: &impl ConnectionTrait, tenant: &str, label: &str) -> Result<(), AppError> {
    sql!("INSERT INTO sc_items (tenant_id, label) VALUES ({tenant}, {label})")
        .execute(db)
        .await?;
    Ok(())
}

async fn count(db: &impl ConnectionTrait) -> Result<i64, sea_orm::DbErr> {
    sql!("SELECT count(*) AS n FROM sc_items")
        .one(db)
        .await?
        .try_get("", "n")
}

async fn list(db: ScopedDb) -> Result<Json<Vec<String>>, AppError> {
    let rows = sql!("SELECT label FROM sc_items ORDER BY label")
        .all(&db)
        .await?;
    let labels = rows
        .iter()
        .map(|row| row.try_get::<String>("", "label"))
        .collect::<Result<_, _>>()?;
    Ok(Json(labels))
}

async fn insert_for_a(db: ScopedDb, Path(label): Path<String>) -> Result<StatusCode, AppError> {
    insert(&db, &A.to_string(), &label).await?;
    Ok(StatusCode::CREATED)
}

async fn insert_here(
    db: ScopedDb,
    Path((tenant, label)): Path<(String, String)>,
) -> Result<StatusCode, AppError> {
    insert(&db, &tenant, &label).await?;
    Ok(StatusCode::CREATED)
}

async fn insert_as(
    db: ScopedDb,
    Path((_, label, other)): Path<(String, String, String)>,
) -> Result<StatusCode, AppError> {
    insert(&db, &other, &label).await?;
    Ok(StatusCode::CREATED)
}

async fn fail(db: ScopedDb, Path((tenant, label)): Path<(String, String)>) -> Result<(), AppError> {
    insert(&db, &tenant, &label).await?;
    Err(AppError::BadRequest("no".into()))
}

async fn fail_500(
    db: ScopedDb,
    Path((tenant, label)): Path<(String, String)>,
) -> Result<(StatusCode, &'static str), AppError> {
    insert(&db, &tenant, &label).await?;
    Ok((StatusCode::INTERNAL_SERVER_ERROR, "a plain 500"))
}

async fn panics(db: ScopedDb, Path((tenant, label)): Path<(String, String)>) -> StatusCode {
    insert(&db, &tenant, &label).await.unwrap();
    panic!("the handler panicked after its insert");
}

async fn conflict(
    db: ScopedDb,
    Path((tenant, label)): Path<(String, String)>,
) -> Result<(StatusCode, &'static str), AppError> {
    insert(&db, &tenant, &label).await?;
    Ok((StatusCode::CONFLICT, "kept"))
}

async fn commit_then_fail(db: ScopedDb, Path(tenant): Path<String>) -> Result<(), AppError> {
    insert(&db, &tenant, "kept-early").await?;
    db.commit().await?;
    insert(&db, &tenant, "lost-late").await?;
    Err(AppError::BadRequest("late".into()))
}

async fn savepoint(db: ScopedDb, Path(tenant): Path<String>) -> Result<&'static str, AppError> {
    insert(&db, &tenant, "outer").await?;
    let inner = db.begin().await?;
    insert(&inner, &tenant, "inner").await?;
    inner.rollback().await?;
    Ok("the savepoint rolled back")
}

async fn codes(db: ScopedDb) -> Result<&'static str, AppError> {
    sql!("INSERT INTO sc_codes (code) VALUES ('x')")
        .execute(&db)
        .await?;
    sql!("INSERT INTO sc_codes (code) VALUES ('x')")
        .execute(&db)
        .await?;
    Ok("two of the same code, checked at commit")
}

async fn keep(db: ScopedDb, Path((_, key)): Path<(String, String)>) -> &'static str {
    KEPT.lock().unwrap().insert(key, db);
    "kept"
}

async fn spawn_count(db: ScopedDb, State(state): State<AppState>) -> Result<Json<i64>, AppError> {
    let scope = db.scope().clone();
    let counted = tokio::spawn(async move {
        let tx = scope.begin(&state.db).await?;
        let n = count(&tx).await?;
        tx.commit().await?;
        Ok::<i64, sea_orm::DbErr>(n)
    })
    .await
    .expect("the task ran")?;
    Ok(Json(counted))
}

async fn mixed(db: ScopedDb, State(state): State<AppState>) -> Result<&'static str, AppError> {
    count(&db).await?;
    sql!("SELECT 1 AS one").one(&state.db).await?;
    tokio::time::sleep(Duration::from_millis(30)).await;
    count(&db).await?;
    Ok("done")
}

async fn whoami(db: ScopedDb) -> Result<Json<Value>, AppError> {
    let row = sql!("SELECT current_user::text AS cu, session_user::text AS su")
        .one(&db)
        .await?;
    Ok(Json(json!({
        "current": row.try_get::<String>("", "cu")?,
        "session": row.try_get::<String>("", "su")?,
    })))
}

async fn show_scope(scope: Scope) -> Json<Value> {
    Json(json!({
        "tenant": scope.tenant_id(),
        "user": scope.user_id(),
        "condominio": scope.get("app.condominio"),
    }))
}

/// A rule that counts through `auth.db()`, as an `#[input(check)]` would.
struct RuleCount(i64);

impl FromRequestParts<AppState> for RuleCount {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let mut auth = Authorize::new(parts, state);
        let db = auth.db().await?;
        Ok(RuleCount(count(&db).await?))
    }
}

async fn checked(RuleCount(n): RuleCount) -> Json<i64> {
    Json(n)
}

async fn member(check: TenantCheck<Uuid>) -> Result<bool, AppError> {
    let Some(user) = check.user else {
        return Ok(false);
    };
    let (tenant, user) = (check.tenant.to_string(), user.id.to_string());
    Ok(
        sql!("SELECT 1 AS found FROM sc_members WHERE tenant_id = {tenant} AND user_id = {user}")
            .optional(&check.state.db)
            .await?
            .is_some(),
    )
}

async fn tenant_of(lookup: UserLookup) -> Result<Option<String>, AppError> {
    let user = lookup.user.id.to_string();
    let row = sql!("SELECT tenant_id FROM sc_members WHERE user_id = {user}")
        .optional(&lookup.state.db)
        .await?;
    Ok(row
        .map(|row| row.try_get::<String>("", "tenant_id"))
        .transpose()?)
}

/// The app's own resolver: the condominio of a header; `x-use-db` asks for the request's
/// ScopedDb inside the resolver, which fails.
struct Condominio;

impl ScopeResolver for Condominio {
    async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
        if auth.header("x-use-db").is_some() {
            return match auth.db().await {
                Ok(_) => Ok(Scope::new()),
                Err(error) => Err(AppError::BadRequest(error.to_string())),
            };
        }
        Ok(match auth.header("x-condominio") {
            Some(condominio) => Scope::new().set("app.condominio", condominio),
            None => Scope::new(),
        })
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Path,
    Header,
    User,
    Custom,
    Plain,
}

async fn build(kind: Kind, config: AppConfig) -> anyhow::Result<Router> {
    let app = RwfwApp::new(config).module(Box::new(Scoped));
    let app = match kind {
        Kind::Path => app.scope(scope::from_path::<Uuid>("tenant").check(member)),
        Kind::Header => app.scope(scope::from_header::<Uuid>("x-tenant").check(member)),
        Kind::User => app.scope(scope::from_user(tenant_of)),
        Kind::Custom => app.scope(Condominio),
        Kind::Plain => app,
    };
    app.build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Scoped)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn builder() -> TestAppBuilder {
    TestApp::builder().config("database.runtime_role", ROLE)
}

async fn boot_with(kind: Kind, builder: TestAppBuilder) -> TestApp {
    builder
        .boot(
            async move |config| build(kind, config).await,
            run_migrations,
        )
        .await
}

async fn boot(kind: Kind) -> TestApp {
    boot_with(kind, builder()).await
}

async fn path_app() -> TestApp {
    boot(Kind::Path).await
}

fn postgres(app: &TestApp) -> bool {
    app.db().get_database_backend() == DatabaseBackend::Postgres
}

/// A row written as the login, which owns the tables: past the policies.
async fn seed(app: &TestApp, tenant: Uuid, label: &str) {
    insert(app.db(), &tenant.to_string(), label).await.unwrap();
}

/// Every label of `tenant`, read as the login.
async fn labels_of(app: &TestApp, tenant: Uuid) -> Vec<String> {
    let tenant = tenant.to_string();
    sql!("SELECT label FROM sc_items WHERE tenant_id = {tenant} ORDER BY label")
        .all(app.db())
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("", "label").unwrap())
        .collect()
}

/// A pool as the runtime role, as the app's own.
async fn runtime_db(app: &TestApp) -> DatabaseConnection {
    rwfw_core::db::connect_runtime(app.config()).await.unwrap()
}

fn as_user(user: Uuid) -> String {
    user.to_string()
}

#[rwfw_macros::test(app = path_app)]
async fn the_app_acts_as_the_runtime_role(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let who = app
        .get("/scoped/whoami")
        .send()
        .await
        .assert_ok()
        .json_value();
    assert_eq!(who["current"], ROLE);
    assert_ne!(who["session"], ROLE, "the login stays the session's user");

    let role = ROLE;
    let row = sql!(
        "SELECT r.rolsuper AS superuser,
                has_table_privilege({role}, 'sc_items', 'SELECT, INSERT, UPDATE, DELETE') AS rows,
                (SELECT tableowner::text FROM pg_tables WHERE tablename = 'sc_items') AS owner
         FROM pg_roles r WHERE r.rolname = {role}"
    )
    .one(app.db())
    .await
    .unwrap();
    assert!(!row.try_get::<bool>("", "superuser").unwrap());
    assert!(row.try_get::<bool>("", "rows").unwrap());
    assert_ne!(
        row.try_get::<String>("", "owner").unwrap(),
        ROLE,
        "the migrations ran as the login"
    );

    // A table the login makes after the boot is the app's too.
    app.db()
        .execute_unprepared("CREATE TABLE sc_later (id BIGSERIAL PRIMARY KEY, note TEXT)")
        .await
        .unwrap();
    let db = runtime_db(&app).await;
    sql!("INSERT INTO sc_later (note) VALUES ('after the boot')")
        .execute(&db)
        .await
        .unwrap();
}

/// Build the app again on the test's database, with `runtime_role`.
async fn rebuild(app: &TestApp, runtime_role: &str) -> anyhow::Result<Router> {
    let config = app
        .config()
        .clone()
        .with_override("database.runtime_role", runtime_role)?;
    build(Kind::Path, config).await
}

#[rwfw_macros::test(app = path_app)]
async fn the_boot_refuses_what_would_switch_the_policies_off(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let db = app.db();
    let error = |result: anyhow::Result<Router>| result.unwrap_err().to_string();

    // A superuser ignores row-level security.
    let message = error(rebuild(&app, "").await);
    assert!(
        message.contains("a superuser, and superusers ignore row-level security")
            && message.contains("`sc_calls`")
            && message.contains("database.runtime_role"),
        "{message}"
    );

    // Owned by the app's role: the owner passes the policies.
    db.execute_unprepared(&format!("ALTER TABLE sc_items OWNER TO {ROLE}"))
        .await
        .unwrap();
    let message = error(rebuild(&app, ROLE).await);
    assert!(
        message.contains(&format!(
            "table `sc_items` has row-level security, but the app's role `{ROLE}` owns it"
        )),
        "{message}"
    );
    db.execute_unprepared("ALTER TABLE sc_items OWNER TO CURRENT_USER")
        .await
        .unwrap();

    // Policies with row-level security off.
    db.execute_unprepared("ALTER TABLE sc_notes DISABLE ROW LEVEL SECURITY")
        .await
        .unwrap();
    let message = error(rebuild(&app, ROLE).await);
    assert!(
        message.contains("table `sc_notes` has policies, but row-level security is off"),
        "{message}"
    );
    db.execute_unprepared("ALTER TABLE sc_notes ENABLE ROW LEVEL SECURITY")
        .await
        .unwrap();

    // A view that runs as its owner.
    db.execute_unprepared("CREATE VIEW sc_view AS SELECT * FROM sc_items")
        .await
        .unwrap();
    let message = error(rebuild(&app, ROLE).await);
    assert!(
        message.contains("view `sc_view` reads `sc_items`")
            && message.contains("security_invoker = on"),
        "{message}"
    );
    db.execute_unprepared("ALTER VIEW sc_view SET (security_invoker = on)")
        .await
        .unwrap();
    let _ = rebuild(&app, ROLE).await.expect("all fixed");

    // A role with BYPASSRLS.
    let bypass = "rwfw_scope_test_bypass";
    db.execute_unprepared(&format!(
        "DO $$ BEGIN
           IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{bypass}') THEN
             ALTER ROLE {bypass} NOBYPASSRLS;
           END IF;
         END $$"
    ))
    .await
    .unwrap();
    let _ = rebuild(&app, bypass).await.expect("the role is made");
    db.execute_unprepared(&format!("ALTER ROLE {bypass} BYPASSRLS"))
        .await
        .unwrap();
    let message = error(rebuild(&app, bypass).await);
    assert!(
        message.contains(&format!("the app's role `{bypass}` has BYPASSRLS")),
        "{message}"
    );
    db.execute_unprepared(&format!("ALTER ROLE {bypass} NOBYPASSRLS"))
        .await
        .unwrap();

    // A role with the rights of the unscoped role, not only the right to switch to it.
    let unscoped = unscoped_role(&app).await;
    db.execute_unprepared(&format!("GRANT {unscoped} TO {bypass} WITH INHERIT TRUE"))
        .await
        .unwrap();
    let message = error(rebuild(&app, bypass).await);
    db.execute_unprepared(&format!("REVOKE {unscoped} FROM {bypass}"))
        .await
        .unwrap();
    assert!(
        message.contains(&format!(
            "the app's role `{bypass}` has the rights of `{unscoped}`, the role of Scope::unscoped"
        )),
        "{message}"
    );
    let _ = rebuild(&app, bypass)
        .await
        .expect("the switch without the rights");
}

/// `url` with another user and password.
fn as_login(url: &str, user: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap();
    let host = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    format!("{scheme}://{user}:{password}@{host}")
}

#[rwfw_macros::test(app = path_app)]
async fn the_role_messages_say_what_an_admin_runs(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let (login, missing) = ("rwfw_scope_test_login", "rwfw_scope_test_missing");
    let db = app.db();
    db.execute_unprepared(&format!(
        "DO $$ BEGIN
           IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{login}') THEN
             CREATE ROLE {login} LOGIN PASSWORD 'scope' NOCREATEROLE;
           END IF;
           BEGIN DROP ROLE IF EXISTS {missing}; EXCEPTION WHEN others THEN NULL; END;
         END $$"
    ))
    .await
    .unwrap();
    let url = as_login(&app.config().database().unwrap().url, login, "scope");
    let config = app
        .config()
        .clone()
        .with_override("database.url", url)
        .unwrap()
        .with_override("database.runtime_role", missing)
        .unwrap();

    let message = build(Kind::Path, config.clone())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        message.contains(&format!(
            "role `{missing}` does not exist and `{login}` cannot create it; run as a database \
             admin: `CREATE ROLE {missing} NOLOGIN NOINHERIT; GRANT {missing} TO {login};`"
        )),
        "{message}"
    );

    db.execute_unprepared(&format!("CREATE ROLE {missing} NOLOGIN"))
        .await
        .unwrap();
    let message = build(Kind::Path, config).await.unwrap_err().to_string();
    db.execute_unprepared(&format!("DROP ROLE {missing}"))
        .await
        .unwrap();
    assert!(
        message.contains(&format!(
            "`{login}` cannot act as `{missing}`; run as a database admin: `GRANT {missing} TO \
             {login};`"
        )),
        "{message}"
    );

    // rwfw_enable, as a login that cannot make the role of Scope::unscoped.
    let tx = db.begin().await.unwrap();
    tx.execute_unprepared(&format!(
        "CREATE OR REPLACE FUNCTION public.rwfw_unscoped_role() RETURNS name
             LANGUAGE sql IMMUTABLE AS $f$ SELECT 'rwfw_scope_test_nobody'::name $f$;
         SET LOCAL ROLE {login}"
    ))
    .await
    .unwrap();
    let message = tx
        .execute_unprepared("SELECT rwfw_enable('sc_items')")
        .await
        .unwrap_err()
        .to_string();
    tx.rollback().await.unwrap();
    assert!(
        message.contains(&format!(
            "role rwfw_scope_test_nobody does not exist and {login} cannot create it; run as a \
             database admin: CREATE ROLE rwfw_scope_test_nobody NOLOGIN NOINHERIT; GRANT \
             rwfw_scope_test_nobody TO {login} WITH ADMIN OPTION;"
        )),
        "{message}"
    );
}

/// The role of `Scope::unscoped` on the test's server.
async fn unscoped_role(app: &TestApp) -> String {
    sql!("SELECT public.rwfw_unscoped_role()::text AS name")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "name")
        .unwrap()
}

#[rwfw_macros::test]
async fn an_app_without_protected_tables_starts_as_a_superuser() {
    async fn core_only(config: &AppConfig) -> anyhow::Result<MigrationReport> {
        let db = rwfw_core::db::connect(config).await?;
        let report = run_pending_migrations(&db, &[]).await;
        let _ = db.close().await;
        report
    }
    let app = TestApp::builder()
        .config("database.runtime_role", "")
        .boot(async |config| RwfwApp::new(config).build().await, core_only)
        .await;
    app.get("/health").send().await.assert_ok();
}

#[rwfw_macros::test(app = path_app)]
async fn without_a_tenant_a_protected_table_shows_and_takes_nothing(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    seed(&app, A, "a1").await;
    let none: Vec<String> = app.get("/scoped/items").send().await.assert_ok().json();
    assert!(none.is_empty());
    app.post("/scoped/items/x").send().await.assert_not_found();
    assert_eq!(labels_of(&app, A).await, ["a1"]);

    let db = runtime_db(&app).await;
    let tx = Scope::new().begin(&db).await.unwrap();
    assert_eq!(count(&tx).await.unwrap(), 0);
}

#[rwfw_macros::test(app = path_app)]
async fn one_tenant_never_reaches_another(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    seed(&app, A, "a1").await;
    seed(&app, B, "b1").await;
    let a = format!("/scoped/t/{A}");

    let seen: Vec<String> = app
        .get(&format!("{a}/items"))
        .header("x-test-user", &as_user(ANA))
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(seen, ["a1"]);
    app.post(&format!("{a}/items/a2"))
        .header("x-test-user", &as_user(ANA))
        .send()
        .await
        .assert_status(201);
    app.post(&format!("{a}/items/sneaky/as/{B}"))
        .header("x-test-user", &as_user(ANA))
        .send()
        .await
        .assert_not_found();

    let db = runtime_db(&app).await;
    let tx = Scope::new().tenant(A).begin(&db).await.unwrap();
    let changed = sql!("UPDATE sc_items SET label = 'taken' WHERE label = 'b1'")
        .execute(&tx)
        .await
        .unwrap();
    let deleted = sql!("DELETE FROM sc_items WHERE label = 'b1'")
        .execute(&tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!((changed, deleted), (0, 0));
    assert_eq!(labels_of(&app, A).await, ["a1", "a2"]);
    assert_eq!(labels_of(&app, B).await, ["b1"]);
}

#[rwfw_macros::test(app = path_app)]
async fn a_policy_of_the_app_reads_the_user_and_the_app_keys(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let (ana, bia) = (ANA.to_string(), BIA.to_string());
    sql!("INSERT INTO sc_notes (owner_id, body) VALUES ({ana}, 'ana'), ({bia}, 'bia')")
        .execute(app.db())
        .await
        .unwrap();
    sql!("INSERT INTO sc_calls (condominio) VALUES ('c1'), ('c2')")
        .execute(app.db())
        .await
        .unwrap();
    let db = runtime_db(&app).await;

    let tx = Scope::new().user(ANA).begin(&db).await.unwrap();
    let notes = sql!("SELECT body FROM sc_notes").all(&tx).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].try_get::<String>("", "body").unwrap(), "ana");
    drop(tx);

    let tx = Scope::new()
        .set("app.condominio", "c1")
        .begin(&db)
        .await
        .unwrap();
    let calls = sql!("SELECT condominio FROM sc_calls")
        .all(&tx)
        .await
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].try_get::<String>("", "condominio").unwrap(), "c1");
    let refused = sql!("INSERT INTO sc_calls (condominio) VALUES ('c2')")
        .execute(&tx)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("row-level security"), "{refused}");
}

#[rwfw_macros::test(app = path_app)]
async fn unscoped_sees_every_row(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    seed(&app, A, "a1").await;
    seed(&app, B, "b1").await;
    let db = runtime_db(&app).await;
    let tx = Scope::unscoped("test: every tenant")
        .begin(&db)
        .await
        .unwrap();
    assert_eq!(count(&tx).await.unwrap(), 2);
    let who = sql!("SELECT current_user::text AS name")
        .one(&tx)
        .await
        .unwrap()
        .try_get::<String>("", "name")
        .unwrap();
    assert_eq!(who, unscoped_role(&app).await);
    insert(&tx, "any tenant", "written unscoped").await.unwrap();
    tx.commit().await.unwrap();

    // The next transaction on the connection is the app's role again.
    let tx = Scope::new().tenant(B).begin(&db).await.unwrap();
    assert_eq!(count(&tx).await.unwrap(), 1);
    drop(tx);
    let tx = Scope::new().begin(&db).await.unwrap();
    assert_eq!(count(&tx).await.unwrap(), 0);
}

#[rwfw_macros::test(app = path_app)]
async fn from_path_lets_a_member_in_and_keeps_the_others_out(app: TestApp) {
    let scope = |user: Option<Uuid>, path: String| {
        let mut request = app.get(&path);
        if let Some(user) = user {
            request = request.header("x-test-user", &as_user(user));
        }
        request.send()
    };
    let ana = scope(Some(ANA), format!("/scoped/t/{A}/scope"))
        .await
        .assert_ok()
        .json_value();
    assert_eq!(ana["tenant"], A.to_string());
    assert_eq!(ana["user"], ANA.to_string());
    scope(Some(BIA), format!("/scoped/t/{A}/scope"))
        .await
        .assert_not_found();
    scope(None, format!("/scoped/t/{A}/scope"))
        .await
        .assert_not_found();
    scope(Some(ANA), "/scoped/t/abc/scope".into())
        .await
        .assert_not_found();

    // A route without the parameter: the user, no tenant.
    let plain = scope(Some(ANA), "/scoped/scope".into())
        .await
        .assert_ok()
        .json_value();
    assert_eq!(plain["tenant"], Value::Null);
    assert_eq!(plain["user"], ANA.to_string());
}

#[rwfw_macros::test]
async fn from_header_checks_the_tenant_a_header_names() {
    let app = boot(Kind::Header).await;
    let get = |header: Option<&str>, user: Uuid| {
        let mut request = app
            .get("/scoped/scope")
            .header("x-test-user", &as_user(user));
        if let Some(tenant) = header {
            request = request.header("x-tenant", tenant);
        }
        request.send()
    };
    let none = get(None, ANA).await.assert_ok().json_value();
    assert_eq!(none["tenant"], Value::Null);
    get(Some("abc"), ANA).await.assert_status(400);
    let a = A.to_string();
    let ana = get(Some(&a), ANA).await.assert_ok().json_value();
    assert_eq!(ana["tenant"], a);
    get(Some(&a), BIA).await.assert_not_found();
}

#[rwfw_macros::test]
async fn from_user_finds_the_tenant_of_the_user() {
    let app = boot(Kind::User).await;
    let ana = app
        .get("/scoped/scope")
        .header("x-test-user", &as_user(ANA))
        .send()
        .await
        .assert_ok()
        .json_value();
    assert_eq!(ana["tenant"], A.to_string());
    let nobody = app
        .get("/scoped/scope")
        .send()
        .await
        .assert_ok()
        .json_value();
    assert_eq!(
        nobody,
        json!({ "tenant": null, "user": null, "condominio": null })
    );
}

#[rwfw_macros::test]
async fn a_resolver_of_the_app_sets_its_keys_and_cannot_use_the_scoped_db() {
    let app = boot(Kind::Custom).await;
    let scope = app
        .get("/scoped/scope")
        .header("x-condominio", "c1")
        .send()
        .await
        .assert_ok()
        .json_value();
    assert_eq!(scope["condominio"], "c1");
    app.get("/scoped/scope")
        .header("x-use-db", "1")
        .send()
        .await
        .assert_status(400)
        .assert_see("a scope resolver cannot use the request's ScopedDb");
}

#[rwfw_macros::test]
async fn without_a_resolver_the_scope_is_the_user() {
    let app = boot(Kind::Plain).await;
    let scope = app
        .get(&format!("/scoped/t/{A}/scope"))
        .header("x-test-user", &as_user(BIA))
        .send()
        .await
        .assert_ok()
        .json_value();
    assert_eq!(scope["tenant"], Value::Null);
    assert_eq!(scope["user"], BIA.to_string());
}

#[rwfw_macros::test(app = path_app)]
async fn the_request_commits_unless_the_handler_fails(app: TestApp) {
    let a = format!("/scoped/t/{A}");
    let post = |path: String| app.post(&path).header("x-test-user", &as_user(ANA)).send();
    post(format!("{a}/items/created")).await.assert_status(201);
    post(format!("{a}/conflict/kept-409"))
        .await
        .assert_status(409);
    post(format!("{a}/fail/lost-400")).await.assert_status(400);
    post(format!("{a}/fail500/lost-500"))
        .await
        .assert_status(500);
    post(format!("{a}/commit-then-fail"))
        .await
        .assert_status(400);
    post(format!("{a}/savepoint")).await.assert_ok();

    let kept = labels_of(&app, A).await;
    if postgres(&app) {
        assert_eq!(kept, ["created", "kept-409", "kept-early", "outer"]);
    } else {
        // SQLite: no transaction per request, each statement committed on its own; the
        // savepoint of Postgres is a transaction of its own there.
        assert_eq!(
            kept,
            [
                "created",
                "kept-409",
                "kept-early",
                "lost-400",
                "lost-500",
                "lost-late",
                "outer"
            ]
        );
    }
}

#[rwfw_macros::test(app = path_app)]
async fn a_handler_that_panics_rolls_back(app: TestApp) {
    let request = app
        .post(&format!("/scoped/t/{A}/panic/lost-panic"))
        .header("x-test-user", &as_user(ANA));
    let panicked = tokio::spawn(async move { request.send().await }).await;
    assert!(panicked.unwrap_err().is_panic());
    if postgres(&app) {
        assert!(labels_of(&app, A).await.is_empty());
    }
}

#[rwfw_macros::test(app = path_app)]
async fn a_commit_that_fails_answers_500(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    app.post("/scoped/codes").send().await.assert_status(500);
    let codes = sql!("SELECT count(*) AS n FROM sc_codes")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(codes, 0);
}

#[rwfw_macros::test(app = path_app)]
async fn the_scoped_db_refuses_work_after_the_request(app: TestApp) {
    seed(&app, A, "a1").await;
    seed(&app, B, "b1").await;
    let key = format!("ended-{}", Uuid::new_v4());
    app.get(&format!("/scoped/t/{A}/keep/{key}"))
        .header("x-test-user", &as_user(ANA))
        .send()
        .await
        .assert_ok();
    let kept = KEPT
        .lock()
        .unwrap()
        .remove(&key)
        .expect("the handler kept it");
    let error = count(&kept).await.unwrap_err().to_string();
    assert!(
        error.contains("this ScopedDb ended with its request or job"),
        "{error}"
    );

    // The scope goes on in a task of its own.
    let counted: i64 = app
        .get(&format!("/scoped/t/{A}/spawn"))
        .header("x-test-user", &as_user(ANA))
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(counted, if postgres(&app) { 1 } else { 2 });
}

#[rwfw_macros::test]
async fn no_tenant_is_left_on_a_pooled_connection() {
    let app = boot_with(
        Kind::Path,
        builder()
            .config("database.max_connections", 1)
            .config("database.scope_connections", 1),
    )
    .await;
    if !postgres(&app) {
        return;
    }
    seed(&app, A, "a1").await;
    seed(&app, B, "b1").await;
    for _ in 0..2 {
        let ana: Vec<String> = app
            .get(&format!("/scoped/t/{A}/items"))
            .header("x-test-user", &as_user(ANA))
            .send()
            .await
            .assert_ok()
            .json();
        assert_eq!(ana, ["a1"]);
        let nobody: Vec<String> = app.get("/scoped/items").send().await.assert_ok().json();
        assert!(nobody.is_empty(), "{nobody:?}");
    }
}

#[rwfw_macros::test]
async fn a_handler_that_mixes_scoped_db_and_state_db_does_not_wait_on_itself() {
    let app = boot_with(
        Kind::Path,
        builder()
            .config("database.max_connections", 1)
            .config("database.scope_connections", 1),
    )
    .await;
    let path = format!("/scoped/t/{A}/mixed");
    let send = || app.get(&path).header("x-test-user", &as_user(ANA)).send();
    let all = async { tokio::join!(send(), send(), send(), send()) };
    let (a, b, c, d) = tokio::time::timeout(Duration::from_secs(30), all)
        .await
        .expect("the requests finished");
    for response in [a, b, c, d] {
        response.assert_ok();
    }
}

#[rwfw_macros::test(app = path_app)]
async fn a_rule_sees_the_rows_of_the_tenant(app: TestApp) {
    seed(&app, A, "a1").await;
    seed(&app, B, "b1").await;
    let counted: i64 = app
        .get(&format!("/scoped/t/{A}/checked"))
        .header("x-test-user", &as_user(ANA))
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(counted, if postgres(&app) { 1 } else { 2 });
}

#[rwfw_macros::test(app = path_app)]
async fn a_migration_run_by_an_owner_without_superuser_sees_every_tenant(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let owner = "rwfw_scope_test_owner";
    app.db()
        .execute_unprepared(&format!(
            "DO $$ BEGIN
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{owner}') THEN
                 CREATE ROLE {owner} NOLOGIN;
               END IF;
             END $$;
             CREATE TABLE sc_backfill (tenant_id TEXT NOT NULL, label TEXT NOT NULL);
             SELECT rwfw_protect('sc_backfill', 'tenant_id');
             INSERT INTO sc_backfill VALUES ('a', 'one'), ('b', 'two');
             ALTER TABLE sc_backfill OWNER TO {owner};
             GRANT USAGE, CREATE ON SCHEMA public TO {owner};
             GRANT ALL ON ALL TABLES IN SCHEMA public TO {owner};
             GRANT ALL ON ALL SEQUENCES IN SCHEMA public TO {owner};"
        ))
        .await
        .unwrap();
    let config = app
        .config()
        .clone()
        .with_override("database.runtime_role", owner)
        .unwrap();
    let as_owner = rwfw_core::db::connect_runtime(&config).await.unwrap();
    let backfill = vec![Migration::new(
        "202612100199",
        "backfill",
        "UPDATE sc_backfill SET label = label || '!'",
    )];
    run_module_migrations(&as_owner, "backfill", backfill)
        .await
        .unwrap();
    let marked = sql!("SELECT count(*) AS n FROM sc_backfill WHERE label LIKE '%!'")
        .one(app.db())
        .await
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(marked, 2, "the backfill saw every tenant");
}

/// The panic of the guard, or `None` when it passed.
async fn guard(
    db: &DatabaseConnection,
    exceptions: &'static [(&'static str, &'static str)],
) -> Option<String> {
    let db = db.clone();
    let result = tokio::spawn(async move {
        assert_tenant_tables_protected(&db, &["tenant_id"], exceptions).await;
    })
    .await;
    result.err().map(|error| {
        let panic = error.into_panic();
        panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default()
    })
}

#[rwfw_macros::test(app = path_app)]
async fn the_guard_finds_the_tenant_tables_without_protection(app: TestApp) {
    let members: &'static [(&str, &str)] = &[(
        "sc_members",
        "the resolver reads it before a tenant is known",
    )];
    if !postgres(&app) {
        assert_eq!(
            guard(app.db(), &[]).await,
            None,
            "nothing to check on SQLite"
        );
        return;
    }
    let db = app.db();
    let found = guard(db, &[]).await.expect("sc_members is not protected");
    assert!(
        found.contains("table `sc_members` has column `tenant_id` but no row-level security"),
        "{found}"
    );
    assert_eq!(guard(db, members).await, None);

    db.execute_unprepared("CREATE TABLE sc_loose (tenant_id TEXT NOT NULL)")
        .await
        .unwrap();
    for (step, expected) in [
        (
            "SELECT 1",
            "`sc_loose` has column `tenant_id` but no row-level security",
        ),
        (
            "ALTER TABLE sc_loose ENABLE ROW LEVEL SECURITY",
            "`sc_loose` has column `tenant_id` but no policy",
        ),
    ] {
        db.execute_unprepared(step).await.unwrap();
        let found = guard(db, members).await.expect(expected);
        assert!(found.contains(expected), "{found}");
    }
    db.execute_unprepared(
        "SELECT rwfw_protect('sc_loose', 'tenant_id');
         CREATE MATERIALIZED VIEW sc_totals AS SELECT tenant_id, count(*) FROM sc_items GROUP BY 1",
    )
    .await
    .unwrap();
    let found = guard(db, members).await.expect("the materialized view");
    assert!(
        found.contains("materialized view `sc_totals` reads `sc_items`"),
        "{found}"
    );
    let reasons: &'static [(&str, &str)] = &[
        ("sc_members", "read before a tenant is known"),
        ("sc_totals", "an admin report"),
    ];
    assert_eq!(guard(db, reasons).await, None);
    let found = guard(db, &[("sc_members", " ")]).await.unwrap();
    assert!(
        found.contains("the exception `sc_members` needs a reason"),
        "{found}"
    );
}

#[rwfw_macros::test(app = path_app)]
async fn rwfw_protect_takes_each_kind_of_tenant_column(app: TestApp) {
    if !postgres(&app) {
        return;
    }
    let db = app.db();
    let runtime = runtime_db(&app).await;
    let a = A.to_string();
    let kinds: [(&'static str, &'static str, &str, &str); 4] = [
        (
            "sc_k_uuid",
            "uuid",
            &a,
            "00000000-0000-0000-0000-00000000000b",
        ),
        ("sc_k_text", "text", "t-1", "t-2"),
        ("sc_k_varchar", "varchar(20)", "t-1", "t-2"),
        ("sc_k_bigint", "bigint", "42", "43"),
    ];
    for (table, kind, mine, theirs) in kinds {
        sql!("CREATE TABLE {table:raw} (k {kind:raw} NOT NULL, filler TEXT)")
            .execute(db)
            .await
            .unwrap();
        sql!("CREATE INDEX ON {table:raw} (k)")
            .execute(db)
            .await
            .unwrap();
        for _ in 0..2 {
            sql!("SELECT rwfw_protect({table}, 'k')")
                .execute(db)
                .await
                .unwrap();
        }
        sql!(
            "INSERT INTO {table:raw} (k, filler)
             SELECT {theirs}::{kind:raw}, 'x' FROM generate_series(1, 200)"
        )
        .execute(db)
        .await
        .unwrap();
        sql!("INSERT INTO {table:raw} (k) VALUES ({mine}::{kind:raw})")
            .execute(db)
            .await
            .unwrap();
        sql!("GRANT SELECT ON {table:raw} TO {ROLE:raw}")
            .execute(db)
            .await
            .unwrap();
        sql!("ANALYZE {table:raw}").execute(db).await.unwrap();

        let tx = Scope::new().tenant(mine).begin(&runtime).await.unwrap();
        let n = sql!("SELECT count(*) AS n FROM {table:raw}")
            .one(&tx)
            .await
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap();
        assert_eq!(n, 1, "{table}");
        sql!("SET LOCAL enable_seqscan = off")
            .execute(&tx)
            .await
            .unwrap();
        let plan = sql!("EXPLAIN SELECT * FROM {table:raw}")
            .all(&tx)
            .await
            .unwrap()
            .iter()
            .map(|row| row.try_get_by_index::<String>(0).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(plan.contains("Index"), "{table}: {plan}");
        drop(tx);

        sql!("SELECT rwfw_unprotect({table})")
            .execute(db)
            .await
            .unwrap();
        let left = sql!(
            "SELECT c.relrowsecurity AS on_, (SELECT count(*) FROM pg_policy p WHERE p.polrelid = c.oid) AS policies
             FROM pg_class c WHERE c.oid = {table}::regclass"
        )
        .one(db)
        .await
        .unwrap();
        assert!(!left.try_get::<bool>("", "on_").unwrap(), "{table}");
        assert_eq!(left.try_get::<i64>("", "policies").unwrap(), 0, "{table}");
    }
    let missing = sql!("SELECT rwfw_protect('sc_items', 'nope')")
        .execute(db)
        .await
        .unwrap_err()
        .to_string();
    assert!(missing.contains("has no column nope"), "{missing}");
}
