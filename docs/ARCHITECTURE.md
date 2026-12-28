# RWFW Architecture

RWFW is a Rust web framework distributed through a CLI-generated starter app.

## Repository Boundaries

- `crates/rwfw-core`: runtime framework primitives: app state, the bus between the app's instances (`state.bus`, on Postgres LISTEN/NOTIFY; [BUS.md](BUS.md)), module registry, auth, CSRF (double-submit), the **View** rendering layer (MiniJinja templates, the `<x-...>` component compiler, and Turbo Streams over SSE), shared props, migrations, query helpers, validation, and repository/use-case traits.
- `crates/rwfw-cli`: developer entrypoint. It creates new apps, modules, scaffolds, migrations, dev server orchestration, builds, seeds, and auth helpers.
- `crates/rwfw-app`: internal dogfood application used while developing the framework.
- `crates/modules/*`: internal dogfood modules. `home`, `auth`, `blog`, and generated example modules define the conventions that generated apps receive. `auth` owns local login, RBAC, sessions, and OIDC SSO.
- `.rwfw/templates` in generated apps: project-local scaffold templates. These are copied by `rwfw new app` and are intentionally editable by application teams.
- `scripts/smoke-template.sh`: official local gate for template distribution. It generates an app from this checkout and validates the scaffold path end-to-end.

## Generated App Contract

A generated app is a real starter application, not a temporary demo. It includes:

- Docker and Docker Compose files for dev and production.
- PostgreSQL and pgAdmin dev services.
- An app crate plus generated `home` and auth UI modules.
- A selectable example module: `blog` for editorial CMS flows or `shop` for ecommerce storefront flows.
- Project-local `.rwfw/templates` for scaffold customization.
- Hotwire frontend: server-rendered MiniJinja templates with Turbo Drive (SPA-like navigation) and Stimulus, vendored Turbo/Stimulus loaded as ES modules from files through an import map generated from `web/vendor.lock` (the only inline script, allowed by its hash, so the CSP needs no `'unsafe-inline'`), and Tailwind CSS compiled by the standalone binary — **zero npm/Node**.
- A protected-write example flow. The blog template has public posts and authenticated admin post management; the ecommerce template has public storefront and checkout flow.
- Optional OIDC SSO providers configured by `rwfw auth sso add`.
- `AGENTS.md` and `CLAUDE.md` with the RWFW block, and the `rwfw-*` skills in `.agents/skills/` and
  `.claude/skills/`, kept by `rwfw agents sync`. They send agents to `rwfw docs`, the guides of the
  pinned RWFW version. Modules end to end: [MODULES.md](MODULES.md).

## Current Alpha Shape

For `0.1.0-alpha.3`, RWFW should be treated as a local-framework alpha:

- Generated apps depend on the framework via `--rwfw-path` while the framework is changing quickly.
- Git/tag app generation via `--rwfw-git` and `--rwfw-tag` is the recommended alpha distribution path before crates.io.
- The CLI is the product boundary.
- The template contract is intentionally visible and editable inside generated apps.
- Migrations are module-owned files registered centrally by the module migration registry.
- A module's name sets its HTML prefix (`/<name>`), template namespace, and migration and permission keys.
  Its `api_routes()` mount at `api_prefix()`, which defaults to `/api/<name>`; override it to version an
  API (`/api/v1`) without renaming the module. The prefix must start with `/api/` (the CSRF check exempts
  `/api/*`), and two modules cannot share one. Mount API routes through `api_routes()` rather than merging a
  router after `build()`, or they miss the security headers and CSRF, and the `ClientIp` extractor and
  `limits::layer` answer 500 there.
- A request goes first through the layer that gives it a number and counts its queries
  ([TRACING.md](TRACING.md)), then through `rwfw_core::method_override` (a form's `_method` turns a POST into PUT, PATCH or
  DELETE), then routing, then a layer that reads the client's address once (`ClientIp`, through the
  trusted proxies; [LIMITS.md](LIMITS.md)), then the security headers, CSRF, precognition and shared props
  layers, then the handler.
  The precognition layer keeps the body of a live-validation request (`Precognition: true`) for
  `#[input]` alone (FRONTEND.md, "Live validation"). `method_override` must run before routing, because
  axum picks the handler by method before any `Router::layer` middleware, so `RwfwApp::build()` returns the app as the fallback of an outer router that
  runs it. Routes, merges and layers added to that router after `build()` work; a `.fallback(..)` on it
  replaces the whole app, and merging a router that has a fallback panics at boot. The app's 404 page goes
  to `RwfwApp::fallback(handler)`, which runs it inside the layers, so it gets the CSRF token, the shared
  props and the security headers.
- `RwfwApp::build()` builds the app's route table (`rwfw_core::routes`), one full path pattern per route.
  - **What goes in.**
    - Each module's file routes, under its prefix: the `rwfw_routes` macro passes every path through
      `rwfw_core::routes::declare`.
    - Hand-written routes wrapped in `declare(..)`, in `routes()` or `api_routes()`.
    - The framework's own routes.
    - The paths given to `RwfwApp::declare_route`, for routes the app mounts after `build()`.
  - **The check.** Before it returns, `build()` checks every `route!` linked into the binary (the macro
    registers each with `inventory`) and every `route('…')` with a literal path in the templates of every
    layer against the table. A link to no route, or a literal call missing a parameter, fails the boot with
    the full list.
  - **Limit.** `declare` inside a router nested within `routes()` (`.nest("/admin", sub)`) records the path
    without the nest prefix.
- `main.rs` hands the process to `rwfw_core::process::run` (0.1.0-alpha.20): it reads the role
  (`web`, `worker` or `all`), builds the app with the app crate's `build_app`, serves HTTP, runs the job
  worker, and on SIGTERM drains both before it exits ([JOBS.md](JOBS.md)). `RwfwApp::build_app()` returns
  the router with the `AppState`, which the worker needs; `build()` keeps returning the router alone, and
  refuses when jobs are registered and nothing could run them.
- Background work is a job: a row of `rwfw_jobs` in the app's database, enqueued in the request's
  transaction and run with its scope by the worker. The bus (`rwfw.jobs`) wakes the workers; a poll is the
  fallback. No other service.
- Work on a timer is a schedule, declared in code (`Module::schedule`, `RwfwApp::schedule`). The worker
  enqueues each time once across every instance, from a mark per schedule in `rwfw_schedules` that each
  round locks and moves in the transaction of its enqueue ([SCHEDULE.md](SCHEDULE.md)).
- A cache, a rate limit or an outbound budget goes through `state.cache`, `state.limits` or
  `state.budgets`, on tables of the app's database shared by every instance (`rwfw_cache`,
  `rwfw_rate_limits` and the `rwfw_budget*` tables), through a pool of their own on Postgres. The limits
  and budgets are declared in code (`Module::limits`, `RwfwApp::limits`) and checked at boot
  ([CACHE.md](CACHE.md), [LIMITS.md](LIMITS.md)). No other service.
- Mail is a Mailable, a job `mail:<name>` enqueued with `state.mail.send_in` in the request's transaction,
  with a row in `rwfw_mails`, the ledger. The worker renders it with the same MiniJinja environment as the
  pages (the framework's `rwfw/mail/layout` in an embedded layer under the app's and the modules'
  templates) and sends it through the transports of `mail.transports` (`smtp`, `ses`, `log`, or one the
  app gives), each with an outbound budget `rwfw.mail.<name>` ([MAIL.md](MAIL.md)).
- A notification is a type with `#[notification]`: `state.notify.send_in` writes the bell's rows in
  `rwfw_notifications` and enqueues a job `notification:<name>` per recipient and channel outside the
  database, in the sender's transaction, and tells the user's open tabs on the framework's channel
  `rwfw.notifications.{user}`. The mail goes through the Mailables; the switches live in
  `rwfw_notification_prefs` ([NOTIFICATIONS.md](NOTIFICATIONS.md)).
- An API token has one resource and one role, is stored as a SHA-256 in `rwfw_api_tokens`, and counts only on
  the routes marked with `.tokens()` ([API_TOKENS.md](API_TOKENS.md)).
- A file is kept by `state.storage`, on the disks of the `storage:` section (`local`, `s3`; `memory` in tests). A
  new object is written pending, in a row of `rwfw_storage_pending`, and claimed with `claim_in` in the
  transaction that saves its reference; a delete is a row written in the transaction (`delete_in`). The worker's
  maintenance deletes what was not claimed and what was asked to go. A file is served by a URL signed with the
  app's key, or by the S3 provider's own, and a browser sends a big one straight to the disk with `<x-upload>`
  ([STORAGE.md](STORAGE.md)). Without the section nothing exists: no route, no worker for it.
- Auth identities remain local. OIDC providers link to local `auth.users` through provider+subject identity records and RWFW still issues its own session cookie. The database keeps only the SHA-256 of that cookie ([AUTH.md](AUTH.md)).

## Another host in the same process

An app can serve a second host from the same binary with a router of its own, for example untrusted pages on
`*.example-content.com` next to the app on `app.example.com`:

```rust
RwfwApp::new(config)
    .host("*.example-content.com", content::router()) // a `Router<AppState>`
    .host("files.example.com", other())
    .app_host("app.example.com") // the app's own host: see below
    .build_app().await?
```

- A pattern is an exact host or `*.` and a domain. The wildcard matches a subdomain at any depth
  (`a.example-content.com`, `a.b.example-content.com`) and never the apex. The first pattern that matches, in the
  order of the calls, wins. A pattern is lower-case letters, digits, `-` and `.`, with no scheme and no port; a bad
  or repeated one stops `build_app`.
- The host comes from the `Host` header (the URI's authority on HTTP/2), lower-cased and without the port.
  `X-Forwarded-Host` is not read, because a client can set it. Without `app_host`, a request with no match, or
  with no host, goes to the app's router as always.
- `RwfwApp::app_host(pattern)` declares the app's own hosts, with the same pattern format and checks as `host(..)`;
  call it as many times as needed. With at least one, a request whose host matches no `app_host` and no `host(..)`
  gets `421 Misdirected Request`, with a short text body and none of the app's layers: a bare domain that points
  at the server (the prototypes' `example-content.com`) does not serve the app. Three kinds of request go to the
  app anyway: an IP literal (IPv4 or IPv6, since the platform's health checks use the pod's IP), `localhost`, and a
  request with no host. A pattern repeated between `app_host` and `host` stops `build_app`.
- A host router gets the app's `AppState`, `app.locale` as the current locale, the framework's `ClientIp` and the
  app's clock (the `TestApp`'s, with `travel`, in a test: `rwfw_core::clock`), the same infrastructure every request
  of the app runs in. It is served by the same server, so it shares the graceful shutdown. A `.verify_authorized()`
  on it answers as in the app's router. It gets nothing else: no session, CSRF, flash or shared props, no security
  headers or CSP, no method override, no body limit or timeout of the app, no `/health`, no framework routes or
  assets, and no fallback of the app. The app adds its own tower layers to that router.
- The dispatch sits outside the app's router, so the app's layers never see a request for another host. That holds
  for `App::map_router` too: what it adds, a route such as the `/` redirect or a layer, changes only the app's
  hosts, because the dispatch is put in front when the router leaves the `App` (`into_router`, `into_parts`,
  `router()`). With no `.host(..)` or `.app_host(..)` call the router is the same as without the feature.

## Rendering / View Layer

RWFW renders HTML on the server with [MiniJinja](https://github.com/mitsuhiko/minijinja) — there is no
client bundler, no React, and no V8 SSR. See the [Frontend guide](FRONTEND.md) for usage and examples.

- **`View` extractor** (`rwfw_core::view::View`): handlers call `v.render("module/page", json!{ ... })`.
  Templates live in `crates/modules/<m>/web/templates/*.html.j2` and extend the app layouts in
  `crates/<app>/web/templates/layouts/`. Shared props (`auth`, `flash`, `errors`, `csrf_token`, `modules`)
  are injected automatically by `rwfw_core::view::shared::shared_props_middleware`, which stores them as the
  `SharedProps` request extension. Template roots are discovered per crate via `web_root()`.
- **Links**: `route('/blog/posts/{id}', id=post.id)` in templates and `rwfw_macros::route!` in Rust build
  internal URLs from the route table, percent-encoding the values; the boot checks them (FRONTEND.md,
  "Links and redirects").
- **Flash redirects**: `rwfw_core::view::RedirectExt` adds `with_success` / `with_error` / `with_info` to
  axum's `Redirect`; the message reaches the next page as the `flash` shared prop. (Until 0.1.0-alpha.8 they
  lived in `rwfw_core::inertia`, removed in 0.1.0-alpha.9.)
- **Components** (`<x-...>`): a compiler in `rwfw_core::view::tags` rewrites `<x-name prop=…>…</x-name>` tags
  into MiniJinja includes. A component is a folder `web/templates/components/<name>/index.html.j2` with a
  `{#def … #}` prop declaration, a default slot (`{{ content }}`) + named slots, and an attribute bag (the
  `attrs` filter merges classes). A dev-only `/components` catalog lists them.
- **Interactivity**: Hotwire — vendored Turbo + Stimulus loaded as ES modules from `/vendor`, versioned and checked by SRI through the import map that `importmap()` writes from `web/vendor.lock` (no npm; no inline script besides the map, whose hash the CSP gets). Turbo Drive gives
  SPA-like navigation; HTML forms post normally (with `_method` for PUT, PATCH and DELETE), and a form with
  errors goes back to its page with `errors` and `old`, kept in the `rwfw_flash` table (`#[input]`,
  FRONTEND.md "Forms & validation"); a form with `data-controller="precognition"` validates each field as
  the user leaves it, in Laravel's Precognition protocol ("Live validation"); CSRF uses a
  double-submit token (`X-CSRF-Token`, echoed by Turbo from the `<meta>` tag, or the `_csrf` field of a form
  posted without Turbo). Morph on refresh, prefetch, sensitive pages and the links that leave Turbo are
  set by the layouts and two middlewares (FRONTEND.md, "Navigation policy"). Real-time updates go through
  the bus: a handler publishes a channel and an id on `state.bus`, and an SSE endpoint subscribed to the
  channel, on every instance, renders the change as a `<turbo-stream>` for the person who watches
  (FRONTEND.md, "Real-time"; [BUS.md](BUS.md)).
- **Styling**: Tailwind CSS compiled by the standalone binary into `web/assets/app.css` (no PostCSS/npm).
- **Static assets**: served from the app's `web/` dir — `/vendor/*` (Turbo, Stimulus and what `rwfw vendor add` brings) and `/assets/*` (CSS, controllers), each cached for a year at the URL with its content hash (`asset()`, `importmap()`).
- **Testing**: HTTP integration tests (`reqwest` against a spawned server) plus a browser e2e using
  `chromiumoxide` (no Playwright/Node), gated behind `RWFW_E2E=1`.
