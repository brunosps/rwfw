# Modules

A module is one crate per feature. It owns its routes, its migrations, its permissions and its templates;
the app crate only composes the modules it links. The examples below come from the `blog` module that
`rwfw new app --example blog` generates.

## Anatomy

```text
crates/modules/blog/
├── Cargo.toml                  # package `mod-blog`, a member of the app workspace
├── src/
│   ├── lib.rs                  # the Module impl and its inventory registration
│   ├── routes/                 # one file per URL (see "Routes")
│   │   ├── index.rs            # /blog
│   │   ├── posts/index.rs      # /blog/posts
│   │   ├── posts/[slug].rs     # /blog/posts/{slug}
│   │   └── admin/posts/[id]/edit.rs
│   ├── migrations/
│   │   ├── mod.rs              # the ordered list of migrations
│   │   ├── 20260101000000_create_posts_table.sql
│   │   └── 20260101000000_create_posts_table.sqlite.sql
│   ├── models/                 # SeaORM entities
│   ├── factories/              # test data, behind the `testing` feature (TESTING.md)
│   ├── repositories/           # queries
│   └── use_cases/              # validation and writes
└── web/templates/              # MiniJinja pages, namespaced by the module name
    ├── index.html.j2           # rendered as "blog/index"
    └── posts/show.html.j2      # rendered as "blog/posts/show"
```

`models/`, `repositories/`, `use_cases/` and `factories/` are a convention that `rwfw generate` follows, not something
the framework requires. Routes, migrations and templates are the parts with rules.

## Registration

`src/lib.rs` implements `rwfw_core::module::Module` and registers a factory with `inventory`:

```rust
#[rwfw_macros::rwfw_routes("src/routes")]
pub struct BlogRoutes;

pub struct BlogModule;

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
        vec![NavItem {
            label: "Blog".to_string(),
            href: "/blog".to_string(),
            icon: Some("newspaper".to_string()),
        }]
    }

    fn web_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web"))
    }
}

inventory::submit! {
    ModuleRegistration::new("blog", || Box::new(BlogModule::new()))
}
```

The name (`"blog"`) sets the module's HTML prefix (`/blog`), its template namespace (`blog/...`) and the
keys of its migrations and permissions. Changing it later orphans the migrations already recorded under the
old name, so pick it once.

The app discovers registered modules at startup (`registered_modules()` in `crates/app/src/lib.rs`). A
module crate only reaches the binary if something references it, which is why the app's `lib.rs` keeps one
line per module:

```rust
extern crate mod_blog;
```

Without that line the linker may drop the crate: the app still compiles, but the module's pages answer 404
and its migrations never run.

Optional methods:

- `api_routes()` returns a JSON router mounted at `api_prefix()`, which defaults to `/api/<name>`. Override
  `api_prefix()` to version an API (`/api/v1`); it must start with `/api/`, because that prefix is what
  exempts API calls from the CSRF check, and two modules cannot share one.
- `nav_items()` feeds the navigation the app layout renders.

## Routes

Routes come from the files under `src/routes/`. The `rwfw_routes` macro walks that folder at compile time
and nests everything under the module prefix:

| File | URL |
|---|---|
| `routes/index.rs` | `/blog` |
| `routes/posts/index.rs` | `/blog/posts` |
| `routes/posts/[slug].rs` | `/blog/posts/{slug}` |
| `routes/admin/posts/[id].rs` | `/blog/admin/posts/{id}` |
| `routes/admin/posts/[id]/edit.rs` | `/blog/admin/posts/{id}/edit` |
| `routes/docs/[...path].rs` | `/blog/docs/{*path}` (catch-all) |

`mod.rs` files are skipped. Each route file exposes one function that returns the axum `MethodRouter` for
its URL, so the methods a URL accepts are all in one place:

```rust
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(State(state): State<AppState>, v: View, Path(slug): Path<String>) -> Response {
    let repo = PostRepository::new(state.db.clone());
    let post = match repo.find_published_by_slug(&slug).await {
        Ok(Some(post)) => post,
        Ok(None) => return AppError::NotFound(format!("Post not found: {slug}")).into_response(),
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render("blog/posts/show", serde_json::json!({ "post": post }))
}
```

Several methods chain on the same router: `routing::get(get).put(put).delete(delete)`. HTML forms only send
GET and POST; a form reaches `.put(..)`, `.patch(..)` or `.delete(..)` with a hidden `_method` field
([FRONTEND.md](FRONTEND.md), "PUT, PATCH and DELETE from a form"). The generated edit page posts
`_method=put` to the resource URL, and its delete button is a form with `_method=delete`.

Extractors you will see in route files:

- `State(state): State<AppState>`: `state.db` is the SeaORM connection.
- `v: View`: renders a template (`v.render(name, data)`, `v.render_status(status, name, data)`). The
  page guide is `rwfw docs frontend`.
- `user: CurrentUser`: the signed-in user; requests without a session are sent to the login page. See
  `rwfw docs auth`.
- `input: CreatePostInput`: a struct marked `#[rwfw_macros::input(authorize = ..)]`, which authorizes,
  reads, validates and checks (`check = ..`) the form or JSON body before the handler runs; it goes last.
  It also answers live validation, without running the handler. See "Forms & validation" in
  `rwfw docs frontend`.
- `Path(..)`, `Query(..)`: the usual axum extractors.

The macro reads the folder when the crate compiles. A route file that is only added, with no other change
in the crate, may not trigger a rebuild; if a new page answers 404, touch the module's `src/lib.rs`.

**Linking to a route.** The URL in the table is the route's name: `route('/blog/posts/{slug}',
slug=post.slug)` in a template, `route!("/blog/posts/{slug}", slug = post.slug)` in Rust (`rwfw-macros`). The
app checks every one at boot, so renaming a route file stops the boot with the links to fix
([FRONTEND.md](FRONTEND.md), "Links and redirects").

**Routes written by hand.** A module can return a router built by hand from `routes()` or `api_routes()`.
Wrap each path in `rwfw_core::routes::declare` so `route()` and `route!` can link to it:

```rust
use rwfw_core::routes::declare;

fn routes(&self) -> Router<AppState> {
    Router::new()
        .route(declare("/counter"), get(counter))
        .route(declare("/refresh"), get(refresh).post(add_one))
}
```

`declare` returns the path it is given, relative to where the router is mounted (`/demo/counter` here). It
does not see a `.nest(..)` inside `routes()`: a route in a nested router is recorded without the nest
prefix. Mount those routes on the module's router itself, or link to them by hand.

## Migrations

Each module owns its SQL. A migration is one file per backend, listed in `src/migrations/mod.rs`:

```rust
use rwfw_core::migration::Migration;

pub fn migrations() -> Vec<Migration> {
    vec![
        Migration::with_sqlite(
            "20260101000000",
            "create_posts_table",
            include_str!("20260101000000_create_posts_table.sql"),
            include_str!("20260101000000_create_posts_table.sqlite.sql"),
        ),
    ]
}
```

- `Migration::new(version, name, sql)` runs the same SQL on every backend. `Migration::with_sqlite(..)`
  adds a SQLite body for the statements that differ (`SERIAL` against `INTEGER PRIMARY KEY AUTOINCREMENT`,
  `NOW()` against `strftime(..)`, `TIMESTAMPTZ` against `TEXT`).
- The version is any string unique within the module. The list runs in the order written, so append new
  migrations at the end.
- `rwfw migrate` applies what is pending and records each migration in
  the `rwfw_migrations` ledger, keyed by module name and version.
- The ledger stores a checksum of the Postgres body. If a migration that already ran changes, the next
  `rwfw migrate` stops with `Migration checksum mismatch`. **Never edit a migration that already ran**, on
  any machine: add a new one that alters the table.
- There are no down migrations. To undo, write a new migration.
- Prefix table names with the module name (`blog_posts`) and keep them in the default schema, so the same
  SQL works on SQLite, which has no schemas.

`rwfw generate model` and `rwfw generate scaffold` write both files and the `mod.rs` entry for you, on a
table named this way.

## Permissions

A module declares its permissions in `permissions()`:

```rust
fn permissions(&self) -> Vec<Permission> {
    vec![Permission::new("blog.posts.manage", "Manage blog posts")]
}
```

`rwfw migrate` syncs them into the RBAC tables (it needs the auth module, which generated apps include).
The `admin` role can do everything; other roles get permissions with `rwfw rbac`:

```bash
rwfw rbac create-role editor --description "Edits posts"
rwfw rbac grant editor blog.posts.manage
rwfw rbac assign someone@example.com editor
```

A form's input checks one before the handler runs, with `#[rwfw_macros::input(authorize =
can("blog.posts.manage"))]` ([FRONTEND.md](FRONTEND.md), "Forms & validation"). Other routes check it on
the current user:

```rust
if !user.can("blog.posts.manage") {
    return AppError::Forbidden("Missing permission: blog.posts.manage".into()).into_response();
}
```

Name them `<module>.<resource>.<action>`. `rwfw generate scaffold` adds `view`, `create`, `update` and
`delete` for the resource it creates.

## Templates

Templates live in the module's `web/templates/` and are rendered by logical name: `blog/posts/show` is
`crates/modules/blog/web/templates/posts/show.html.j2`. Pages extend a layout from the app
(`{% extends "layouts/app.html.j2" %}`).

Lookup order, first match wins:

1. the app's `crates/app/web/templates/`, under the full name: `crates/app/web/templates/blog/posts/show.html.j2`;
2. each module's `web/templates/`, for names under that module's namespace.

So the app overrides any module page by placing a file at the same name, without touching the module. That
is how generated apps restyle the login page (`crates/app/web/templates/auth/login.html.j2`).

## Creating a module

```bash
rwfw new module billing
```

It creates `crates/modules/billing/` with:

- `Cargo.toml` (package `mod-billing`), using the same RWFW dependency lines as the crates already in the
  app;
- `src/lib.rs` with the `Module` impl, an empty `permissions()`, one nav item and the registration;
- an empty `src/migrations/mod.rs`;
- `src/routes/index.rs` and `web/templates/index.html.j2`, the page at `/billing`.

It also adds the crate to the workspace members, to the app's `Cargo.toml` and to the `extern crate` list in
the app's `lib.rs`. Run it from the app root (where `rwfw.toml` is).

Then grow it with the generators (`rwfw docs cli-contract` lists their options):

```bash
rwfw generate model Invoice --module billing --fields "number:string total:decimal"
rwfw generate scaffold Invoice --module billing number:string total:decimal paid:bool
```

Both write the model's factory (`rwfw docs testing`, "Factories"); the scaffold also writes a test of its
pages in `crates/app/tests/`.

Before you finish: `cargo test --workspace`, `rwfw migrate`, and open the module's pages under `rwfw dev`.
