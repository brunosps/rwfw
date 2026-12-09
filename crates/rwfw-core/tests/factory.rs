//! `#[derive(Factory)]` on an app of its own: a factory of a SeaORM entity and one of a bare
//! table, the sequence and the seed, states, `belongs_to` and the clock. SQLite by default;
//! Postgres with `RWFW_TEST_DATABASE_URL`.

use axum::Router;
use chrono::TimeZone;
use rwfw_core::app::{AppState, RwfwApp};
use rwfw_core::config::AppConfig;
use rwfw_core::migration::{Migration, MigrationReport};
use rwfw_core::module::Module;
use rwfw_core::testing::fake::faker::lorem::en::{Paragraph, Sentence};
use rwfw_core::testing::fake::faker::name::en::Name;
use rwfw_core::testing::{Factory, Row, TestApp};
use serde_json::json;

mod authors {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "f_authors")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
        pub email: String,
        pub created_at: DateTimeWithTimeZone,
        pub updated_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod posts {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "f_posts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub title: String,
        pub body: String,
        pub author_id: i32,
        pub published: bool,
        pub created_at: DateTimeWithTimeZone,
        pub updated_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

#[derive(Clone, Debug, Factory)]
#[factory(model = authors::Model, timestamps)]
struct AuthorFactory {
    #[factory(fake = Name())]
    name: String,
    #[factory(default = format!("author{n}@example.test"))]
    email: String,
}

#[derive(Clone, Debug, Factory)]
#[factory(model = posts::Model, timestamps)]
struct PostFactory {
    #[factory(fake = Sentence(2..5))]
    title: String,
    #[factory(fake = Paragraph(1..3))]
    body: String,
    #[factory(belongs_to = AuthorFactory)]
    author_id: i32,
    #[factory(default = true)]
    published: bool,
}

impl PostFactoryBuilder {
    fn draft(self) -> Self {
        self.published(false)
    }
}

/// A table without an entity, as an app that writes SQL by hand has.
#[derive(Clone, Debug, Factory)]
#[factory(table = "f_tags", timestamps)]
struct TagFactory {
    #[factory(fake)]
    id: uuid::Uuid,
    #[factory(default = format!("tag-{n}"))]
    label: String,
    weight: Option<i32>,
    #[factory(setter = with_state)]
    state: String,
}

#[derive(Debug, sea_orm::FromQueryResult)]
struct Tag {
    id: uuid::Uuid,
    label: String,
    weight: Option<i32>,
}

#[derive(Clone, Debug, Factory)]
#[factory(table = "f_tags", returns = Tag)]
struct TypedTagFactory {
    #[factory(fake)]
    id: uuid::Uuid,
    #[factory(default = format!("typed-{n}"))]
    label: String,
    #[factory(fake = 1..10)]
    weight: i32,
}

struct Blog;

#[async_trait::async_trait]
impl Module for Blog {
    fn name(&self) -> &str {
        "f"
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![Migration::with_sqlite(
            "202612090001",
            "create_f_tables",
            "CREATE TABLE f_authors (id SERIAL PRIMARY KEY, name TEXT NOT NULL, \
                 email TEXT NOT NULL UNIQUE, created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), \
                 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW());
             CREATE TABLE f_posts (id SERIAL PRIMARY KEY, title TEXT NOT NULL, \
                 body TEXT NOT NULL, author_id INTEGER NOT NULL, \
                 published BOOLEAN NOT NULL DEFAULT FALSE, \
                 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), \
                 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW());
             CREATE TABLE f_tags (id UUID PRIMARY KEY, label TEXT NOT NULL UNIQUE, \
                 weight INTEGER NULL, state TEXT NOT NULL DEFAULT '', \
                 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), \
                 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
            "CREATE TABLE f_authors (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, \
                 email TEXT NOT NULL UNIQUE, \
                 created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now')), \
                 updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now')));
             CREATE TABLE f_posts (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, \
                 body TEXT NOT NULL, author_id INTEGER NOT NULL, \
                 published INTEGER NOT NULL DEFAULT 0, \
                 created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now')), \
                 updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now')));
             CREATE TABLE f_tags (id BLOB PRIMARY KEY, label TEXT NOT NULL UNIQUE, \
                 weight INTEGER NULL, state TEXT NOT NULL DEFAULT '', \
                 created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now')), \
                 updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now')))",
        )]
    }
}

async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    RwfwApp::new(config).module(Box::new(Blog)).build().await
}

async fn run_migrations(config: &AppConfig) -> anyhow::Result<MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules: Vec<Box<dyn Module>> = vec![Box::new(Blog)];
    let report = rwfw_core::migration::run_pending_migrations(&db, &modules).await;
    let _ = db.close().await;
    report
}

async fn app() -> TestApp {
    TestApp::boot(build_router, run_migrations).await
}

async fn seeded(seed: u64) -> TestApp {
    TestApp::builder()
        .seed(seed)
        .boot(build_router, run_migrations)
        .await
}

// --- an entity --------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_model_factory_writes_the_row_and_returns_the_model(app: TestApp) {
    let post = PostFactory::new().title("Hello").create(&app).await;

    assert!(post.id > 0, "{post:?}");
    assert_eq!(post.title, "Hello");
    assert!(post.published);
    assert!(!post.body.is_empty());
    app.assert_database_has("f_posts", json!({"id": post.id, "title": "Hello"}))
        .await;
    // The post had no author: the factory made one.
    app.assert_database_count("f_authors", 1).await;
    app.assert_database_has("f_authors", json!({"id": post.author_id}))
        .await;
}

#[rwfw_macros::test(app = app)]
async fn a_named_state_is_a_method_of_the_builder(app: TestApp) {
    let post = PostFactory::new().draft().create(&app).await;
    assert!(!post.published);
}

#[rwfw_macros::test(app = app)]
async fn setters_and_states_apply_in_the_order_of_the_calls(app: TestApp) {
    let post = PostFactory::new()
        .title("first")
        .state(|post| post.title.push_str(" and more"))
        .make(&app);
    assert_eq!(post.title, "first and more");

    let post = PostFactory::new()
        .state(|post| post.title = "from a state".into())
        .title("from the setter")
        .make(&app);
    assert_eq!(post.title, "from the setter");
}

#[rwfw_macros::test(app = app)]
async fn a_sequence_takes_the_index_of_the_row(app: TestApp) {
    let posts = PostFactory::new()
        .sequence(|post, index| post.published = index % 2 == 0)
        .create_many(&app, 4)
        .await;
    let published: Vec<_> = posts.iter().map(|post| post.published).collect();
    assert_eq!(published, [true, false, true, false]);
}

// --- the sequence and the seed --------------------------------------------------------

/// Two tests at once: each counts from 1.
#[rwfw_macros::test(app = app)]
async fn each_test_counts_from_one_a(app: TestApp) {
    counts_from_one(&app).await;
}

#[rwfw_macros::test(app = app)]
async fn each_test_counts_from_one_b(app: TestApp) {
    counts_from_one(&app).await;
}

async fn counts_from_one(app: &TestApp) {
    let authors = AuthorFactory::new().create_many(app, 2).await;
    let emails: Vec<_> = authors.iter().map(|author| author.email.as_str()).collect();
    assert_eq!(emails, ["author1@example.test", "author2@example.test"]);
    // Another factory has a sequence of its own, and `make` takes a number too.
    assert_eq!(TagFactory::new().make(app).label, "tag-1");
    assert_eq!(TagFactory::new().make(app).label, "tag-2");
}

#[rwfw_macros::test]
async fn the_same_seed_draws_the_same_values() {
    let first = seeded(42).await;
    let again = seeded(42).await;
    let other = seeded(43).await;
    assert_eq!(first.seed(), 42);

    let titles = |app: &TestApp| {
        (0..3)
            .map(|_| PostFactory::new().make(app).title)
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&first), titles(&again));
    assert_ne!(titles(&first), titles(&other));
}

// --- the clock --------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn timestamps_take_the_time_of_the_test(app: TestApp) {
    let then = chrono::Utc.with_ymd_and_hms(2020, 3, 1, 12, 0, 0).unwrap();
    app.travel_to(then);
    app.freeze();

    let author = AuthorFactory::new().create(&app).await;
    assert_eq!(author.created_at.timestamp(), then.timestamp());
    assert_eq!(author.updated_at.timestamp(), then.timestamp());

    let tag = TagFactory::new().create(&app).await;
    let created: chrono::DateTime<chrono::FixedOffset> = tag.get("created_at");
    assert_eq!(created.timestamp(), then.timestamp());
}

// --- belongs_to -------------------------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn each_row_gets_a_parent_of_its_own(app: TestApp) {
    let posts = PostFactory::new().create_many(&app, 3).await;
    app.assert_database_count("f_authors", 3).await;
    assert_ne!(posts[0].author_id, posts[1].author_id);
}

#[rwfw_macros::test(app = app)]
async fn for_a_parent_makes_one_for_every_row(app: TestApp) {
    let posts = PostFactory::new()
        .for_author(AuthorFactory::new().name("Ana"))
        .create_many(&app, 3)
        .await;
    app.assert_database_count("f_authors", 1).await;
    app.assert_database_has(
        "f_authors",
        json!({"id": posts[0].author_id, "name": "Ana"}),
    )
    .await;
    assert!(
        posts
            .iter()
            .all(|post| post.author_id == posts[0].author_id)
    );
}

#[rwfw_macros::test(app = app)]
async fn a_parent_that_exists_makes_none(app: TestApp) {
    let author = AuthorFactory::new().create(&app).await;
    let post = PostFactory::new().author_id(author.id).create(&app).await;
    assert_eq!(post.author_id, author.id);
    app.assert_database_count("f_authors", 1).await;
}

#[rwfw_macros::test(app = app)]
async fn make_writes_nothing(app: TestApp) {
    let post = PostFactory::new().make(&app);
    assert_eq!(post.author_id, 0, "a belongs_to keeps its default");
    app.assert_database_count("f_posts", 0).await;
    app.assert_database_count("f_authors", 0).await;
}

// --- a table without an entity ----------------------------------------------------------

#[rwfw_macros::test(app = app)]
async fn a_table_factory_returns_the_row(app: TestApp) {
    let tag: Row = TagFactory::new()
        .weight(3)
        .with_state("on")
        .create(&app)
        .await;
    assert_eq!(tag.get::<String>("label"), "tag-1");
    assert_eq!(tag.get::<Option<i32>>("weight"), Some(3));
    assert_eq!(tag.get::<String>("state"), "on");

    let bare = TagFactory::new().create(&app).await;
    assert_eq!(bare.get::<Option<i32>>("weight"), None);
    let id: uuid::Uuid = bare.get("id");
    app.assert_database_has("f_tags", json!({"id": id.to_string(), "weight": null}))
        .await;
}

#[rwfw_macros::test(app = app)]
async fn a_table_factory_returns_the_type_it_names(app: TestApp) {
    let tag: Tag = TypedTagFactory::new().create(&app).await;
    assert_eq!(tag.label, "typed-1");
    assert!(tag.weight.is_some_and(|weight| (1..10).contains(&weight)));
    app.assert_database_has("f_tags", json!({"id": tag.id.to_string()}))
        .await;
}

#[rwfw_macros::test(app = app)]
#[should_panic(expected = "TagFactory could not write to f_tags")]
async fn a_database_error_names_the_factory_and_the_table(app: TestApp) {
    TagFactory::new().label("same").create(&app).await;
    TagFactory::new().label("same").create(&app).await;
}
