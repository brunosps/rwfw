---
name: rwfw-module
description: "Create or change an RWFW module: its routes (src/routes), migrations, RBAC permissions, templates and registration. Use when adding a feature crate under crates/modules, a page or endpoint, or a database table."
---
<!-- rwfw:generated -->

1. Run `rwfw docs modules` and read the whole guide; it is the version of RWFW this app uses. Read
   `rwfw docs architecture` too when the change crosses modules or touches the app crate.
2. Follow an existing module in `crates/modules/` before inventing a pattern. A new feature gets its own
   module: `rwfw new module <name>`, run from the app root.
3. Rules that matter here:
   - one route file per URL, exposing `pub fn route()`; `[id].rs` is a path parameter, `index.rs` the
     folder's root;
   - link and redirect to a route by its full path with `route()` in templates and `route!` in Rust; a
     route written by hand in `routes()` wraps its path in `rwfw_core::routes::declare(..)` so the boot
     knows it (`rwfw docs modules`, "Routes");
   - a new migration comes from `rwfw generate migration <name> --module <module>`: the `.sql`, the
     `.sqlite.sql` when the app supports SQLite, and a `.down.sql` that undoes it. Leave the down out
     only when the change cannot be undone, such as data that goes away;
   - never edit a migration that ran outside this machine; append a new one. One that ran only here:
     `rwfw migrate rollback`, edit, `rwfw migrate`. No `BEGIN` or `COMMIT` in a migration: each one
     already runs in a transaction;
   - prefix table names with the module name;
   - read and write through the SeaORM entities in `models/`; SQL they do not say well goes through
     `sql!`, with each value as a parameter and only `&'static str` as text (`rwfw docs sql`);
   - in an app with tenants, a table with a tenant's rows gets `SELECT rwfw_protect('<table>',
     '<tenant column>');` in its Postgres migration and `rwfw_unprotect` in its down, and its handlers
     take `db: ScopedDb` instead of `state.db`; code that crosses tenants says why with
     `Scope::unscoped("..")` (`rwfw docs tenancy`);
   - text the user reads goes in the catalog, not in the code: `t()` in templates, `Locale` with
     `i18n::key!("..")` in Rust. A module's keys start with its name (`shop.orders.title`), in
     `web/locales/en.yaml` (and each other language), which `fn locales()` returns with
     `rwfw_macros::embed_locales!("web/locales")`; the `build.rs` prints
     `cargo:rerun-if-changed=web/locales` (`rwfw docs i18n`);
   - declare permissions in `permissions()`; a form checks one with `#[rwfw_macros::input(authorize =
     can(..))]` on its input, another route with `user.can(..)`;
   - the module's templates go in its binary: `fn templates()` returns
     `rwfw_macros::embed_templates!("web/templates")`, and the crate's `build.rs` prints
     `cargo:rerun-if-changed=web/templates`. Pages extend the app's layouts by name; the app overrides a
     module's template with a file of the same name under `crates/app/web/templates/<module>/`, never by
     editing a module that comes from crates.io or git;
   - a section of the config of the module's own is checked in `check()`, built once in `provide()` and read
     with `state.get::<T>()` / `ctx.get::<T>()`; never parse it again in each handler. Something to start
     with the process goes in `boot()`, a command for support or operations in `commands()`
     (`__rwfw <module>:<command>`, `rwfw docs modules`, "Commands");
   - a Mailable or a job that only some apps want takes `when = crate::config::<feature>_on`, so an app
     with the feature off needs no mail transport or worker for it;
   - work after the request is a job of the module, `#[job(name = "<module>.<job>")]`: use the
     `rwfw-jobs` skill. Work on a timer is declared in the module's `src/schedule.rs`: use the
     `rwfw-schedule` skill;
   - the channels a page of the module listens to, and who may listen, are declared in `src/channels.rs`
     (`pub fn declare(c: &mut Channels)`, made by `rwfw new module`), which the `impl Module` hands over
     with `fn channels(&self, c: &mut Channels) { channels::declare(c) }`. Names start with the module's
     (`shop.orders.{id}`); the rule checks the owner: use the `rwfw-streams` skill;
   - what happens in the module is an event in `src/events.rs`, and what reacts to it (in this module or
     another) is a listener in `src/listeners.rs`, both declared in `lib.rs` and made by
     `rwfw new module`. A handler dispatches once with `state.dispatch(&db, ..)`; a follow-up is never a
     call copied into each handler that writes: use the `rwfw-events` skill;
   - what the module tells its users (in the bell and by mail) is a notification in
     `src/notifications.rs`, made by `rwfw new module`: use the `rwfw-notifications` skill;
   - a rate limit or an outbound budget is declared in the module's `src/limits.rs`, which
     `Module::limits` calls, named `<module>.<what>` (`rwfw docs modules`, "Rate limits and budgets"):
     use the `rwfw-limits` skill. A value kept for a while goes in `state.cache`: use the `rwfw-cache`
     skill;
   - a function of the app that someone turns on and off without a new version is a
     `rwfw_core::feature!`, read with `state.features.on(..)` and `feature("..")` in the templates, never an
     environment variable (`rwfw docs features`). It is not a permission.
4. Verify: `cargo check --workspace`, `cargo test --workspace`, `rwfw migrate`, `rwfw migrate status`,
   then open the pages under `rwfw dev`.
