---
name: rwfw-scaffold
description: "Generate RWFW code with rwfw generate model or rwfw generate scaffold, or change the templates in .rwfw/templates that the generators use. Use when the user asks for a CRUD, a model or a resource."
---
<!-- rwfw:generated -->

1. Run `rwfw docs cli-contract` for the commands and field types, and `rwfw docs template-contract` before
   editing `.rwfw/templates`. Both are the version of RWFW this app uses.
2. Generate into an existing module (`--module <name>`); create the module first with
   `rwfw new module <name>` when there is none.
3. The generator writes a new migration, for Postgres and for SQLite, and its down. Review them before
   `rwfw migrate`. To change one after it ran on this machine only: `rwfw migrate rollback`, edit,
   `rwfw migrate`; once it ran anywhere else, add a new migration instead.
4. It also writes the model's factory (`src/factories/` of the module) and, for a scaffold, a test of the
   pages in `crates/app/tests/<module>_<resource>.rs`. Keep the test passing when you change the pages;
   `rwfw docs testing` covers factories and asserts.
   The generated code reads and writes through SeaORM; a query it cannot say goes through `sql!`
   (`rwfw docs sql`). In an app with tenants, protect the new table in its Postgres migration
   (`rwfw_protect`) and have the handlers take `db: ScopedDb` (`rwfw docs tenancy`).
5. Verify: `cargo test --workspace`, `rwfw migrate`, then create, edit and delete a record under
   `rwfw dev`.
