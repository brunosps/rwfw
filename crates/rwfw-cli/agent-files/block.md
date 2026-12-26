<!-- rwfw:start -->
## RWFW

This app runs on RWFW, a Rust web framework (axum, MiniJinja templates, Hotwire, no npm). RWFW is in
alpha and its API changes between releases, so do not rely on memory or on the web for it:

- `rwfw docs` lists the guides of the exact RWFW version in `Cargo.lock`; `rwfw docs <topic>` prints one,
  and `rwfw docs --path` prints their folder for grep.
- Read the guide before using an RWFW API you have not seen in this codebase.
- No `rwfw` command? `cargo install rwfw-cli --version <the rwfw-core version in Cargo.lock>`.

Layout:
- `crates/app`: the binary, layouts (`web/templates/layouts`), CSS and vendored JS (`web/vendor`,
  `web/vendor.lock`).
- `crates/modules/<name>`: one crate per feature, with file-based routes (`src/routes/`), its own
  migrations (`src/migrations/`) and templates (`web/templates/`). `rwfw new module <name>` creates one.
- `config/<env>.yaml`: settings. Secrets come from `RWFW__SECTION__KEY` environment variables, never from
  these files.
- `.rwfw/templates`: the templates `rwfw generate scaffold` uses.

Rules:
- No npm, Node or bundler. Third-party JS comes in with `rwfw vendor add <package>`, which pins it in
  `web/vendor.lock`, and is imported by the name it prints (`import { Chart } from "chart.js"`); never
  with `curl` or a CDN URL in the HTML.
- No inline `<script>` and no `on*=` attributes: the Content Security Policy blocks them. Behavior goes in
  Stimulus controllers. The layout's `{{ importmap(..) }}` is the one inline script, allowed by its hash.
- Never edit a migration that already ran: its checksum is checked and a changed one is refused. Add a
  new migration.
- Sign-in, sessions and users go through `rwfw_core::auth`; never write `auth_sessions` yourself.
- A program that calls the app with a key uses the framework's API tokens (`rwfw docs api-tokens`), never a
  key table or a `Bearer` check of the app's own.
- SQL that SeaORM does not say well goes through `sql!` (`rwfw docs sql`), which sends each value as a
  bind parameter. Never put a value in SQL text with `format!`: `crates/app/tests/sql_guard.rs` fails
  where code does.
- Every RWFW crate, in every `Cargo.toml`, uses the same version from the same source.
- Work that runs after the request or for long goes in a job (`rwfw docs jobs`), enqueued with
  `state.jobs.enqueue_in(&db, ..)` in the request's transaction; never a `tokio::spawn` from a handler,
  which a restart loses. Work on a timer is a schedule in the module's `schedule.rs`
  (`rwfw docs schedule`), never a loop.
- A cache, a rate limit or an outbound budget goes through `state.cache` / `state.limits` /
  `state.budgets` (`rwfw docs cache`, `rwfw docs limits`), never a static `HashMap`.
- Mail goes through a Mailable and `state.mail.send_in(&db, ..)` (`rwfw docs mail`), never lettre or
  an e-mail provider's SDK of the app's own.
- A notice to a user (in the app and by mail) is a notification and `state.notify.send_in(&db, ..)`
  (`rwfw docs notifications`), never a notifications table or a bell of the app's own.
- A file an app keeps (an export, an avatar, an upload) goes through `state.storage` (`rwfw docs storage`): a new
  object is claimed with `claim_in` in the transaction, deleting is `delete_in` in the transaction, a key never
  changes content, and the app keeps the locator; never a write to disk or an S3 client of the app's own.
- A page that shows what others or a job change is `<x-stream>` with a channel declared in the module's
  `channels.rs` (`rwfw docs streams`), never a hand-written SSE route.
- What other code does after a write is a listener of an event (`rwfw docs events`), not a call copied
  into each handler that writes.
- Tests of routes are `#[rwfw_macros::test]` with `TestApp` (`rwfw docs testing`): the app in memory, a
  database per test. Code reads the time with `rwfw_core::clock::now()`, which a test can move.

Before you finish: `cargo check --workspace`, `cargo test --workspace` and `rwfw vendor verify`;
`rwfw dev` serves the app.

This block is managed by `rwfw agents sync`. Write your own instructions outside the markers.
<!-- rwfw:end -->
