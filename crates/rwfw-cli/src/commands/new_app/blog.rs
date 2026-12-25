//! File emitters for the generated app + blog example module.
use super::*;

pub(super) fn write_blog_example(
    app_dir: &Path,
    context: &AppTemplateContext,
) -> anyhow::Result<()> {
    write_file(
        &app_dir.join("crates/modules/blog/Cargo.toml"),
        blog_cargo_toml(context),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/lib.rs"),
        blog_lib_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/migrations/mod.rs"),
        blog_migrations_mod_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/migrations/20260101000000_create_posts_table.sql"),
        blog_create_posts_table_sql(),
    )?;
    write_file(
        &app_dir.join(
            "crates/modules/blog/src/migrations/20260101000000_create_posts_table.sqlite.sql",
        ),
        blog_create_posts_table_sqlite_sql(),
    )?;
    write_file(
        &app_dir
            .join("crates/modules/blog/src/migrations/20260101000000_create_posts_table.down.sql"),
        "DROP TABLE IF EXISTS blog_posts;\n".to_string(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/models/mod.rs"),
        blog_models_mod_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/models/post.rs"),
        blog_post_model_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/repositories/mod.rs"),
        blog_repositories_mod_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/repositories/post_repo.rs"),
        blog_post_repository_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/use_cases/mod.rs"),
        blog_use_cases_mod_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/use_cases/save_post.rs"),
        blog_save_post_use_case_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/routes/index.rs"),
        blog_index_route_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/routes/posts/index.rs"),
        blog_posts_index_route_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/routes/posts/[slug].rs"),
        blog_post_show_route_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/routes/admin/posts/index.rs"),
        blog_admin_posts_index_route_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/routes/admin/posts/new.rs"),
        blog_admin_posts_new_route_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/routes/admin/posts/[id].rs"),
        blog_admin_post_item_route_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/src/routes/admin/posts/[id]/edit.rs"),
        blog_admin_post_edit_route_rs(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/web/templates/index.html.j2"),
        blog_index_page_template(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/web/templates/posts/index.html.j2"),
        blog_posts_index_page_template(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/web/templates/posts/show.html.j2"),
        blog_post_show_page_template(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/web/templates/admin/posts/index.html.j2"),
        blog_admin_posts_index_page_template(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/web/templates/admin/posts/_form.html.j2"),
        blog_admin_post_form_template(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/web/templates/admin/posts/new.html.j2"),
        blog_admin_post_new_page_template(),
    )?;
    write_file(
        &app_dir.join("crates/modules/blog/web/templates/admin/posts/edit.html.j2"),
        blog_admin_post_edit_page_template(),
    )?;

    Ok(())
}

pub(super) fn blog_cargo_toml(context: &AppTemplateContext) -> String {
    format!(
        r#"[package]
name = "mod-blog"
version.workspace = true
edition.workspace = true

[dependencies]
rwfw-core = {}
rwfw-shared = {}
rwfw-macros = {}
axum = {{ workspace = true }}
async-trait = {{ workspace = true }}
inventory = {{ workspace = true }}
serde = {{ workspace = true }}
serde_json = {{ workspace = true }}
sea-orm = {{ workspace = true }}
chrono = {{ workspace = true }}
tracing = {{ workspace = true }}
anyhow = {{ workspace = true }}
uuid = {{ workspace = true }}
validator = {{ version = "0.20", features = ["derive"] }}
"#,
        context.rwfw_core_dep, context.rwfw_shared_dep, context.rwfw_macros_dep
    )
}

pub(super) fn app_lib_rs(context: &AppTemplateContext) -> String {
    r#"use axum::response::Redirect;
use axum::Router;
use rwfw_core::config::AppConfig;
use rwfw_core::module::{Module, ModuleRegistration};

// Force linker to include module crates so inventory can discover them.
extern crate mod_auth;
extern crate __EXAMPLE_CRATE_IDENT__;
extern crate mod_home;

pub fn registered_modules() -> Vec<Box<dyn Module>> {
    inventory::iter::<ModuleRegistration>
        .into_iter()
        .map(|reg| {
            tracing::info!(module = %reg.name, "Discovered module");
            reg.create()
        })
        .collect()
}

/// The app: its router and its state. `main.rs` hands it to `rwfw_core::process::run`, which
/// serves it and runs the job worker as the role says (`rwfw docs jobs`).
pub async fn build_app(config: AppConfig) -> anyhow::Result<rwfw_core::app::App> {
    let mut app_builder = rwfw_core::app::RwfwApp::new(config)
        .web_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web"));

    for module in registered_modules() {
        app_builder = app_builder.module(module);
    }

    Ok(app_builder
        .build_app()
        .await?
        .map_router(|router| router.route("/", axum::routing::get(root_redirect))))
}

/// The router alone, for the tests (`TestApp`).
pub async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
    build_app(config).await?.into_router()
}

async fn root_redirect() -> Redirect {
    Redirect::to("__ROOT_PATH__")
}

pub async fn run_migrations(
    config: &AppConfig,
) -> anyhow::Result<rwfw_core::migration::MigrationReport> {
    let db = rwfw_core::db::connect(config).await?;
    let modules = registered_modules();
    rwfw_core::migration::run_pending_migrations(&db, &modules).await
}
"#
    .replace(
        "__EXAMPLE_CRATE_IDENT__",
        context.example.module_crate_ident(),
    )
    .replace("__ROOT_PATH__", context.example.root_path())
}

pub(super) fn app_main_rs(context: &AppTemplateContext) -> String {
    app_main_template().replace("__APP_CRATE_IDENT__", &context.app_crate_ident)
}

pub(super) fn app_main_template() -> &'static str {
    r#"//! The app's process: with no argument it serves HTTP and runs the jobs (role `all`);
//! `web` and `worker` split them, and `__rwfw <command>` runs `rwfw migrate`, `rwfw jobs ..`
//! and the others. `rwfw docs jobs` has the roles and the shutdown.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rwfw_core::process::run(
        rwfw_core::process::Entry::new(__APP_CRATE_IDENT__::build_app)
            .migrations(__APP_CRATE_IDENT__::run_migrations)
            .modules(__APP_CRATE_IDENT__::registered_modules),
    )
    .await
}
"#
}

pub(super) fn home_lib_rs() -> String {
    r#"pub mod migrations;

use axum::Router;
use rwfw_core::app::AppState;
use rwfw_core::module::{Module, ModuleRegistration, NavItem};

#[rwfw_macros::rwfw_routes("src/routes")]
pub struct HomeRoutes;

pub struct HomeModule;

impl HomeModule {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl Module for HomeModule {
    fn name(&self) -> &str {
        "home"
    }

    fn routes(&self) -> Router<AppState> {
        HomeRoutes::generated_routes()
    }

    fn migrations(&self) -> Vec<rwfw_core::migration::Migration> {
        migrations::migrations()
    }

    fn nav_items(&self) -> Vec<NavItem> {
        vec![NavItem {
            label: "Home".to_string(),
            href: "/home".to_string(),
            icon: Some("home".to_string()),
        }]
    }

    fn web_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web"))
    }
}

inventory::submit! {
    ModuleRegistration::new("home", || Box::new(HomeModule::new()))
}
"#
    .to_string()
}

pub(super) fn migrations_mod_rs() -> String {
    r#"use rwfw_core::migration::Migration;

pub fn migrations() -> Vec<Migration> {
    vec![
    ]
}
"#
    .to_string()
}

pub(super) fn home_index_route_rs() -> String {
    r#"use axum::response::Response;
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(v: View) -> Response {
    v.render("home/index", serde_json::json!({}))
}
"#
    .to_string()
}

pub(super) fn home_index_page_template() -> &'static str {
    r#"{% extends "layouts/app.html.j2" %}
{% block title %}{{ t("home.index.title") }}{% endblock %}
{% block content %}
<div class="max-w-3xl mx-auto px-6">
  <header class="pt-20 pb-16 border-b border-stone-200">
    <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 mb-6">{{ t("home.index.eyebrow") }}</p>
    <h1 class="font-serif text-5xl sm:text-6xl leading-[1.05] tracking-tight text-stone-900">{{ t("home.index.title") }}</h1>
    <p class="mt-8 text-lg leading-relaxed text-stone-600 max-w-2xl">{{ t("home.index.description") }}</p>
  </header>

  <div class="grid grid-cols-1 sm:grid-cols-2 gap-x-12 gap-y-12 py-16">
    <section>
      <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 mb-3">{{ t("home.index.modules_title") }}</p>
      <p class="text-stone-600 leading-relaxed">{{ t("home.index.modules_text") }}</p>
    </section>
    <section>
      <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 mb-3">{{ t("home.index.hotwire_title") }}</p>
      <p class="text-stone-600 leading-relaxed">{{ t("home.index.hotwire_text") }}</p>
    </section>
    <section>
      <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 mb-3">{{ t("home.index.streams_title") }}</p>
      <p class="text-stone-600 leading-relaxed">{{ t("home.index.streams_text") }}</p>
    </section>
    <section>
      <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 mb-3">{{ t("home.index.binary_title") }}</p>
      <p class="text-stone-600 leading-relaxed">{{ t("home.index.binary_text") }}</p>
    </section>
  </div>
</div>
{% endblock %}
"#
}

pub(super) fn home_locale_en() -> &'static str {
    r#"# The texts of the home module in English, the default of `app.locale`.
home:
  index:
    title: "Welcome to RWFW"
    description: "A modular Rust web framework — Hotwire + MiniJinja, zero npm"
    eyebrow: "Dispatches &amp; long reads"
    modules_title: "Modular architecture"
    modules_text: "Each module is self-contained with its own routes, models, and templates."
    hotwire_title: "Hotwire + MiniJinja"
    hotwire_text: "Server-rendered HTML with Turbo navigation — no hydration, no npm."
    streams_title: "Turbo Streams"
    streams_text: "Real-time partial updates over SSE/WebSocket without a JS framework."
    binary_title: "Single binary deploy"
    binary_text: "All assets embedded in one Rust binary for simple deployment."
"#
}

pub(super) fn home_locale_pt_br() -> &'static str {
    r#"# The texts of the home module in Brazilian Portuguese: the same keys as en.yaml.
home:
  index:
    title: "Boas-vindas ao RWFW"
    description: "Um framework web modular em Rust: Hotwire + MiniJinja, zero npm"
    eyebrow: "Notas &amp; leituras longas"
    modules_title: "Arquitetura modular"
    modules_text: "Cada módulo é independente, com as próprias rotas, models e templates."
    hotwire_title: "Hotwire + MiniJinja"
    hotwire_text: "HTML renderizado no servidor, com navegação do Turbo: sem hidratação, sem npm."
    streams_title: "Turbo Streams"
    streams_text: "Atualizações parciais em tempo real por SSE/WebSocket, sem framework JS."
    binary_title: "Deploy em um único binário"
    binary_text: "Todos os assets embutidos em um binário Rust, para um deploy simples."
"#
}

pub(super) fn blog_lib_rs() -> String {
    r#"pub mod migrations;
pub mod models;
pub mod repositories;
pub mod use_cases;

use axum::Router;
use rwfw_core::app::AppState;
use rwfw_core::auth::Permission;
use rwfw_core::module::{Module, ModuleRegistration, NavItem};

#[rwfw_macros::rwfw_routes("src/routes")]
pub struct BlogRoutes;

pub struct BlogModule;

impl BlogModule {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl Module for BlogModule {
    fn name(&self) -> &str {
        "blog"
    }

    fn routes(&self) -> Router<AppState> {
        BlogRoutes::generated_routes()
    }

    fn migrations(&self) -> Vec<rwfw_core::migration::Migration> {
        migrations::migrations()
    }

    fn permissions(&self) -> Vec<Permission> {
        vec![Permission::new("blog.posts.manage", "Manage blog posts")]
    }

    fn nav_items(&self) -> Vec<NavItem> {
        vec![
            NavItem {
                label: "Blog".to_string(),
                href: rwfw_macros::route!("/blog"),
                icon: Some("newspaper".to_string()),
            },
            NavItem {
                label: "Blog Admin".to_string(),
                href: rwfw_macros::route!("/blog/admin/posts"),
                icon: Some("edit".to_string()),
            },
        ]
    }

    fn web_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web"))
    }
}

inventory::submit! {
    ModuleRegistration::new("blog", || Box::new(BlogModule::new()))
}
"#
    .to_string()
}

pub(super) fn blog_migrations_mod_rs() -> String {
    r#"use rwfw_core::migration::Migration;

pub fn migrations() -> Vec<Migration> {
    vec![
        Migration::with_sqlite(
            "20260101000000",
            "create_posts_table",
            include_str!("20260101000000_create_posts_table.sql"),
            include_str!("20260101000000_create_posts_table.sqlite.sql"),
        )
        .down(include_str!("20260101000000_create_posts_table.down.sql")),
    ]
}
"#
    .to_string()
}

pub(super) fn blog_create_posts_table_sql() -> String {
    r#"CREATE TABLE IF NOT EXISTS blog_posts (
    id SERIAL PRIMARY KEY,
    title VARCHAR(255) NOT NULL,
    slug VARCHAR(255) NOT NULL UNIQUE,
    excerpt TEXT NOT NULL,
    body TEXT NOT NULL,
    cover_image_url VARCHAR(500),
    status VARCHAR(32) NOT NULL DEFAULT 'draft',
    published_at TIMESTAMPTZ,
    author_id UUID,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_blog_posts_status_published_at
    ON blog_posts (status, published_at DESC);

INSERT INTO blog_posts
    (title, slug, excerpt, body, cover_image_url, status, published_at, author_id, created_at, updated_at)
VALUES
    (
        'Building Rails-like conventions in Rust',
        'building-rails-like-conventions-in-rust',
        'A practical look at modules, migrations, routing and generated CRUD in RWFW.',
        'RWFW starts from the idea that internal software should be boring in the right places. Modules own their routes, migrations and UI, while the app crate only composes them. That keeps the framework explicit without forcing every team to rewrite the same glue.',
        'https://images.unsplash.com/photo-1515879218367-8466d910aaa4?auto=format&fit=crop&w=1200&q=80',
        'published',
        NOW() - INTERVAL '3 days',
        NULL,
        NOW() - INTERVAL '3 days',
        NOW() - INTERVAL '3 days'
    ),
    (
        'Why migrations belong to modules',
        'why-migrations-belong-to-modules',
        'Module-owned migrations make feature boundaries visible and distributable.',
        'A module should be able to explain the data it owns. Keeping migrations close to module code makes generated applications easier to inspect, copy and evolve. RWFW still keeps a central migration ledger so execution stays predictable.',
        'https://images.unsplash.com/photo-1451187580459-43490279c0fa?auto=format&fit=crop&w=1200&q=80',
        'published',
        NOW() - INTERVAL '1 day',
        NULL,
        NOW() - INTERVAL '1 day',
        NOW() - INTERVAL '1 day'
    )
ON CONFLICT (slug) DO NOTHING;
"#
    .to_string()
}

pub(super) fn blog_create_posts_table_sqlite_sql() -> String {
    r#"CREATE TABLE IF NOT EXISTS blog_posts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    excerpt TEXT NOT NULL,
    body TEXT NOT NULL,
    cover_image_url TEXT,
    status TEXT NOT NULL DEFAULT 'draft',
    published_at TEXT,
    author_id TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now'))
);

CREATE INDEX IF NOT EXISTS idx_blog_posts_status_published_at
    ON blog_posts (status, published_at DESC);

INSERT INTO blog_posts
    (title, slug, excerpt, body, cover_image_url, status, published_at, author_id, created_at, updated_at)
VALUES
    (
        'Building Rails-like conventions in Rust',
        'building-rails-like-conventions-in-rust',
        'A practical look at modules, migrations, routing and generated CRUD in RWFW.',
        'RWFW starts from the idea that internal software should be boring in the right places. Modules own their routes, migrations and UI, while the app crate only composes them. That keeps the framework explicit without forcing every team to rewrite the same glue.',
        'https://images.unsplash.com/photo-1515879218367-8466d910aaa4?auto=format&fit=crop&w=1200&q=80',
        'published',
        strftime('%Y-%m-%dT%H:%M:%f+00:00','now','-3 days'),
        NULL,
        strftime('%Y-%m-%dT%H:%M:%f+00:00','now','-3 days'),
        strftime('%Y-%m-%dT%H:%M:%f+00:00','now','-3 days')
    ),
    (
        'Why migrations belong to modules',
        'why-migrations-belong-to-modules',
        'Module-owned migrations make feature boundaries visible and distributable.',
        'A module should be able to explain the data it owns. Keeping migrations close to module code makes generated applications easier to inspect, copy and evolve. RWFW still keeps a central migration ledger so execution stays predictable.',
        'https://images.unsplash.com/photo-1451187580459-43490279c0fa?auto=format&fit=crop&w=1200&q=80',
        'published',
        strftime('%Y-%m-%dT%H:%M:%f+00:00','now','-1 days'),
        NULL,
        strftime('%Y-%m-%dT%H:%M:%f+00:00','now','-1 days'),
        strftime('%Y-%m-%dT%H:%M:%f+00:00','now','-1 days')
    )
ON CONFLICT (slug) DO NOTHING;
"#
    .to_string()
}

pub(super) fn blog_models_mod_rs() -> String {
    r#"pub mod post;

pub use post::Post;
"#
    .to_string()
}

pub(super) fn blog_post_model_rs() -> String {
    r#"use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "blog_posts")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub title: String,
    pub slug: String,
    #[sea_orm(column_type = "Text")]
    pub excerpt: String,
    #[sea_orm(column_type = "Text")]
    pub body: String,
    pub cover_image_url: Option<String>,
    pub status: String,
    pub published_at: Option<DateTimeWithTimeZone>,
    pub author_id: Option<Uuid>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

pub type Post = Model;
"#
    .to_string()
}

pub(super) fn blog_repositories_mod_rs() -> String {
    r#"pub mod post_repo;
"#
    .to_string()
}

pub(super) fn blog_post_repository_rs() -> String {
    r#"use crate::models::post::{self, ActiveModel, Column, Entity as PostEntity};
use sea_orm::*;

pub struct PostRepository {
    db: DatabaseConnection,
}

#[derive(Debug)]
pub struct SavePost {
    pub title: String,
    pub slug: String,
    pub excerpt: String,
    pub body: String,
    pub cover_image_url: Option<String>,
    pub status: String,
    pub published_at: Option<chrono::DateTime<chrono::FixedOffset>>,
    pub author_id: Option<uuid::Uuid>,
}

impl PostRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    pub async fn find_published(&self) -> anyhow::Result<Vec<post::Model>> {
        Ok(PostEntity::find()
            .filter(Column::Status.eq("published"))
            .order_by_desc(Column::PublishedAt)
            .all(&self.db)
            .await?)
    }

    pub async fn find_all_for_admin(&self) -> anyhow::Result<Vec<post::Model>> {
        Ok(PostEntity::find()
            .order_by_desc(Column::UpdatedAt)
            .all(&self.db)
            .await?)
    }

    pub async fn find_by_id(&self, id: i32) -> anyhow::Result<Option<post::Model>> {
        Ok(PostEntity::find_by_id(id).one(&self.db).await?)
    }

    pub async fn find_published_by_slug(&self, slug: &str) -> anyhow::Result<Option<post::Model>> {
        Ok(PostEntity::find()
            .filter(Column::Slug.eq(slug))
            .filter(Column::Status.eq("published"))
            .one(&self.db)
            .await?)
    }

    pub async fn slug_exists(&self, slug: &str, except_id: Option<i32>) -> anyhow::Result<bool> {
        let mut query = PostEntity::find().filter(Column::Slug.eq(slug));
        if let Some(id) = except_id {
            query = query.filter(Column::Id.ne(id));
        }
        Ok(query.one(&self.db).await?.is_some())
    }

    pub async fn create(&self, data: SavePost) -> anyhow::Result<post::Model> {
        let now = rwfw_core::clock::now().fixed_offset();
        let model = ActiveModel {
            title: Set(data.title),
            slug: Set(data.slug),
            excerpt: Set(data.excerpt),
            body: Set(data.body),
            cover_image_url: Set(data.cover_image_url),
            status: Set(data.status),
            published_at: Set(data.published_at),
            author_id: Set(data.author_id),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        };
        Ok(model.insert(&self.db).await?)
    }

    pub async fn update(&self, id: i32, data: SavePost) -> anyhow::Result<post::Model> {
        let post = PostEntity::find_by_id(id)
            .one(&self.db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Post not found"))?;

        let mut active: ActiveModel = post.into();
        active.title = Set(data.title);
        active.slug = Set(data.slug);
        active.excerpt = Set(data.excerpt);
        active.body = Set(data.body);
        active.cover_image_url = Set(data.cover_image_url);
        active.status = Set(data.status);
        active.published_at = Set(data.published_at);
        active.author_id = Set(data.author_id);
        active.updated_at = Set(rwfw_core::clock::now().fixed_offset());
        Ok(active.update(&self.db).await?)
    }

    pub async fn delete(&self, id: i32) -> anyhow::Result<()> {
        PostEntity::delete_by_id(id).exec(&self.db).await?;
        Ok(())
    }
}
"#
    .to_string()
}

pub(super) fn blog_use_cases_mod_rs() -> String {
    r#"pub mod save_post;
"#
    .to_string()
}

pub(super) fn blog_save_post_use_case_rs() -> String {
    r#"use crate::models::post;
use crate::repositories::post_repo::{PostRepository, SavePost};
use rwfw_core::error::AppError;
use serde::Deserialize;
use std::collections::HashMap;

/// The post form of the admin. `#[input]` checks `blog.posts.manage` before the handler runs.
/// The rules live in `SavePostUseCase::prepare`, which also looks the slug up in the
/// database; its `AppError::Validation` sends the form back to its page like a rule here would.
#[rwfw_macros::input(authorize = can("blog.posts.manage"))]
#[derive(Debug, Deserialize, validator::Validate)]
pub struct SavePostInput {
    pub title: String,
    #[serde(default)]
    pub slug: Option<String>,
    pub excerpt: String,
    pub body: String,
    #[serde(default)]
    pub cover_image_url: Option<String>,
    #[serde(default = "default_status")]
    pub status: String,
}

fn default_status() -> String {
    "draft".to_string()
}

pub struct SavePostUseCase;

impl SavePostUseCase {
    pub async fn create(
        &self,
        repo: &PostRepository,
        author_id: uuid::Uuid,
        input: SavePostInput,
    ) -> Result<post::Model, AppError> {
        let data = self.prepare(repo, None, Some(author_id), input, None).await?;
        repo.create(data).await.map_err(AppError::Internal)
    }

    pub async fn update(
        &self,
        repo: &PostRepository,
        id: i32,
        author_id: uuid::Uuid,
        input: SavePostInput,
    ) -> Result<post::Model, AppError> {
        let existing = repo
            .find_by_id(id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound(format!("Post not found: {id}")))?;
        let data = self
            .prepare(repo, Some(id), Some(author_id), input, Some(&existing))
            .await?;
        repo.update(id, data).await.map_err(AppError::Internal)
    }

    async fn prepare(
        &self,
        repo: &PostRepository,
        id: Option<i32>,
        author_id: Option<uuid::Uuid>,
        input: SavePostInput,
        existing: Option<&post::Model>,
    ) -> Result<SavePost, AppError> {
        let title = input.title.trim().to_string();
        let excerpt = input.excerpt.trim().to_string();
        let body = input.body.trim().to_string();
        let cover_image_url = input
            .cover_image_url
            .and_then(|value| optional_string(value.trim()));
        let status = match input.status.as_str() {
            "draft" | "published" => input.status,
            _ => "draft".to_string(),
        };

        let mut errors = HashMap::new();
        if title.is_empty() {
            errors.insert("title".to_string(), vec!["Title is required".to_string()]);
        }
        if excerpt.is_empty() {
            errors.insert("excerpt".to_string(), vec!["Excerpt is required".to_string()]);
        }
        if body.len() < 20 {
            errors.insert(
                "body".to_string(),
                vec!["Body must be at least 20 characters".to_string()],
            );
        }
        if !errors.is_empty() {
            return Err(AppError::Validation(errors));
        }

        let base_slug = input
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(slugify)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| slugify(&title));
        let slug = unique_slug(repo, &base_slug, id).await?;
        let published_at = if status == "published" {
            existing
                .and_then(|post| post.published_at)
                .or_else(|| Some(rwfw_core::clock::now().fixed_offset()))
        } else {
            None
        };

        Ok(SavePost {
            title,
            slug,
            excerpt,
            body,
            cover_image_url,
            status,
            published_at,
            author_id: author_id.or_else(|| existing.and_then(|post| post.author_id)),
        })
    }
}

async fn unique_slug(
    repo: &PostRepository,
    base: &str,
    except_id: Option<i32>,
) -> Result<String, AppError> {
    let base = if base.is_empty() { "post" } else { base };
    let mut slug = base.to_string();
    let mut suffix = 2;

    while repo
        .slug_exists(&slug, except_id)
        .await
        .map_err(AppError::Internal)?
    {
        slug = format!("{base}-{suffix}");
        suffix += 1;
    }

    Ok(slug)
}

fn slugify(value: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;

    for ch in value.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }

    slug.trim_matches('-').to_string()
}

fn optional_string(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}
"#
    .to_string()
}

pub(super) fn blog_index_route_rs() -> String {
    r#"use crate::repositories::post_repo::PostRepository;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(State(state): State<AppState>, v: View) -> Response {
    let repo = PostRepository::new(state.db.clone());
    let posts = match repo.find_published().await {
        Ok(posts) => posts,
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render(
        "blog/index",
        serde_json::json!({
            "posts": posts,
        }),
    )
}
"#
    .to_string()
}

pub(super) fn blog_posts_index_route_rs() -> String {
    r#"use crate::repositories::post_repo::PostRepository;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(State(state): State<AppState>, v: View) -> Response {
    let repo = PostRepository::new(state.db.clone());
    match repo.find_published().await {
        Ok(posts) => v.render(
            "blog/posts/index",
            serde_json::json!({
                "posts": posts,
            }),
        ),
        Err(error) => AppError::Internal(error).into_response(),
    }
}
"#
    .to_string()
}

pub(super) fn blog_post_show_route_rs() -> String {
    r#"use crate::repositories::post_repo::PostRepository;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(
    State(state): State<AppState>,
    v: View,
    Path(slug): Path<String>,
) -> Response {
    let repo = PostRepository::new(state.db.clone());
    let post = match repo.find_published_by_slug(&slug).await {
        Ok(Some(post)) => post,
        Ok(None) => return AppError::NotFound(format!("Post not found: {slug}")).into_response(),
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render(
        "blog/posts/show",
        serde_json::json!({
            "post": post,
        }),
    )
}
"#
    .to_string()
}

pub(super) fn blog_admin_posts_index_route_rs() -> String {
    r#"use crate::repositories::post_repo::PostRepository;
use crate::use_cases::save_post::{SavePostInput, SavePostUseCase};
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use rwfw_macros::route;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

async fn get(State(state): State<AppState>, user: CurrentUser, v: View) -> Response {
    if !user.can("blog.posts.manage") {
        return AppError::Forbidden("Missing permission: blog.posts.manage".into()).into_response();
    }

    let repo = PostRepository::new(state.db.clone());
    let posts = match repo.find_all_for_admin().await {
        Ok(posts) => posts,
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render(
        "blog/admin/posts/index",
        serde_json::json!({
            "posts": posts,
        }),
    )
}

// `SavePostInput` has already checked `blog.posts.manage`; a form with errors goes back to
// the new post page with `errors` and `old`.
async fn post(
    State(state): State<AppState>,
    user: CurrentUser,
    input: SavePostInput,
) -> Result<Response, AppError> {
    let repo = PostRepository::new(state.db.clone());
    let post = SavePostUseCase.create(&repo, user.id, input).await?;
    Ok(Redirect::to(&route!("/blog/admin/posts/{id}/edit", id = post.id)).into_response())
}
"#
    .to_string()
}

pub(super) fn blog_admin_posts_new_route_rs() -> String {
    r#"use axum::response::{IntoResponse, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(user: CurrentUser, v: View) -> Response {
    if !user.can("blog.posts.manage") {
        return AppError::Forbidden("Missing permission: blog.posts.manage".into()).into_response();
    }

    v.render(
        "blog/admin/posts/new",
        serde_json::json!({
            "post": serde_json::Value::Null,
        }),
    )
}
"#
    .to_string()
}

pub(super) fn blog_admin_post_item_route_rs() -> String {
    r#"use crate::repositories::post_repo::PostRepository;
use crate::use_cases::save_post::{SavePostInput, SavePostUseCase};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_macros::route;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::put(put).delete(delete)
}

async fn delete(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<i32>,
) -> Response {
    if !user.can("blog.posts.manage") {
        return AppError::Forbidden("Missing permission: blog.posts.manage".into()).into_response();
    }

    let repo = PostRepository::new(state.db.clone());
    match repo.delete(id).await {
        Ok(()) => Redirect::to(&route!("/blog/admin/posts")).into_response(),
        Err(error) => AppError::Internal(error).into_response(),
    }
}

// The edit form posts with `_method=put` (`rwfw_core::method_override`). `SavePostInput` has
// already checked `blog.posts.manage`; a form with errors goes back to the edit page.
async fn put(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<i32>,
    input: SavePostInput,
) -> Result<Response, AppError> {
    let repo = PostRepository::new(state.db.clone());
    let post = SavePostUseCase.update(&repo, id, user.id, input).await?;
    Ok(Redirect::to(&route!("/blog/admin/posts/{id}/edit", id = post.id)).into_response())
}
"#
    .to_string()
}

pub(super) fn blog_admin_post_edit_route_rs() -> String {
    r#"use crate::repositories::post_repo::PostRepository;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(
    State(state): State<AppState>,
    user: CurrentUser,
    v: View,
    Path(id): Path<i32>,
) -> Response {
    if !user.can("blog.posts.manage") {
        return AppError::Forbidden("Missing permission: blog.posts.manage".into()).into_response();
    }

    let repo = PostRepository::new(state.db.clone());
    let post = match repo.find_by_id(id).await {
        Ok(Some(post)) => post,
        Ok(None) => return AppError::NotFound(format!("Post not found: {id}")).into_response(),
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render(
        "blog/admin/posts/edit",
        serde_json::json!({
            "post": post,
        }),
    )
}
"#
    .to_string()
}

pub(super) fn blog_index_page_template() -> String {
    r#"{% extends "layouts/reading.html.j2" %}
{% block title %}Blog{% endblock %}
{% block content %}
{% if posts | length > 0 and posts[0].cover_image_url %}
<a href="{{ route('/blog/posts/{slug}', slug=posts[0].slug) }}" class="group relative block h-[60vh] w-full overflow-hidden">
  <img src="{{ posts[0].cover_image_url }}" alt="" class="absolute inset-0 h-full w-full object-cover transition-transform duration-700 group-hover:scale-105">
  <div class="absolute inset-0 bg-gradient-to-t from-stone-900/85 via-stone-900/30 to-transparent"></div>
  <div class="absolute inset-x-0 bottom-0">
    <div class="max-w-3xl mx-auto px-6 pb-14">
      <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-300 mb-4">{{ posts[0].published_at | default(posts[0].created_at) }}</p>
      <h2 class="font-serif text-4xl sm:text-5xl leading-[1.05] tracking-tight text-white">{{ posts[0].title }}</h2>
      <p class="mt-4 max-w-2xl text-lg leading-relaxed text-stone-200">{{ posts[0].excerpt }}</p>
    </div>
  </div>
</a>
{% endif %}

<div class="max-w-3xl mx-auto px-6">
  <div class="flex items-end justify-between pt-16 pb-10 border-b border-stone-200">
    <h1 class="font-serif text-4xl sm:text-5xl tracking-tight text-stone-900">The Journal</h1>
    {% if auth and auth.user %}
    <a href="{{ route('/blog/admin/posts') }}" class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 hover:text-indigo-800">Manage posts</a>
    {% endif %}
  </div>

  {% if posts | length == 0 %}
    <p class="py-16 text-stone-400 text-lg">No published posts yet.</p>
  {% else %}
    <div class="divide-y divide-stone-200">
      {% for post in posts %}
      <article class="py-12">
        <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 mb-4">{{ post.published_at | default(post.created_at) }}</p>
        <a href="{{ route('/blog/posts/{slug}', slug=post.slug) }}" class="group block">
          <h2 class="font-serif text-2xl sm:text-3xl leading-snug tracking-tight text-stone-900 group-hover:text-indigo-700 transition-colors">{{ post.title }}</h2>
        </a>
        <p class="mt-3 text-stone-600 leading-relaxed">{{ post.excerpt }}</p>
      </article>
      {% endfor %}
    </div>
  {% endif %}
</div>
{% endblock %}
"#
    .to_string()
}

pub(super) fn blog_posts_index_page_template() -> String {
    r#"{% extends "layouts/reading.html.j2" %}
{% block title %}Posts{% endblock %}
{% block content %}
<div class="max-w-3xl mx-auto px-6">
  <div class="flex items-end justify-between pt-16 pb-10 border-b border-stone-200">
    <h1 class="font-serif text-4xl sm:text-5xl tracking-tight text-stone-900">All Posts</h1>
    {% if auth and auth.user %}
    <a href="{{ route('/blog/admin/posts/new') }}" class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 hover:text-indigo-800">New post</a>
    {% endif %}
  </div>

  {% if posts | length == 0 %}
    <p class="py-16 text-stone-400 text-lg">No posts yet.</p>
  {% else %}
    <div class="divide-y divide-stone-200">
      {% for post in posts %}
      <article class="py-12">
        <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 mb-4">{{ post.published_at | default(post.created_at) }}</p>
        <a href="{{ route('/blog/posts/{slug}', slug=post.slug) }}" class="group block">
          <h2 class="font-serif text-2xl sm:text-3xl leading-snug tracking-tight text-stone-900 group-hover:text-indigo-700 transition-colors">{{ post.title }}</h2>
        </a>
        <p class="mt-3 text-stone-600 leading-relaxed">{{ post.excerpt }}</p>
      </article>
      {% endfor %}
    </div>
  {% endif %}
</div>
{% endblock %}
"#
    .to_string()
}

pub(super) fn blog_post_show_page_template() -> String {
    r#"{% extends "layouts/reading.html.j2" %}
{% block title %}{{ post.title }}{% endblock %}
{% block content %}
<article class="max-w-2xl mx-auto px-6 pt-16 pb-24">
  <div class="mb-10">
    <a href="{{ route('/blog/posts') }}" class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 hover:text-indigo-800">&larr; Back to posts</a>
  </div>

  <header class="text-center">
    <p class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 mb-6">{{ post.published_at | default(post.created_at) }}</p>
    <h1 class="font-serif text-4xl sm:text-5xl leading-[1.08] tracking-tight text-stone-900">{{ post.title }}</h1>
    <p class="mt-6 text-lg leading-relaxed text-stone-600">{{ post.excerpt }}</p>
  </header>

  {% if post.cover_image_url %}
  <img src="{{ post.cover_image_url }}" alt="" class="mt-12 w-full object-cover">
  {% endif %}

  <div class="prose prose-stone max-w-none mt-12 font-serif text-lg leading-relaxed text-stone-800">
    <p>{{ post.body }}</p>
  </div>

  {% if auth and auth.user %}
  <div class="mt-16 pt-8 border-t border-stone-200 text-center">
    <a href="{{ route('/blog/admin/posts/{id}/edit', id=post.id) }}" class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 hover:text-indigo-800">Edit this post</a>
  </div>
  {% endif %}
</article>
{% endblock %}
"#
    .to_string()
}

pub(super) fn blog_admin_posts_index_page_template() -> String {
    r#"{% extends "layouts/app.html.j2" %}
{% block title %}Manage Posts{% endblock %}
{% block content %}
<div class="max-w-4xl">
  <div class="flex justify-between items-center mb-8">
    <div>
      <h1 class="font-serif text-3xl tracking-tight text-stone-900">Manage Posts</h1>
      <p class="mt-1 text-sm text-stone-500">Drafts, publishing, and editing.</p>
    </div>
    <a href="{{ route('/blog/admin/posts/new') }}" class="inline-flex items-center rounded-md bg-indigo-700 px-4 py-2 text-sm font-medium text-white shadow-sm hover:bg-indigo-800">New Post</a>
  </div>

  {% if posts | length == 0 %}
    <div class="rounded-lg border border-dashed border-stone-300 bg-white px-6 py-16 text-center">
      <p class="text-stone-500">No posts yet. Create the first one.</p>
    </div>
  {% else %}
  <div class="overflow-hidden rounded-lg border border-stone-200 bg-white">
    <table class="min-w-full divide-y divide-stone-200">
      <thead class="bg-stone-50">
        <tr>
          <th class="px-5 py-3 text-left text-xs font-semibold uppercase tracking-wider text-stone-500">Title</th>
          <th class="px-5 py-3 text-left text-xs font-semibold uppercase tracking-wider text-stone-500">Status</th>
          <th class="px-5 py-3 text-right text-xs font-semibold uppercase tracking-wider text-stone-500">Actions</th>
        </tr>
      </thead>
      <tbody class="divide-y divide-stone-100">
        {% for post in posts %}
        <tr class="hover:bg-stone-50/60">
          <td class="px-5 py-4">
            <a href="{{ route('/blog/admin/posts/{id}/edit', id=post.id) }}" class="font-medium text-stone-900 hover:text-indigo-700">{{ post.title }}</a>
          </td>
          <td class="px-5 py-4">
            {% if post.status == 'published' %}
            <span class="inline-flex items-center rounded-full bg-emerald-50 px-2.5 py-0.5 text-xs font-medium text-emerald-700 ring-1 ring-inset ring-emerald-600/20">Published</span>
            {% else %}
            <span class="inline-flex items-center rounded-full bg-stone-100 px-2.5 py-0.5 text-xs font-medium text-stone-600 ring-1 ring-inset ring-stone-500/20">Draft</span>
            {% endif %}
          </td>
          <td class="px-5 py-4 text-right">
            <a href="{{ route('/blog/admin/posts/{id}/edit', id=post.id) }}" class="text-sm font-medium text-indigo-700 hover:text-indigo-800">Edit</a>
            <form method="post" action="{{ route('/blog/admin/posts/{id}', id=post.id) }}" data-turbo-confirm="Delete this post?" class="ml-4 inline">
              <input type="hidden" name="_csrf" value="{{ csrf_token }}">
              <input type="hidden" name="_method" value="delete">
              <button type="submit" class="text-sm font-medium text-stone-400 hover:text-red-600">Delete</button>
            </form>
          </td>
        </tr>
        {% endfor %}
      </tbody>
    </table>
  </div>
  {% endif %}
</div>
{% endblock %}
"#
    .to_string()
}

pub(super) fn blog_admin_post_form_template() -> String {
    r#"<form method="post" action="{{ action }}" class="rounded-lg border border-stone-200 bg-white p-8 space-y-6">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  {% if method %}<input type="hidden" name="_method" value="{{ method }}">{% endif %}
  <x-field name="title" label="Title" :value="old.title | default(post.title) | default('')" />
  <x-field name="slug" label="Slug (optional)" :value="old.slug | default(post.slug) | default('')" :required="false" />
  <x-field name="excerpt" label="Excerpt" type="textarea" :value="old.excerpt | default(post.excerpt) | default('')" />
  <x-field name="body" label="Body" type="textarea" :value="old.body | default(post.body) | default('')" />
  <x-field name="cover_image_url" label="Cover image URL (optional)" :value="old.cover_image_url | default(post.cover_image_url) | default('')" :required="false" />
  <div>
    <label for="status" class="block text-sm font-medium text-stone-700">Status</label>
    {% set current_status = old.status | default(post.status) | default('draft') %}
    <select id="status" name="status"
            class="mt-1 block w-full rounded-md border border-stone-300 px-3 py-2 shadow-sm focus:border-indigo-500 focus:outline-none focus:ring-1 focus:ring-indigo-500">
      <option value="draft" {{ 'selected' if current_status == 'draft' }}>Draft</option>
      <option value="published" {{ 'selected' if current_status == 'published' }}>Published</option>
    </select>
    {% if errors.status %}<p class="mt-1 text-sm text-red-600">{{ errors.status }}</p>{% endif %}
  </div>
  <div class="flex gap-3 pt-2 border-t border-stone-100">
    <button type="submit" data-turbo-submits-with="Saving..." class="rounded-md bg-indigo-700 px-6 py-2 text-sm font-medium text-white shadow-sm hover:bg-indigo-800 disabled:opacity-50">{{ submit_label }}</button>
    <a href="{{ route('/blog/admin/posts') }}" class="rounded-md border border-stone-300 px-6 py-2 text-sm font-medium text-stone-700 hover:bg-stone-50">Cancel</a>
  </div>
</form>
"#
    .to_string()
}

pub(super) fn blog_admin_post_new_page_template() -> String {
    r#"{% extends "layouts/app.html.j2" %}
{% block title %}New Post{% endblock %}
{% block content %}
<div class="max-w-3xl">
  <div class="mb-6">
    <a href="{{ route('/blog/admin/posts') }}" class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 hover:text-indigo-800">&larr; Back to posts</a>
  </div>
  <h1 class="font-serif text-3xl tracking-tight text-stone-900 mb-8">New Post</h1>
  {% set action = route('/blog/admin/posts') %}
  {% set submit_label = "Create Post" %}
  {% include "blog/admin/posts/_form.html.j2" %}
</div>
{% endblock %}
"#
    .to_string()
}

pub(super) fn blog_admin_post_edit_page_template() -> String {
    r#"{% extends "layouts/app.html.j2" %}
{% block title %}Edit Post{% endblock %}
{% block content %}
<div class="max-w-3xl">
  <div class="mb-6">
    <a href="{{ route('/blog/admin/posts') }}" class="text-xs font-semibold uppercase tracking-[0.2em] text-indigo-700 hover:text-indigo-800">&larr; Back to posts</a>
  </div>
  <h1 class="font-serif text-3xl tracking-tight text-stone-900 mb-8">Edit Post</h1>
  {% set action = route('/blog/admin/posts/{id}', id=post.id) %}
  {% set method = "put" %}
  {% set submit_label = "Save Changes" %}
  {% include "blog/admin/posts/_form.html.j2" %}
</div>
{% endblock %}
"#
    .to_string()
}

// ---------------------------------------------------------------------------
// Ecommerce example (npm-free Hotwire): a `shop` module with products,
// categories, a cookie-backed server-rendered cart, and a fake checkout that
// persists orders. Mirrors the Hotwire blog example: `View` routes,
// `.html.j2` templates extending `layouts/app.html.j2`, and form-based
// mutations with CSRF (`_method` for PUT and DELETE).
// ---------------------------------------------------------------------------
