# Modules

A module is one crate per feature. It owns its routes, its migrations, its permissions and its templates;
the app crate only composes the modules it links. The examples below come from the `blog` module that
`rwfw new app --example blog` generates.

## Anatomy

```text
crates/modules/blog/
├── Cargo.toml                  # package `mod-blog`, a member of the app workspace
├── build.rs                    # rebuilds the crate when a template is added (see "Templates")
├── src/
│   ├── lib.rs                  # the Module impl and its inventory registration
│   ├── routes/                 # one file per URL (see "Routes")
│   │   ├── index.rs            # /blog
│   │   ├── posts/index.rs      # /blog/posts
│   │   ├── posts/[slug].rs     # /blog/posts/{slug}
│   │   └── admin/posts/[id]/edit.rs
│   ├── schedule.rs             # the module's schedules (SCHEDULE.md)
│   ├── limits.rs               # the module's rate limits and outbound budgets (LIMITS.md)
│   ├── channels.rs             # the channels its live pages listen to, and who may (STREAMS.md)
│   ├── events.rs               # what happens in the module: its events (EVENTS.md)
│   ├── listeners.rs            # what reacts to them, in the transaction or queued (EVENTS.md)
│   ├── mail.rs                 # the module's Mailables (MAIL.md)
│   ├── notifications.rs        # what it tells its users, in the bell and by mail (NOTIFICATIONS.md)
│   ├── migrations/
│   │   ├── mod.rs              # the ordered list of migrations
│   │   ├── 20260101000000_create_posts_table.sql
│   │   └── 20260101000000_create_posts_table.sqlite.sql
│   ├── models/                 # SeaORM entities
│   ├── factories/              # test data, behind the `testing` feature (TESTING.md)
│   ├── repositories/           # queries: SeaORM, or sql! (SQL.md)
│   └── use_cases/              # validation and writes
└── web/templates/              # MiniJinja pages, namespaced by the module name
    ├── index.html.j2           # rendered as "blog/index"
    ├── posts/show.html.j2      # rendered as "blog/posts/show"
    └── mail/                   # the Mailables' templates: blog.new_comment → mail/new_comment.html.j2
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

    fn schedule(&self, s: &mut rwfw_core::schedule::Schedule) {
        schedule::declare(s)
    }

    fn limits(&self, l: &mut rwfw_core::limits::Limits) {
        limits::declare(l)
    }

    fn channels(&self, c: &mut rwfw_core::streams::Channels) {
        channels::declare(c)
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
- `templates()` compiles the module's templates into its crate ("Templates").
- `check()`, `provide()` and `boot()` read the module's section of the config, build its services and start
  it ("The module's config, services and start"); `commands()` gives it commands of its own ("Commands").
  Both came in 0.1.0-alpha.24.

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

- `State(state): State<AppState>`: `state.db` is the SeaORM connection. SQL the entities do not say
  well goes through `sql!`, which sends each value as a parameter (`rwfw docs sql`). `state.bus` is the
  app's bus: a handler that changes something publishes a channel and an id in its transaction
  (`state.bus.publish_in(&db, Message::new("orders", order.id)).await?`), and every page that listens
  to the channel with `<x-stream>` refreshes ("Channels" below). See `rwfw docs bus` and
  `rwfw docs streams`. `state.cache`, `state.limits` and `state.budgets` are the cache, the rate
  limits and the outbound budgets, shared by every instance (`rwfw docs cache`, `rwfw docs limits`).
- `db: ScopedDb`: the request's transaction, with its tenant: on Postgres the tables a migration
  protected show only the tenant's rows. See `rwfw docs tenancy`.
- `v: View`: renders a template (`v.render(name, data)`, `v.render_status(status, name, data)`). The
  page guide is `rwfw docs frontend`.
- `user: CurrentUser`: the signed-in user; requests without a session are sent to the login page. See
  `rwfw docs auth`.
- `ip: ClientIp` (`rwfw_core::client_ip`): the client's address, read through the trusted proxies, for a
  limit by address (`state.limits.rate("..").hit_ip(&ip)`). See `rwfw docs limits`.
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

Each module owns its SQL. A migration is one file per backend, listed in `src/migrations/mod.rs`, with the
SQL that undoes it:

```rust
use rwfw_core::migration::Migration;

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
```

- `Migration::new(version, name, sql)` runs the same SQL on every backend. `Migration::with_sqlite(..)`
  adds a SQLite body for the statements that differ (`SERIAL` against `INTEGER PRIMARY KEY AUTOINCREMENT`,
  `NOW()` against `strftime(..)`, `TIMESTAMPTZ` against `TEXT`).
- `.down(sql)` is what undoes the migration, on every backend, and `.down_sqlite(sql)` the SQLite body when
  it differs. The files are `<version>_<name>.down.sql` and `.down.sqlite.sql`. A down is optional: a
  migration that changes data, or creates an extension other tables need, may have none.
- The version is any string unique within the module; the generators write the UTC date and time
  (`20261209153000`). The list runs in the order written, so append new migrations at the end.
- Prefix table names with the module name (`blog_posts`) and keep them in the default schema, so the same
  SQL works on SQLite, which has no schemas.
- A table with a tenant's rows gets `SELECT rwfw_protect('blog_posts', 'account_id');` in its Postgres
  migration, not in the SQLite body, and `SELECT rwfw_unprotect('blog_posts');` in its down
  (`rwfw docs tenancy`).

### Running them

- `rwfw migrate` applies what is pending, all in one batch, and records each migration in the
  `rwfw_migrations` ledger, keyed by module name and version, with its batch and order.
- Each migration runs in a transaction with its ledger row, so one that fails leaves nothing behind. A
  migration with its own `BEGIN` or `COMMIT` breaks this: leave them out. `.without_transaction()` runs it
  outside one, for what Postgres refuses in a transaction (`CREATE INDEX CONCURRENTLY`, `VACUUM`). Postgres
  still runs a body of several statements as one implicit transaction, so such a statement goes alone in
  its migration.
- On Postgres, each migration takes a lock before it reads the ledger. Replicas that boot together and all
  run `migrate` apply each migration once: the others wait, then skip it.
- The ledger stores a checksum of the Postgres body (not of the down). If a migration that already ran
  changes, the next `rwfw migrate` stops with `Migration checksum mismatch`.

### Status and rollback

```bash
rwfw migrate status             # each migration: applied, pending, changed, missing
rwfw migrate rollback           # undo the last batch: what the last `rwfw migrate` applied
rwfw migrate rollback --step 2  # undo the last 2 migrations, across batches
```

- `status` lists the migrations that ran, in the order they ran, then the pending ones. `changed` is one
  that ran with another up (the next `migrate` stops on it); `missing` is in the ledger but not in the code.
  It fails when one is `changed`.
- `rollback` runs the downs newest first and removes their ledger rows, each in a transaction. It checks
  them all before it starts: when one has no down, or is no longer in the code, it refuses and undoes
  nothing. The migrations of RWFW itself and of mod-auth have no down, so the first batch of an app does
  not roll back: that is recreating the database.
- With `env: production`, `rollback` lists what it would undo and stops; `--force` runs it.
- Inside a container without the CLI, the app's binary runs the same commands:
  `rwfw-app __rwfw migrate:status`, `rwfw-app __rwfw migrate:rollback --step 1 --force`.
- `rwfw_core::migration::status(&db, &modules)` returns the same list, and only reads: a readiness check
  can fail while a migration is `pending` or `changed`.

**Never edit a migration that ran outside your machine**: add a new one that alters the table. On your
machine, before you push it, `rwfw migrate rollback`, edit, then `rwfw migrate`.

### Writing one

```bash
rwfw generate migration add_due_date --module billing
```

writes `<version>_add_due_date.sql`, `.sqlite.sql` and `.down.sql`, each with a comment of what goes in
it, and the entry at the end of the module's list. `rwfw generate model` and `rwfw generate scaffold` write
the table's migration, its SQLite twin and its down (`DROP TABLE IF EXISTS`).

To check the downs of your migrations in a test, migrate, roll back and migrate again on the test's
database:

```rust
use rwfw_core::migration::{self, Rollback};

#[rwfw_macros::test]
async fn the_last_batch_rolls_back_and_forth(app: TestApp) {
    let modules = my_app::registered_modules();
    migration::rollback(app.db(), &modules, Rollback::Steps(2)).await.unwrap();
    migration::run_pending_migrations(app.db(), &modules).await.unwrap();
}
```

## Jobs

A module declares its jobs next to the code that enqueues them, with `#[job(name = "<module>.<job>")]`
(`rwfw docs jobs`). The macro registers each type with `inventory`, as `ModuleRegistration` does, so the
`extern crate mod_x;` line in the app's `lib.rs` that links the module also links its jobs. Name them
after the module: the name is stored in every row and outlives a move of the type. A module's jobs share
the app's queues and worker; a queue of its own is `queue = "<module>"` on the job. A job that only some apps
want takes `when = crate::config::feature_on`, a function of the config: with it false, the app does not have
the job (`rwfw docs jobs`, "On by the config").

A job on a timer is declared in the module's `src/schedule.rs`, which `Module::schedule` calls
(`rwfw docs schedule`):

```rust
use rwfw_core::schedule::{Schedule, Units};

pub fn declare(s: &mut Schedule) {
    s.job(crate::jobs::PurgeDrafts).every(1.hours());
    s.job(crate::jobs::Digest).cron("0 7 * * 1-5").tz("America/Sao_Paulo");
}
```

## Rate limits and budgets

A module declares its rate limits and its outbound budgets in `src/limits.rs`, which `Module::limits`
calls, as `schedule.rs` declares the schedules (`rwfw docs limits`):

```rust
use rwfw_core::limits::Limits;
use rwfw_core::schedule::Units;

pub fn declare(l: &mut Limits) {
    l.rate("blog.comments.user", 10, 1.minutes());                // 10 comments a minute per user
    l.budget("blog.akismet").rate(1000, 1.hours()).concurrency(4);  // the calls to a spam filter
}
```

```rust
// in a handler
state.limits.rate("blog.comments.user").hit(&user.id.to_string()).await?;   // 429 when past it
```

- **The name** starts with the module's (`blog.`) by convention: dot-separated segments of `[a-z0-9_]`, 1
  to 100 bytes. No segment may be a field of the config (`enabled`, `limit`, `rate`, `burst`, `tz` and
  the others), so that `limits.rates.<name>` reads back. `rwfw.` is reserved for the framework, and
  `auth.` is mod-auth's.
- **The boot checks** every declaration, in `build()` and `build_app()`. A name declared twice, by any
  two modules or the app, stops it with both in the message.
- **The app changes the numbers** in its config, `limits.rates.<name>` and `limits.budgets.<name>`, or
  turns one off with `enabled: false`; the module's code does not change. A limit that depends on the
  config, or that belongs to no module, goes in `RwfwApp::limits(|l| ..)` in `build_app`.
- A limit on every request of a route is a layer on the module's router:
  `.route_layer(limits::layer("blog.search.ip", By::Ip))`, with `use rwfw_core::limits::{self, By}`.

## Channels

A page that shows what others change listens to a channel with `<x-stream>`, and refreshes when a
handler or a job publishes on it after a write (`rwfw docs streams`). A module declares its channels,
and who may listen to each, in `src/channels.rs`, which `Module::channels` calls:

```rust
// crates/modules/demo/src/channels.rs
use rwfw_core::streams::{Channels, rules};

pub fn declare(c: &mut Channels) {
    // The progress of an export. Its page is public in the demo, and so is its channel; in an
    // app the rule checks that the export is the user's.
    c.channel("demo.exports.{id}", rules::anyone);
}
```

```jinja
{# web/templates/exports/show.html.j2 #}
<x-stream :channel="channel('demo.exports.{id}', id=export.id)" />
```

```rust
// the job, after it wrote the percent
let channel = rwfw_core::channel!("demo.exports.{id}", id)?;
ctx.state().bus.publish(Message::new(channel, percent)).await?;
```

- **The pattern** starts with the module's name by convention (`demo.`): segments split by `.`, each
  a literal or a whole parameter, `{id}`. `rwfw.` is the framework's.
- **The rule** says who listens: `rules::anyone`, `rules::authenticated`, `rules::can("perm")`,
  `rules::nobody`, or an `async fn(Listen) -> Result<bool, AppError>` of the module, such as one that
  checks the owner of `{id}` ([STREAMS.md](STREAMS.md), "Channels and rules").
- **The boot checks** every declaration, in `build()` and `build_app()`, and stops with every
  problem in one message: a pattern that does not parse, one declared twice, two that match the same
  names, a `channel('..')` in a template or a `channel!` in the binary that no declaration covers.
- A channel that belongs to no module, or depends on the config, goes in `RwfwApp::channels(|c| ..)`
  in `build_app`.

## Events

What happens in the module (a post created, an export finished) is an event in `src/events.rs`, and
the code that reacts to it is a listener in `src/listeners.rs`, both declared in `lib.rs`
(`pub mod events; pub mod listeners;`). A handler or a job dispatches the event once; the listeners
run in its transaction or in the worker, and the event's `broadcast` refreshes the live pages
(`rwfw docs events`):

```rust
// crates/modules/blog/src/events.rs
#[derive(Event)]
#[event(broadcast = "blog.posts", id = post_id)]
#[event(broadcast = "blog.posts.{post_id}")]
pub struct PostUpdated {
    pub post_id: i32,
}
```

```rust
// the handler, after the post is written
state.dispatch(&state.db, PostUpdated { post_id }).await?;
```

- What other code does after a write is a listener of an event, not a call copied into each
  handler that writes.
- A listener of another module's event lives in the module that reacts, with that module's name
  (`billing.on_order_shipped`): listeners are found in every linked crate.
- The boot checks that every `broadcast` names a declared channel, and that no two listeners share a
  name.

## Mail

A module declares its Mailables in `src/mail.rs`, with `#[mailable(name = "<module>.<mail>")]`
(`rwfw docs mail`), and their templates in `web/templates/mail/`: `blog.new_comment` renders
`blog/mail/new_comment.html.j2` and `.txt.j2`. Like the jobs, they are registered by `inventory`, so the
`extern crate mod_x;` line links them. A Mailable is a job `mail:<name>`: an app with one runs the worker,
and the boot needs `app.url` and a mail transport.

A Mailable that only some apps want goes behind the config:
`#[mailable(.., when = crate::config::feature_on)]` (`rwfw docs mail`, "On by the config"). With the feature
off, the app has neither the mail nor its job: it boots without a transport, `app.url` or worker for it, and
the desktop shell (`rwfw_tauri`) starts. mod-auth puts each of its mails behind a feature of its `auth:`
section, all off by default.

## Notifications

A module tells its users that something happened with the notifications in `src/notifications.rs`, each
with `#[notification(name = "<module>.<notification>")]` on its `impl Notification` (`rwfw docs
notifications`), sent with `state.notify.send_in(&db, to, n)` in the transaction of the fact. Like the
Mailables they are registered by `inventory`; each is a job `notification:<name>` for its mail and the app's
channels. A notification with `to_database` turns on the bell (`<x-bell />` in the layout) and the framework's
channel `rwfw.notifications.{user}`; one with `to_mail` turns on the framework's Mailable
`rwfw.notification`. `when = crate::config::feature_on` turns a notification off with its feature.

## The module's config, services and start

A module with a section of its own in the config (`billing:`) reads it with three hooks. They run in every
process that builds the app (the `web`, `worker` and `all` roles, and each test app), in this order:

| Hook | When | What it does |
|---|---|---|
| `check(&self, config)` | first in `build_app`, before anything connects, and before a command of any module runs | checks the section. An error stops the boot, with the module's name: ``module `billing`: ..`` |
| `provide(&self, config, services)` | after every module's `check` | builds, once, what the handlers, jobs and commands read: `services.insert(BillingConfig::read(config)?)` |
| `boot(&self, state)` | at the end of `build_app`, with the state ready | starts what the module needs. `state.role()` says what the process does. An error stops the boot |

```rust
use rwfw_core::config::AppConfig;
use rwfw_core::module::ModuleServices;

#[async_trait::async_trait]
impl Module for BillingModule {
    // name(), routes() ..

    fn check(&self, config: &AppConfig) -> anyhow::Result<()> {
        BillingConfig::read(config).map(|_| ())
    }

    fn provide(&self, config: &AppConfig, services: &mut ModuleServices) -> anyhow::Result<()> {
        services.insert(BillingConfig::read(config)?);
        Ok(())
    }

    async fn boot(&self, state: &AppState) -> anyhow::Result<()> {
        if state.role().runs_jobs() {
            let config = state.get::<BillingConfig>()?;
            tracing::info!(currency = %config.currency, "billing is on");
        }
        Ok(())
    }
}
```

- **`check` runs before the registries of Mailables and jobs**, whose `when` may read the module's section
  (MAIL.md and JOBS.md, "On by the config"). A `check` that refuses a section that does not read stops the
  boot there, where a feature would otherwise turn off in silence; mod-auth's names the key's path.
- **A service** is found by its exact type: `state.get::<BillingConfig>()` in a handler, `ctx.get::<T>()` in a
  job, a Mailable's `context` and a command. A service of the same type the app gives with
  `RwfwApp::provide` wins over the module's, and a test swaps it with `TestApp::builder().provide(..)`.
- **`boot`** runs once each time the app is built, after the routes and the state and before the app serves.
  A module that should do something only where the worker runs looks at `state.role().runs_jobs()`; mod-auth
  counts there the accounts the email confirmation leaves out.

## Commands

A module gives commands of its own, run inside the app's binary with the app's config and database, as
`rwfw migrate` and `rwfw jobs` are:

```rust
use std::io::Write;

use rwfw_core::module::{CommandContext, ModuleCommand};

// in `impl Module for BillingModule`
fn commands(&self) -> Vec<ModuleCommand> {
    vec![ModuleCommand {
        name: "close-month",
        usage: "<yyyy-mm>",
        about: "Queue the invoices of a month",
        run: |ctx| Box::pin(close_month(ctx)),
    }]
}

async fn close_month(ctx: &mut CommandContext) -> anyhow::Result<()> {
    let month = match ctx.args() {
        [month] => month.clone(),
        _ => anyhow::bail!("usage: billing:close-month <yyyy-mm>"),
    };
    ctx.jobs().enqueue_in(ctx.db(), CloseMonth { month: month.clone() }).await?;
    writeln!(ctx.out(), "Queued the invoices of {month}; the worker makes them.")?;
    Ok(())
}
```

- **It runs as `__rwfw <module>:<command>`** with the binary: `cargo run -p <app package> -- __rwfw
  billing:close-month 2026-11` from the checkout, `rwfw-app __rwfw billing:close-month 2026-11` in the image.
  The `rwfw` CLI names only mod-auth's: `rwfw auth send-reset <email>`, `rwfw auth confirm-email <email>` and
  `rwfw auth reset-second-factor <email> --by <who> --reason <why>`.
- **The name** is `[a-z0-9-]`, 1 to 64 bytes, once per module: another name stops the boot. An unknown
  command lists the module's.
- **Before it runs**, every module's `check` and `provide` run: a command sees the config the boot would
  take.
- **`CommandContext`** has `config()`, `db()` (the app's pool, as the role of the migrations, which sees every
  tenant), `jobs()` (the queue, to enqueue in), `get::<T>()` (a service a module gave in `provide`; the app's
  own `RwfwApp::provide` is not built here), `args()` (after the command's name) and `out()` (what it
  prints, written when the command ends).
- **It builds no `AppState`**: no listener, worker, watcher nor `state.mail`. Work the app does goes through
  the queue, and the app's workers run it: mod-auth's `send-reset` enqueues the job that mails the link. A
  job enqueued on `ctx.db()` runs without a tenant or a user, and one whose `when` is false is refused with
  `QueueError::Off`.

A test runs a command with `rwfw_core::command::run_with(..)` ([TESTING.md](TESTING.md), "Commands").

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

### In the binary

`web_root()` points at the module's folder on disk, by the path where the crate was built. For a module from
crates.io or git that path is in Cargo's cache on the build machine, which the app's image does not copy, and
a binary shipped alone has no folder at all. `templates()` compiles the folder into the module's crate
(0.1.0-alpha.24):

```rust
fn templates(&self) -> &'static [(&'static str, &'static str)] {
    rwfw_macros::embed_templates!("web/templates")
}
```

- `embed_templates!` takes a folder under the crate and lists each file in it that ends in `.j2` or `.html`,
  as `("posts/show.html.j2", include_str!(..))`, sorted. Files and folders whose name starts with `.` are
  left out. A folder that is empty or missing gives an empty list.
- `include_str!` makes Cargo rebuild the crate when one of those files changes, not when a new one appears.
  A `build.rs` at the root of the module's crate covers that:

  ```rust
  // build.rs
  fn main() {
      println!("cargo:rerun-if-changed=web/templates");
  }
  ```

  Cargo looks at the whole folder, so a new template rebuilds the crate. `rwfw new module` writes both.
- The templates answer under the module's namespace, as on disk: `posts/show.html.j2` of `blog` is
  `blog/posts/show`.
- The templates go in, and so do the components under `components/` (`<x-..>`, named without the
  namespace; see "Components" in FRONTEND.md). The assets of a module are still read from disk.

### Lookup order

First match wins:

1. `web/templates/` next to the executable, when a `web/` folder is there: a fix on one installation
   without a rebuild;
2. the app's `crates/app/web/templates/` on disk, under the full name:
   `crates/app/web/templates/blog/posts/show.html.j2`;
3. each module's `web/templates/` on disk (`web_root()`), for names under its namespace. Under `rwfw dev` an
   edit there reloads;
4. the templates the app compiles into its binary (`RwfwApp::template_embed`), when it has them;
5. each module's `templates()`, for names under its namespace;
6. the framework's own: the templates under `rwfw/..` (such as `rwfw/mail/layout.html.j2`), and its one
   component, `components/stream/index.html.j2` (`<x-stream>`), the one framework template outside
   `rwfw/`.

The boot's checks (the `route('..')` and `channel('..')` in the templates, the templates of the Mailables)
read every layer.

So the app overrides any module page by placing a file at the same name, without touching the module:
`crates/app/web/templates/auth/login.html.j2` replaces mod-auth's login page, and
`crates/app/web/templates/auth/mail/password_reset.html.j2` the text of its reset mail. Start from the
module's own file, in its crate's `web/templates/` (for a crate from crates.io, under
`~/.cargo/registry/src/`). An app made by `rwfw new app` before 0.1.0-alpha.24 has copies of mod-auth's
login and sign-up pages in `crates/app/web/templates/auth/`, and keeps using them until it deletes them; a
new app has none.

The framework's component goes the same way: `crates/app/web/templates/components/stream/index.html.j2`
replaces `<x-stream>`.

### The layout of a module's pages

A module's pages extend the app's layouts by name, so the layouts are part of the module's contract with the
app. mod-auth's pages extend `layouts/auth.html.j2` and fill `{% block title %}` and
`{% block content %}`. They also need:

- the flash in `layouts/auth.html.j2`, `<x-flash :flash="flash" />`: the pages of the links say what
  happened through it;
- in the `<head>` of the layout it extends (`layouts/base.html.j2`),
  `{% if sensitive %}<meta name="turbo-cache-control" content="no-cache">{% endif %}`: a page with a token in
  its URL is sensitive, and Turbo must keep no copy of it ([FRONTEND.md](FRONTEND.md), "Navigation policy").

The layouts of `rwfw new app` have both. The new pages use only the classes of the login and sign-up pages,
so an app's compiled `app.css` styles them. The boot does not check an `extends`: a missing layout shows when
the page renders.

## Creating a module

```bash
rwfw new module billing
```

It creates `crates/modules/billing/` with:

- `Cargo.toml` (package `mod-billing`), using the same RWFW dependency lines as the crates already in the
  app;
- `src/lib.rs` with the `Module` impl, an empty `permissions()`, one nav item and the registration;
- an empty `src/migrations/mod.rs`;
- `src/schedule.rs` with an empty `declare`, called by `Module::schedule`;
- `src/limits.rs` with an empty `declare`, called by `Module::limits`;
- `src/channels.rs` with an empty `declare`, called by `Module::channels`, and an example in a comment;
- `src/events.rs` and `src/listeners.rs`, each with an example in a comment, declared in `lib.rs`;
- `src/mail.rs` with a Mailable in a comment, and `web/templates/mail/` (with a `.gitkeep`);
- `src/notifications.rs` with a notification in a comment, declared in `lib.rs`;
- `src/routes/index.rs` and `web/templates/index.html.j2`, the page at `/billing`;
- `fn templates()` with `embed_templates!("web/templates")`, and the `build.rs` that rebuilds the crate when
  a template is added ("Templates").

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
