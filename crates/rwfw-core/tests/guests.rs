//! R34, part 2: the guest, whoever has no account and holds a grant on one resource. SQLite by
//! default; Postgres (with row-level security on the folders) with `RWFW_TEST_DATABASE_URL`.
//!
//! The model: a trip (roles in a table), a booking (a root that inherits the trip's organizer), its
//! documents (a child), and an organization with folders for the tenant.

use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{Path, Request};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::auth::{CurrentUser, token_hash};
use rwfw_core::authz::guests::{cookie_name, store};
use rwfw_core::authz::testing::{assert_filter_matches_guest, assert_filter_matches_in};
use rwfw_core::authz::{
    self, Authz, Denied, Grant, Guests, Load, Memberships, Named, Parent, Policy, Resource, Who,
};
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use rwfw_core::migration::{Migration, MigrationReport, run_pending_migrations};
use rwfw_core::module::Module;
use rwfw_core::scope::{self, Scope, ScopeResolver, ScopedDb};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::{TestApp, TestAppBuilder, TestResponse};
use rwfw_macros::input;
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use validator::Validate;

/// The runtime role of the Postgres run, which the policies keep to their tenant.
const ROLE: &str = "rwfw_guests_test_runtime";

const ANA: Uuid = Uuid::from_u128(0xa1); // viewer of the booking 1, manager of the booking 2
const BO: Uuid = Uuid::from_u128(0xa2); // an account behind a grant
const CAL: Uuid = Uuid::from_u128(0xa3); // no role anywhere

const PRIVATE: &str = "private, no-store";

// --- the trip ------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
enum TripRole {
    Organizer,
    Assistant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
enum TripAction {
    View,
    Manage,
}

struct Trip {
    id: i64,
}

impl Resource for Trip {
    const KIND: &'static str = "gs_trip";
    const TABLE: &'static str = "gs_trips";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
}

impl Policy for Trip {
    type Root = Self;
    type Role = TripRole;
    type Action = TripAction;
    const VIEW: TripAction = TripAction::View;

    fn allows(role: TripRole, action: TripAction) -> bool {
        action == TripAction::View || role == TripRole::Organizer
    }
}

impl Load for Trip {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Trip>, AppError> {
        let row = sql!("SELECT id FROM gs_trips WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|_| Trip { id }))
    }
}

// --- the booking -----------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
enum BookingRole {
    Manager,
    Traveler,
    Viewer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
enum BookingAction {
    View,
    Fill,
    Approve,
    Cancel,
}

struct Booking {
    id: i64,
    locked: bool,
    created_by: Option<Uuid>,
}

impl Resource for Booking {
    const KIND: &'static str = "gs_booking";
    const TABLE: &'static str = "gs_bookings";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
}

impl Policy for Booking {
    type Root = Self;
    type Role = BookingRole;
    type Action = BookingAction;
    const VIEW: BookingAction = BookingAction::View;

    fn allows(role: BookingRole, action: BookingAction) -> bool {
        match action {
            BookingAction::View => true,
            BookingAction::Fill | BookingAction::Approve => role != BookingRole::Viewer,
            BookingAction::Cancel => role == BookingRole::Manager,
        }
    }

    fn refine(&self, who: &Who<BookingRole>, action: BookingAction) -> Result<(), Denied> {
        match action {
            BookingAction::Fill | BookingAction::Cancel if self.locked => {
                Err(Denied::conflict("booking_locked", "It is locked."))
            }
            BookingAction::Approve
                if self.created_by.is_some() && self.created_by == who.user_id() =>
            {
                Err(Denied::forbidden("own_booking", "You made it."))
            }
            _ => Ok(()),
        }
    }

    fn refine_sql(
        who: &Who<BookingRole>,
        action: BookingAction,
        alias: &'static str,
    ) -> Option<Sql> {
        match action {
            BookingAction::Fill | BookingAction::Cancel => Some(sql!("NOT {alias:raw}.locked")),
            BookingAction::Approve => who.user_id().map(|user| {
                sql!("{alias:raw}.created_by IS NULL OR {alias:raw}.created_by <> {user}")
            }),
            BookingAction::View => None,
        }
    }
}

impl Load for Booking {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Booking>, AppError> {
        let row = sql!("SELECT locked, created_by FROM gs_bookings WHERE id = {id}")
            .optional(db)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(Booking {
            id,
            locked: rwfw_core::sql::get_bool(&row, "locked")?,
            created_by: row.try_get("", "created_by")?,
        }))
    }
}

// --- the document, a child of the booking -----------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
enum DocumentAction {
    View,
    Edit,
}

struct Document {
    id: i64,
}

impl Resource for Document {
    const KIND: &'static str = "gs_document";
    const TABLE: &'static str = "gs_documents";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
}

impl Policy for Document {
    type Root = Booking;
    type Role = BookingRole;
    type Action = DocumentAction;
    const VIEW: DocumentAction = DocumentAction::View;
    const PARENT: Option<Parent> = Some(Parent::of::<Booking>("booking_id"));

    fn allows(role: BookingRole, action: DocumentAction) -> bool {
        action == DocumentAction::View || role != BookingRole::Viewer
    }
}

impl Load for Document {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Document>, AppError> {
        let row = sql!("SELECT id FROM gs_documents WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|_| Document { id }))
    }
}

// --- the organization and its folders, for the tenant ----------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
enum FolderRole {
    Editor,
    Reader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
enum FolderAction {
    View,
    Edit,
}

fn folder_allows(role: FolderRole, action: FolderAction) -> bool {
    action == FolderAction::View || role == FolderRole::Editor
}

struct Org {
    id: i64,
}

impl Resource for Org {
    const KIND: &'static str = "gs_org";
    const TABLE: &'static str = "gs_orgs";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
    fn tenant(&self) -> Option<String> {
        Some(self.id.to_string())
    }
}

impl Policy for Org {
    type Root = Self;
    type Role = FolderRole;
    type Action = FolderAction;
    const VIEW: FolderAction = FolderAction::View;

    fn allows(role: FolderRole, action: FolderAction) -> bool {
        folder_allows(role, action)
    }
}

impl Load for Org {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Org>, AppError> {
        let row = sql!("SELECT id FROM gs_orgs WHERE id = {id}")
            .optional(db)
            .await?;
        Ok(row.map(|_| Org { id }))
    }
}

struct Folder {
    id: i64,
    tenant: String,
}

impl Resource for Folder {
    const KIND: &'static str = "gs_folder";
    const TABLE: &'static str = "gs_folders";
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
    fn tenant(&self) -> Option<String> {
        Some(self.tenant.clone())
    }
}

impl Policy for Folder {
    type Root = Self;
    type Role = FolderRole;
    type Action = FolderAction;
    const VIEW: FolderAction = FolderAction::View;

    fn allows(role: FolderRole, action: FolderAction) -> bool {
        folder_allows(role, action)
    }
}

impl Load for Folder {
    async fn load(db: &impl ConnectionTrait, id: i64) -> Result<Option<Folder>, AppError> {
        let row = sql!("SELECT tenant_id FROM gs_folders WHERE id = {id}")
            .optional(db)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(Folder {
            id,
            tenant: row.try_get("", "tenant_id")?,
        }))
    }
}

// --- the schema --------------------------------------------------------------------------------------

// `auth_users` is mod-auth's: here only what the core reads of the account behind a grant.
const POSTGRES: &str = "
CREATE TABLE auth_users (id UUID PRIMARY KEY, email TEXT NOT NULL,
    email_verified_at TIMESTAMPTZ, second_factor_at TIMESTAMPTZ, blocked_at TIMESTAMPTZ, blocked_by TEXT, blocked_reason TEXT);
CREATE TABLE gs_trips (id BIGINT PRIMARY KEY);
CREATE TABLE gs_trip_roles (trip_id BIGINT NOT NULL, user_id UUID NOT NULL, role TEXT NOT NULL);
CREATE INDEX gs_trip_roles_user ON gs_trip_roles (user_id);
CREATE INDEX gs_trip_roles_trip ON gs_trip_roles (trip_id);
CREATE TABLE gs_bookings (id BIGINT PRIMARY KEY, trip_id BIGINT NOT NULL,
    locked BOOLEAN NOT NULL DEFAULT FALSE, created_by UUID);
CREATE TABLE gs_booking_roles (booking_id BIGINT NOT NULL, user_id UUID NOT NULL,
    role TEXT NOT NULL);
CREATE INDEX gs_booking_roles_user ON gs_booking_roles (user_id);
CREATE INDEX gs_booking_roles_booking ON gs_booking_roles (booking_id);
CREATE TABLE gs_documents (id BIGINT PRIMARY KEY, booking_id BIGINT NOT NULL);
CREATE TABLE gs_orgs (id BIGINT PRIMARY KEY);
CREATE TABLE gs_folders (id BIGINT PRIMARY KEY, tenant_id TEXT NOT NULL);
SELECT rwfw_protect('gs_folders', 'tenant_id');
";

const SQLITE: &str = "
CREATE TABLE auth_users (id BLOB PRIMARY KEY, email TEXT NOT NULL, email_verified_at TEXT,
    second_factor_at TEXT, blocked_at TEXT, blocked_by TEXT, blocked_reason TEXT);
CREATE TABLE gs_trips (id INTEGER PRIMARY KEY);
CREATE TABLE gs_trip_roles (trip_id INTEGER NOT NULL, user_id BLOB NOT NULL, role TEXT NOT NULL);
CREATE TABLE gs_bookings (id INTEGER PRIMARY KEY, trip_id INTEGER NOT NULL,
    locked INTEGER NOT NULL DEFAULT 0, created_by BLOB);
CREATE TABLE gs_booking_roles (booking_id INTEGER NOT NULL, user_id BLOB NOT NULL,
    role TEXT NOT NULL);
CREATE TABLE gs_documents (id INTEGER PRIMARY KEY, booking_id INTEGER NOT NULL);
CREATE TABLE gs_orgs (id INTEGER PRIMARY KEY);
CREATE TABLE gs_folders (id INTEGER PRIMARY KEY, tenant_id TEXT NOT NULL);
";

// --- the handlers ------------------------------------------------------------------------------------

fn not_found() -> AppError {
    AppError::NotFound("Not found".into())
}

fn action_of<A: Named>(name: &str) -> Result<A, AppError> {
    A::from_name(name).ok_or_else(|| AppError::BadRequest(format!("no action {name}")))
}

async fn show_trip(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<Json<i64>, AppError> {
    authz.find::<Trip>(&db, id, TripAction::View).await?;
    Ok(Json(id))
}

async fn show_booking(
    authz: Authz,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<Json<i64>, AppError> {
    authz.find::<Booking>(&db, id, BookingAction::View).await?;
    Ok(Json(id))
}

async fn document(
    authz: Authz,
    db: ScopedDb,
    Path((id, action)): Path<(i64, String)>,
) -> Result<Json<i64>, AppError> {
    authz.find::<Document>(&db, id, action_of(&action)?).await?;
    Ok(Json(id))
}

async fn ids_of<P: Policy>(
    authz: &Authz,
    db: &ScopedDb,
    action: &str,
) -> Result<Json<Vec<i64>>, AppError> {
    let condition = authz.filter::<P>("t", action_of(action)?);
    let table = Sql::ident(P::TABLE);
    let mut ids = Vec::new();
    for row in sql!("SELECT t.id AS id FROM {table} AS t WHERE {condition} ORDER BY t.id")
        .all(db)
        .await?
    {
        ids.push(row.try_get::<i64>("", "id")?);
    }
    Ok(Json(ids))
}

async fn bookings(
    authz: Authz,
    db: ScopedDb,
    Path(action): Path<String>,
) -> Result<Json<Vec<i64>>, AppError> {
    ids_of::<Booking>(&authz, &db, &action).await
}

async fn documents(
    authz: Authz,
    db: ScopedDb,
    Path(action): Path<String>,
) -> Result<Json<Vec<i64>>, AppError> {
    ids_of::<Document>(&authz, &db, &action).await
}

async fn folder(
    authz: Authz,
    db: ScopedDb,
    Path((_, id)): Path<(i64, i64)>,
) -> Result<Json<i64>, AppError> {
    authz.find::<Folder>(&db, id, FolderAction::View).await?;
    Ok(Json(id))
}

async fn folders(
    authz: Authz,
    db: ScopedDb,
    Path(_): Path<i64>,
) -> Result<Json<Vec<i64>>, AppError> {
    ids_of::<Folder>(&authz, &db, "view").await
}

/// Who answered `action` on a booking.
async fn actor(
    authz: Authz,
    db: ScopedDb,
    Path((id, action)): Path<(i64, String)>,
) -> Result<Json<Value>, AppError> {
    let booking = Booking::load(&db, id).await?.ok_or_else(not_found)?;
    let actor = authz.actor(&db, &booking, action_of(&action)?).await?;
    Ok(Json(
        json!({ "user": actor.user_id(), "grant": actor.grant_id() }),
    ))
}

/// Revoke the grant that answers, then ask again with and without `fresh()`.
async fn fresh(authz: Authz, db: ScopedDb, Path(id): Path<i64>) -> Result<Json<Value>, AppError> {
    let booking = Booking::load(&db, id).await?.ok_or_else(not_found)?;
    let actor = authz.actor(&db, &booking, BookingAction::View).await?;
    let grant = actor.grant_id().ok_or_else(not_found)?;
    store::revoke(&db, &[grant]).await?;
    let cached = authz.can(&db, &booking, BookingAction::View).await;
    let read_again = authz.fresh().can(&db, &booking, BookingAction::View).await;
    Ok(Json(json!([cached, read_again])))
}

#[input(authorize = can_on(BookingAction::Fill, Booking, "id"))]
#[derive(Debug, Deserialize, Validate)]
struct Fill {
    #[allow(dead_code)]
    note: String,
}

#[input(authorize = anyone)]
#[derive(Debug, Deserialize, Validate)]
struct Anyone {
    #[allow(dead_code)]
    note: String,
}

async fn fill(_input: Fill) -> &'static str {
    "filled"
}

async fn anyone(_db: ScopedDb, _input: Anyone) -> &'static str {
    "anyone"
}

async fn nothing() -> &'static str {
    "nothing"
}

async fn skips(authz: Authz) -> &'static str {
    authz.skip("a public page");
    "skipped"
}

// --- the app -------------------------------------------------------------------------------------------

/// `x-test-user: <uuid>` signs the user in.
async fn test_user(mut request: Request, next: Next) -> Response {
    let user = request
        .headers()
        .get("x-test-user")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uuid>().ok());
    if let Some(user) = user {
        let current = CurrentUser::new(user, "Test", "test@example.test");
        request.extensions_mut().insert(current);
    }
    next.run(request).await
}

/// The reads there are with `.guests()` and, under `/plain`, without.
fn reads() -> Router<AppState> {
    Router::new()
        .route("/trips/{id}", get(show_trip))
        .route("/bookings/{id}", get(show_booking))
        .route("/documents/{id}/{action}", get(document))
        .route("/list/bookings/{action}", get(bookings))
        .route("/list/documents/{action}", get(documents))
        .route("/act/{id}/{action}", get(actor))
        .route("/org/{org}/folders", get(folders))
        .route("/org/{org}/folders/{id}", get(folder))
}

struct Gs;

#[async_trait::async_trait]
impl Module for Gs {
    fn name(&self) -> &str {
        "gs"
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612250301",
            "create_gs_tables",
            POSTGRES,
            SQLITE,
        )]
    }

    fn routes(&self) -> Router<AppState> {
        let marked = reads()
            .route("/bookings/{id}/fill", post(fill))
            .route("/fresh/{id}", post(fresh))
            .route("/nothing", get(nothing))
            .route("/skips", get(skips))
            .route("/anyone", post(anyone))
            .route("/org/{org}/anyone", post(anyone))
            .guests();
        marked
            .nest("/plain", reads())
            .layer(axum::middleware::from_fn(test_user))
    }
}

fn declared(app: RwfwApp) -> RwfwApp {
    app.resource::<Trip>(
        Memberships::table("gs_trip_roles")
            .resource("trip_id")
            .user("user_id")
            .role("role"),
    )
    .resource::<Booking>(
        Memberships::table("gs_booking_roles")
            .resource("booking_id")
            .user("user_id")
            .role("role")
            .inherit::<Trip, _>("trip_id", |role| {
                matches!(role, TripRole::Organizer).then_some(BookingRole::Manager)
            }),
    )
    .resource::<Document>(Memberships::root())
    .resource::<Org>(Memberships::framework())
    .resource::<Folder>(Memberships::framework())
}

async fn build(config: AppConfig) -> anyhow::Result<Router> {
    declared(RwfwApp::new(config).module(Box::new(Gs)))
        .build()
        .await
}

/// The same app with a tenant from the path.
async fn build_tenant(config: AppConfig) -> anyhow::Result<Router> {
    declared(RwfwApp::new(config).module(Box::new(Gs)))
        .scope(scope::from_path::<i64>("org").member::<Org>())
        .build()
        .await
}

/// `member`, whose first answer fails while [`FAILS`] says so: a pool with no connection left.
struct FailsOnce<R>(R);

static FAILS: AtomicBool = AtomicBool::new(false);

impl<R: ScopeResolver> ScopeResolver for FailsOnce<R> {
    async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
        if FAILS.swap(false, Ordering::SeqCst) {
            return Err(AppError::Internal(anyhow::anyhow!("no connection")));
        }
        self.0.resolve(auth).await
    }
}

async fn build_failing(config: AppConfig) -> anyhow::Result<Router> {
    declared(RwfwApp::new(config).module(Box::new(Gs)))
        .scope(FailsOnce(scope::from_path::<i64>("org").member::<Org>()))
        .build()
        .await
}

/// A resolver of the app that says only the tenant.
struct OnlyTenant;

impl ScopeResolver for OnlyTenant {
    async fn resolve(&self, _: &mut Authorize<'_>) -> Result<Scope, AppError> {
        Ok(Scope::new().tenant(1))
    }
}

async fn build_only_tenant(config: AppConfig) -> anyhow::Result<Router> {
    declared(RwfwApp::new(config).module(Box::new(Gs)))
        .scope(OnlyTenant)
        .build()
        .await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Gs)];
    let report = run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

fn builder() -> TestAppBuilder {
    TestApp::builder().config("database.runtime_role", ROLE)
}

async fn app() -> TestApp {
    let app = builder()
        .config("auth.guests", true)
        .boot(build, run_migrations)
        .await;
    seed(&app).await;
    app
}

async fn tenant_app() -> TestApp {
    let app = builder()
        .config("auth.guests", true)
        .boot(build_tenant, run_migrations)
        .await;
    seed(&app).await;
    app
}

async fn failing_app() -> TestApp {
    let app = builder()
        .config("auth.guests", true)
        .boot(build_failing, run_migrations)
        .await;
    seed(&app).await;
    app
}

async fn only_tenant_app() -> TestApp {
    let app = builder()
        .config("auth.guests", true)
        .boot(build_only_tenant, run_migrations)
        .await;
    seed(&app).await;
    app
}

async fn app_without_guests() -> TestApp {
    let app = builder().boot(build, run_migrations).await;
    seed(&app).await;
    app
}

// --- the data --------------------------------------------------------------------------------------------

async fn run(app: &TestApp, query: Sql) {
    query.execute(app.db()).await.unwrap();
}

async fn add_booking(app: &TestApp, id: i64, trip: i64, locked: bool, by: Option<Uuid>) {
    run(
        app,
        sql!(
            "INSERT INTO gs_bookings (id, trip_id, locked, created_by) \
             VALUES ({id}, {trip}, {locked}, {by})"
        ),
    )
    .await;
}

async fn add_role(app: &TestApp, booking: i64, user: Uuid, role: &str) {
    run(
        app,
        sql!(
            "INSERT INTO gs_booking_roles (booking_id, user_id, role) \
             VALUES ({booking}, {user}, {role})"
        ),
    )
    .await;
}

/// Trip 1 has the bookings 1 and 2, trip 2 the locked booking 3. The booking `n` has the document
/// `10 + n`. The folders 1 and 2 are of the organization 1, the folder 3 of the organization 2.
async fn seed(app: &TestApp) {
    for id in [1_i64, 2] {
        run(app, sql!("INSERT INTO gs_trips (id) VALUES ({id})")).await;
        run(app, sql!("INSERT INTO gs_orgs (id) VALUES ({id})")).await;
    }
    add_booking(app, 1, 1, false, None).await;
    add_booking(app, 2, 1, false, Some(ANA)).await;
    add_booking(app, 3, 2, true, None).await;
    for booking in [1_i64, 2, 3] {
        let id = 10 + booking;
        run(
            app,
            sql!("INSERT INTO gs_documents (id, booking_id) VALUES ({id}, {booking})"),
        )
        .await;
    }
    add_role(app, 1, ANA, "viewer").await;
    add_role(app, 2, ANA, "manager").await;
    for (id, tenant) in [(1_i64, "1"), (2, "1"), (3, "2")] {
        run(
            app,
            sql!("INSERT INTO gs_folders (id, tenant_id) VALUES ({id}, {tenant})"),
        )
        .await;
    }
}

// --- helpers of the tests --------------------------------------------------------------------------------

fn booking(id: i64) -> Booking {
    Booking {
        id,
        locked: false,
        created_by: None,
    }
}

fn folder_of(id: i64, tenant: &str) -> Folder {
    Folder {
        id,
        tenant: tenant.to_string(),
    }
}

fn cookie(app: &TestApp) -> String {
    app.cookie(cookie_name(app.config()))
        .expect("the guest's cookie")
}

fn use_cookie(app: &TestApp, value: &str) {
    app.set_cookie(cookie_name(app.config()), value);
}

fn drop_cookie(app: &TestApp) {
    app.remove_cookie(cookie_name(app.config()));
}

/// A GET that asks for JSON, with the jar and `user` signed in.
async fn get_json(app: &TestApp, path: &str, user: Option<Uuid>) -> TestResponse {
    let mut request = app.get(path).accept_json();
    if let Some(user) = user {
        request = request.header("x-test-user", &user.to_string());
    }
    request.send().await
}

async fn status(app: &TestApp, path: &str) -> u16 {
    get_json(app, path, None).await.status().as_u16()
}

async fn status_as(app: &TestApp, path: &str, user: Uuid) -> u16 {
    get_json(app, path, Some(user)).await.status().as_u16()
}

/// A GET of a browser.
async fn page(app: &TestApp, path: &str, user: Option<Uuid>) -> TestResponse {
    let mut request = app.get(path);
    if let Some(user) = user {
        request = request.header("x-test-user", &user.to_string());
    }
    request.send().await
}

fn assert_sent_to(response: &TestResponse, start: &str) {
    assert_eq!(response.status().as_u16(), 303);
    let location = response.header("location").unwrap_or_default();
    assert!(location.starts_with(start), "{location}");
}

async fn list(app: &TestApp, path: &str, user: Option<Uuid>) -> Value {
    get_json(app, path, user).await.assert_ok().json_value()
}

async fn post_note(app: &TestApp, path: &str) -> TestResponse {
    app.post(path).accept_json().form(&[("note", "x")]).await
}

/// A grant on a booking and its cookie, by the store: with an account behind, or in an app where
/// `app.guest` refuses to run.
async fn open_grant(app: &TestApp, id: i64, email: &str, user: Option<Uuid>) -> Grant {
    let now = rwfw_core::clock::now();
    let until = now + chrono::Duration::days(7);
    let mut terms = store::Terms::new(BookingRole::Traveler, email, until);
    terms.user_id = user;
    let target = store::Target::of(&booking(id));
    let grant = store::insert(app.db(), &target, &terms).await.unwrap();
    let token = "a-cookie-of-the-test";
    store::open(app.db(), &grant, until, &token_hash(token), None)
        .await
        .unwrap();
    use_cookie(app, token);
    grant
}

// --- the reach of a grant -----------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_guest_opens_the_resource_of_the_grant_and_its_children_only(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    assert_eq!(status(&app, "/gs/bookings/1").await, 200);
    assert_eq!(status(&app, "/gs/documents/11/view").await, 200);
    assert_eq!(status(&app, "/gs/bookings/2").await, 404);
    assert_eq!(status(&app, "/gs/documents/12/view").await, 404);
    assert_eq!(status(&app, "/gs/trips/1").await, 404);
    assert_eq!(list(&app, "/gs/list/bookings/view", None).await, json!([1]));
    assert_eq!(
        list(&app, "/gs/list/documents/view", None).await,
        json!([11])
    );
}

#[rwfw_macros::test(app = app)]
async fn a_grant_above_does_not_go_down_through_inherit(app: TestApp) {
    app.guest(&Trip { id: 1 }, TripRole::Organizer).await;
    assert_eq!(status(&app, "/gs/trips/1").await, 200);
    assert_eq!(status(&app, "/gs/trips/2").await, 404);
    assert_eq!(status(&app, "/gs/bookings/1").await, 404);
    assert_eq!(list(&app, "/gs/list/bookings/view", None).await, json!([]));
}

#[rwfw_macros::test(app = app)]
async fn the_role_of_the_grant_limits_the_guest(app: TestApp) {
    app.guest(&booking(1), BookingRole::Viewer).await;
    assert_eq!(status(&app, "/gs/act/1/view").await, 200);
    assert_eq!(status(&app, "/gs/act/1/fill").await, 403);
    assert_eq!(status(&app, "/gs/documents/11/edit").await, 403);
    assert_eq!(status(&app, "/gs/act/2/fill").await, 404);
    post_note(&app, "/gs/bookings/1/fill")
        .await
        .assert_status(403);
    post_note(&app, "/gs/bookings/2/fill")
        .await
        .assert_status(404);
}

#[rwfw_macros::test(app = app)]
async fn an_input_with_can_on_lets_the_guest_whose_role_allows(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    post_note(&app, "/gs/bookings/1/fill")
        .await
        .assert_ok()
        .assert_see("filled");
}

#[rwfw_macros::test(app = app)]
async fn the_refine_holds_for_a_guest(app: TestApp) {
    app.guest(&booking(3), BookingRole::Traveler).await;
    assert_eq!(status(&app, "/gs/act/3/view").await, 200);
    let refused = get_json(&app, "/gs/act/3/fill", None)
        .await
        .assert_status(409);
    assert_eq!(refused.json_value()["code"], "booking_locked");
    post_note(&app, "/gs/bookings/3/fill")
        .await
        .assert_status(409);
    assert_eq!(list(&app, "/gs/list/bookings/fill", None).await, json!([]));
}

#[rwfw_macros::test(app = app)]
async fn who_made_it_does_not_approve_it_through_a_link(app: TestApp) {
    let email = "bo@example.com";
    let at = Sql::now();
    run(
        &app,
        sql!("INSERT INTO auth_users (id, email, email_verified_at) VALUES ({BO}, {email}, {at})"),
    )
    .await;
    run(
        &app,
        sql!("UPDATE gs_bookings SET created_by = {BO} WHERE id = 1"),
    )
    .await;
    let grant = open_grant(&app, 1, email, Some(BO)).await;

    let viewed = get_json(&app, "/gs/act/1/view", None).await.assert_ok();
    assert_eq!(
        viewed.json_value(),
        json!({ "user": BO.to_string(), "grant": grant.id.to_string() })
    );
    let refused = get_json(&app, "/gs/act/1/approve", None)
        .await
        .assert_status(403);
    assert_eq!(refused.json_value()["code"], "own_booking");
    assert_eq!(
        list(&app, "/gs/list/bookings/approve", None).await,
        json!([])
    );
    for account in [None, Some(ANA)] {
        assert_filter_matches_guest::<Booking>(
            &app,
            std::slice::from_ref(&grant),
            account,
            BookingAction::Approve,
        )
        .await;
    }
}

// --- the marked routes ----------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn on_a_route_without_the_mark_the_guest_is_nobody(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    for path in [
        "/gs/plain/bookings/1",
        "/gs/plain/documents/11/view",
        "/gs/plain/list/documents/view",
        "/gs/plain/act/1/view",
    ] {
        let response = get_json(&app, path, None).await;
        if path.contains("/list/") {
            assert_eq!(response.assert_ok().json_value(), json!([]), "{path}");
        } else {
            response.assert_status(401);
        }
    }
    let response = page(&app, "/gs/plain/bookings/1", None).await;
    assert_sent_to(&response, "/auth/login?return_to=");
}

#[rwfw_macros::test(app = app)]
async fn a_marked_route_that_checks_nothing_answers_a_guest_with_500(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    for path in ["/gs/nothing", "/gs/skips"] {
        get_json(&app, path, None)
            .await
            .assert_status(500)
            .assert_see("without checking a resource");
        page(&app, path, None).await.assert_status(500);
    }
    post_note(&app, "/gs/anyone").await.assert_status(500);
    app.post("/gs/anyone")
        .form(&[("note", "x")])
        .await
        .assert_status(500);
}

#[rwfw_macros::test(app = app)]
async fn a_route_that_checks_nothing_does_not_change_for_an_account(app: TestApp) {
    for path in ["/gs/nothing", "/gs/skips"] {
        let response = page(&app, path, Some(ANA)).await.assert_ok();
        assert_ne!(response.header("cache-control"), Some(PRIVATE), "{path}");
    }
    app.post("/gs/anyone")
        .header("x-test-user", &ANA.to_string())
        .form(&[("note", "x")])
        .await
        .assert_ok();
}

#[rwfw_macros::test(app = app)]
async fn only_the_answers_to_a_guest_are_private_and_not_stored(app: TestApp) {
    let account = get_json(&app, "/gs/bookings/1", Some(ANA))
        .await
        .assert_ok();
    assert_ne!(account.header("cache-control"), Some(PRIVATE));
    let nobody = get_json(&app, "/gs/bookings/1", None)
        .await
        .assert_status(401);
    assert_ne!(nobody.header("cache-control"), Some(PRIVATE));

    app.guest(&booking(1), BookingRole::Traveler).await;
    get_json(&app, "/gs/bookings/1", None)
        .await
        .assert_ok()
        .assert_header("cache-control", PRIVATE);
    get_json(&app, "/gs/bookings/2", None)
        .await
        .assert_status(404)
        .assert_header("cache-control", PRIVATE);
}

#[rwfw_macros::test(app = app)]
async fn without_account_or_cookie_a_browser_goes_to_the_guest_page(app: TestApp) {
    let response = page(&app, "/gs/bookings/1", None).await;
    assert_sent_to(&response, "/auth/guest?return_to=");
    let location = response.header("location").unwrap_or_default();
    assert!(location.contains("%2Fgs%2Fbookings%2F1"), "{location}");

    let json_answer = get_json(&app, "/gs/bookings/1", None)
        .await
        .assert_status(401);
    assert_eq!(json_answer.json_value()["error"], "Unauthenticated");
}

#[rwfw_macros::test(app = app)]
async fn an_expired_access_sends_the_browser_to_the_guest_page(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    // The access lasts 7 days, the grant 30.
    app.travel(chrono::Duration::days(8));

    for (path, user, code) in [
        ("/gs/bookings/1", None, 401),
        ("/gs/bookings/3", Some(ANA), 404),
        ("/gs/act/1/fill", Some(ANA), 403),
    ] {
        let response = page(&app, path, user).await;
        assert_sent_to(&response, "/auth/guest?return_to=");
        let json_answer = get_json(&app, path, user).await;
        assert_eq!(json_answer.status().as_u16(), code, "{path}");
    }
    // What the account may see is still its own.
    page(&app, "/gs/bookings/1", Some(ANA)).await.assert_ok();
    let unmarked = page(&app, "/gs/plain/bookings/1", None).await;
    assert_sent_to(&unmarked, "/auth/login?return_to=");
}

#[rwfw_macros::test(app = app)]
async fn a_refusal_of_a_live_grant_goes_out_beside_an_ended_access(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    app.travel(chrono::Duration::days(5));
    app.guest(&booking(2), BookingRole::Viewer).await;
    app.travel(chrono::Duration::days(3));

    page(&app, "/gs/bookings/2", None).await.assert_ok();
    page(&app, "/gs/act/2/fill", None).await.assert_status(403);
    let ended = page(&app, "/gs/bookings/1", None).await;
    assert_sent_to(&ended, "/auth/guest?return_to=");
}

// --- the end of a grant -----------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_revoked_grant_is_refused_on_the_next_request(app: TestApp) {
    let first = app.guest(&booking(1), BookingRole::Traveler).await;
    app.guest(&booking(2), BookingRole::Traveler).await;
    assert_eq!(status(&app, "/gs/bookings/1").await, 200);

    store::revoke(app.db(), &[first.id]).await.unwrap();

    assert_eq!(status(&app, "/gs/bookings/1").await, 404);
    assert_eq!(status(&app, "/gs/bookings/2").await, 200);
    assert_eq!(list(&app, "/gs/list/bookings/view", None).await, json!([2]));
}

#[rwfw_macros::test(app = app)]
async fn a_grant_past_its_date_is_refused(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    assert_eq!(status(&app, "/gs/bookings/1").await, 200);
    app.travel(chrono::Duration::days(31));
    assert_eq!(status(&app, "/gs/bookings/1").await, 401);
    assert_eq!(status_as(&app, "/gs/bookings/3", ANA).await, 404);
}

#[rwfw_macros::test(app = app)]
async fn fresh_reads_the_grants_again_inside_the_request(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    let answer = app.post("/gs/fresh/1").accept_json().await.assert_ok();
    assert_eq!(answer.json_value(), json!([true, false]));
    assert_eq!(status(&app, "/gs/bookings/1").await, 401);
}

// --- the account and the grant ----------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_account_answers_first_and_the_grant_fills_what_it_lacks(app: TestApp) {
    let grant = app.guest(&booking(1), BookingRole::Traveler).await;
    let by_grant = json!({ "user": null, "grant": grant.id.to_string() });
    let actor = |action: &'static str, user| {
        let app = &app;
        async move { get_json(app, &format!("/gs/act/1/{action}"), Some(user)).await }
    };
    // ANA only reads the booking 1.
    assert_eq!(
        actor("view", ANA).await.assert_ok().json_value(),
        json!({ "user": ANA.to_string(), "grant": null })
    );
    assert_eq!(actor("fill", ANA).await.assert_ok().json_value(), by_grant);
    actor("cancel", ANA).await.assert_status(403);
    // CAL has no role at all.
    assert_eq!(actor("view", CAL).await.assert_ok().json_value(), by_grant);
    assert_eq!(actor("fill", CAL).await.assert_ok().json_value(), by_grant);
}

#[rwfw_macros::test(app = app)]
async fn the_refine_that_denies_the_account_is_final(app: TestApp) {
    let grant = app.guest(&booking(2), BookingRole::Traveler).await;
    // The grant alone approves it.
    assert_eq!(status(&app, "/gs/act/2/approve").await, 200);
    // ANA made it and has the role: the no of her refine is the answer.
    let refused = get_json(&app, "/gs/act/2/approve", Some(ANA))
        .await
        .assert_status(403);
    assert_eq!(refused.json_value()["code"], "own_booking");
    assert_eq!(
        list(&app, "/gs/list/bookings/approve", Some(ANA)).await,
        json!([])
    );
    assert_filter_matches_guest::<Booking>(
        &app,
        std::slice::from_ref(&grant),
        Some(ANA),
        BookingAction::Approve,
    )
    .await;
}

// --- the filter and the check -------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_filter_matches_the_check_for_guests(app: TestApp) {
    let grants = [
        app.guest(&booking(1), BookingRole::Traveler).await,
        app.guest(&booking(3), BookingRole::Viewer).await,
    ];
    for account in [None, Some(ANA), Some(CAL)] {
        for action in <BookingAction as Named>::ALL {
            assert_filter_matches_guest::<Booking>(&app, &grants, account, *action).await;
        }
        for action in <DocumentAction as Named>::ALL {
            assert_filter_matches_guest::<Document>(&app, &grants, account, *action).await;
        }
    }
    // Agreeing on nothing would pass above.
    for (path, user, ids) in [
        ("/gs/list/bookings/view", None, json!([1, 3])),
        ("/gs/list/bookings/fill", None, json!([1])),
        ("/gs/list/bookings/view", Some(ANA), json!([1, 2, 3])),
        ("/gs/list/bookings/fill", Some(ANA), json!([1, 2])),
        ("/gs/list/bookings/approve", Some(ANA), json!([1])),
        ("/gs/list/documents/view", None, json!([11, 13])),
        ("/gs/list/documents/edit", Some(ANA), json!([11, 12])),
    ] {
        assert_eq!(list(&app, path, user).await, ids, "{path} {user:?}");
    }
}

#[rwfw_macros::test(app = app)]
async fn the_filter_matches_the_check_in_a_tenant(app: TestApp) {
    app.grant(ANA, &folder_of(1, "1"), FolderRole::Reader).await;
    let grants = [
        app.guest(&folder_of(1, "1"), FolderRole::Editor).await,
        app.guest(&folder_of(2, "1"), FolderRole::Reader).await,
    ];
    for action in <FolderAction as Named>::ALL {
        assert_filter_matches_in::<Folder>(&app, "1", &[ANA, CAL], *action).await;
        for account in [None, Some(ANA), Some(CAL)] {
            assert_filter_matches_guest::<Folder>(&app, &grants, account, *action).await;
        }
    }
}

// --- the tenant ------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = tenant_app)]
async fn member_lets_the_guest_into_the_tenant_of_the_grant_on_a_marked_route(app: TestApp) {
    app.guest(&folder_of(1, "1"), FolderRole::Reader).await;
    assert_eq!(status(&app, "/gs/org/1/folders/1").await, 200);
    assert_eq!(list(&app, "/gs/org/1/folders", None).await, json!([1]));
    assert_eq!(status(&app, "/gs/org/1/folders/2").await, 404);
    assert_eq!(status(&app, "/gs/org/2/folders/1").await, 404);
    assert_eq!(status(&app, "/gs/org/2/folders").await, 404);
    assert_eq!(status(&app, "/gs/plain/org/1/folders/1").await, 404);
    // An account that is no member enters as the guest does.
    assert_eq!(status_as(&app, "/gs/org/1/folders/1", CAL).await, 200);
}

/// Whoever left the tenant may still have a role on something in it: `member` kept them out, and a
/// grant on another thing does not give that role back.
#[rwfw_macros::test(app = tenant_app)]
async fn a_grant_does_not_bring_back_the_roles_of_who_is_no_member(app: TestApp) {
    app.grant(CAL, &folder_of(2, "1"), FolderRole::Editor).await;
    app.grant(ANA, &Org { id: 1 }, FolderRole::Reader).await;
    app.grant(ANA, &folder_of(2, "1"), FolderRole::Reader).await;
    assert_eq!(status_as(&app, "/gs/org/1/folders/2", CAL).await, 404);

    app.guest(&folder_of(1, "1"), FolderRole::Reader).await;
    assert_eq!(status_as(&app, "/gs/org/1/folders/1", CAL).await, 200);
    assert_eq!(status_as(&app, "/gs/org/1/folders/2", CAL).await, 404);
    let seen = list(&app, "/gs/org/1/folders", Some(CAL)).await;
    assert_eq!(seen, json!([1]));
    // A member keeps their roles beside the grant.
    let seen = list(&app, "/gs/org/1/folders", Some(ANA)).await;
    assert_eq!(seen, json!([1, 2]));
}

#[rwfw_macros::test(app = failing_app)]
async fn a_resolver_that_fails_does_not_let_the_old_roles_in(app: TestApp) {
    app.grant(CAL, &folder_of(2, "1"), FolderRole::Editor).await;
    app.guest(&folder_of(1, "1"), FolderRole::Reader).await;
    FAILS.store(true, Ordering::SeqCst);
    assert_eq!(status_as(&app, "/gs/org/1/folders/2", CAL).await, 500);
    assert_eq!(status_as(&app, "/gs/org/1/folders/2", CAL).await, 404);
}

/// The scope of an app's own resolver may have no user: its accounts are still there.
#[rwfw_macros::test(app = only_tenant_app)]
async fn an_account_stays_where_the_resolver_does_not_leave_it_out(app: TestApp) {
    app.grant(ANA, &folder_of(2, "1"), FolderRole::Reader).await;
    app.guest(&folder_of(1, "1"), FolderRole::Reader).await;
    let seen = list(&app, "/gs/org/1/folders", Some(ANA)).await;
    assert_eq!(seen, json!([1, 2]));
}

#[rwfw_macros::test(app = tenant_app)]
async fn a_grant_of_another_tenant_is_refused(app: TestApp) {
    app.guest(&folder_of(1, "1"), FolderRole::Reader).await;
    assert_eq!(status(&app, "/gs/org/1/folders/1").await, 200);
    let other = "2";
    run(
        &app,
        sql!("UPDATE gs_folders SET tenant_id = {other} WHERE id = 1"),
    )
    .await;
    assert_eq!(status(&app, "/gs/org/1/folders/1").await, 404);
    assert_eq!(status(&app, "/gs/org/2/folders/1").await, 404);
}

#[rwfw_macros::test(app = tenant_app)]
async fn member_with_only_anyone_answers_a_guest_with_500(app: TestApp) {
    app.guest(&folder_of(1, "1"), FolderRole::Reader).await;
    post_note(&app, "/gs/org/1/anyone").await.assert_status(500);
}

// --- the cookie ---------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn the_old_value_of_the_cookie_opens_nothing(app: TestApp) {
    app.guest(&booking(1), BookingRole::Traveler).await;
    let old = cookie(&app);
    app.guest(&booking(2), BookingRole::Traveler).await;
    let new = cookie(&app);
    assert_ne!(old, new);
    // The grants of the same email came along.
    assert_eq!(status(&app, "/gs/bookings/1").await, 200);
    assert_eq!(status(&app, "/gs/bookings/2").await, 200);

    use_cookie(&app, &old);
    assert_eq!(status(&app, "/gs/bookings/1").await, 401);
}

#[rwfw_macros::test(app = app)]
async fn the_grants_of_another_email_do_not_come_along(app: TestApp) {
    app.guest_as("ana@example.com", &booking(1), BookingRole::Traveler)
        .await;
    app.guest_as("bo@example.com", &booking(2), BookingRole::Traveler)
        .await;
    assert_eq!(status(&app, "/gs/bookings/2").await, 200);
    assert_eq!(status(&app, "/gs/bookings/1").await, 404);
}

/// A reset closes the accesses of the account's grants while the browser opens another one: the copy
/// of the closed access does not outlive it.
#[rwfw_macros::test(app = app)]
async fn an_access_closed_while_another_opens_does_not_come_along(app: TestApp) {
    let first = open_grant(&app, 1, "guest@example.com", None).await;
    let until = first.expires_at;
    let terms = store::Terms::new(BookingRole::Traveler, "guest@example.com", until);
    let second = store::insert(app.db(), &store::Target::of(&booking(2)), &terms)
        .await
        .unwrap();
    let old = token_hash("a-cookie-of-the-test");
    let new = token_hash("another-cookie");

    let txn = app.db().begin().await.unwrap();
    let locked = store::lock_to_open(&txn, &second, Some(&old)).await;
    assert_eq!(locked.unwrap().unwrap().id, second.id);
    store::open(&txn, &second, until, &new, Some(&old))
        .await
        .unwrap();
    let opening = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        txn.commit().await.unwrap();
    };
    let ids = [first.id];
    let (closed, ()) = tokio::join!(store::close(app.db(), &ids), opening);
    closed.unwrap();

    let opened = store::opened(app.db(), &new).await.unwrap();
    let live: Vec<Uuid> = opened.live.iter().map(|grant| grant.id).collect();
    assert_eq!(live, [second.id]);
}

#[rwfw_macros::test(app = app)]
async fn a_cookie_opens_at_most_twenty_grants_and_drops_the_oldest(app: TestApp) {
    for id in 101_i64..=121 {
        add_booking(&app, id, 1, false, None).await;
        app.guest(&booking(id), BookingRole::Viewer).await;
        app.travel(chrono::Duration::seconds(1));
    }
    let kept: Vec<i64> = (102..=121).collect();
    assert_eq!(
        list(&app, "/gs/list/bookings/view", None).await,
        json!(kept)
    );
    assert_eq!(status(&app, "/gs/bookings/101").await, 404);
}

// --- forget and sweep -------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_recycled_id_finds_no_grant_after_forget(app: TestApp) {
    let grant = app.guest(&booking(1), BookingRole::Traveler).await;
    app.guest(&booking(2), BookingRole::Traveler).await;
    store::forget(app.db(), &store::Target::of(&booking(1)))
        .await
        .unwrap();
    run(&app, sql!("DELETE FROM gs_bookings WHERE id = 1")).await;
    add_booking(&app, 1, 1, false, None).await;

    assert!(store::grant(app.db(), grant.id).await.unwrap().is_none());
    assert_eq!(status(&app, "/gs/bookings/1").await, 404);
    assert_eq!(status(&app, "/gs/bookings/2").await, 200);
}

#[rwfw_macros::test(app = app)]
async fn sweep_deletes_only_what_ended_more_than_a_day_ago(app: TestApp) {
    let grant = app.guest(&booking(1), BookingRole::Traveler).await;
    let until = app.now() + chrono::Duration::days(3);
    store::add_link(app.db(), &grant, "hash-of-a-link", "mailbox", until)
        .await
        .unwrap();
    assert_eq!(store::sweep(app.db()).await.unwrap(), 0, "it lives");

    // The grant ended an hour ago.
    app.travel(chrono::Duration::days(30) + chrono::Duration::hours(1));
    assert_eq!(store::sweep(app.db()).await.unwrap(), 0);

    app.travel(chrono::Duration::hours(24));
    assert_eq!(
        store::sweep(app.db()).await.unwrap(),
        2,
        "the link and the access"
    );
    assert!(store::grant(app.db(), grant.id).await.unwrap().is_some());
}

// --- off ----------------------------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app_without_guests)]
async fn with_guests_off_the_mark_does_nothing_and_the_cookie_is_worth_nothing(app: TestApp) {
    open_grant(&app, 1, "guest@example.com", None).await;
    assert_eq!(status(&app, "/gs/bookings/1").await, 401);
    let response = page(&app, "/gs/bookings/1", None).await;
    assert_sent_to(&response, "/auth/login?return_to=");

    let unchecked = page(&app, "/gs/nothing", None).await.assert_ok();
    assert_ne!(unchecked.header("cache-control"), Some(PRIVATE));
}

// --- between guests --------------------------------------------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn two_guests_of_the_same_trip_do_not_see_each_other(app: TestApp) {
    app.guest_as("ana@example.com", &booking(1), BookingRole::Traveler)
        .await;
    let ana = cookie(&app);
    drop_cookie(&app);
    app.guest_as("bo@example.com", &booking(2), BookingRole::Traveler)
        .await;
    let bo = cookie(&app);

    for (value, own, other) in [(&ana, 1, 2), (&bo, 2, 1)] {
        use_cookie(&app, value);
        assert_eq!(status(&app, &format!("/gs/bookings/{own}")).await, 200);
        assert_eq!(status(&app, &format!("/gs/bookings/{other}")).await, 404);
        let document = 10 + other;
        assert_eq!(
            status(&app, &format!("/gs/documents/{document}/view")).await,
            404
        );
        assert_eq!(
            list(&app, "/gs/list/bookings/view", None).await,
            json!([own])
        );
        assert_eq!(
            list(&app, "/gs/list/documents/view", None).await,
            json!([10 + own])
        );
    }
}
