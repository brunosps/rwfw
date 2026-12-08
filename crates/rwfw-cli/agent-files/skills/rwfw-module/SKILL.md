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
   - never edit a migration that already ran, on any machine; append a new one, with a `.sqlite.sql` body
     when the app supports SQLite;
   - prefix table names with the module name;
   - declare permissions in `permissions()`; a form checks one with `#[rwfw_macros::input(authorize =
     can(..))]` on its input, another route with `user.can(..)`.
4. Verify: `cargo check --workspace`, `cargo test --workspace`, `rwfw migrate`, then open the pages under
   `rwfw dev`.
