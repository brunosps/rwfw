---
name: rwfw-scaffold
description: "Generate RWFW code with rwfw generate model or rwfw generate scaffold, or change the templates in .rwfw/templates that the generators use. Use when the user asks for a CRUD, a model or a resource."
---
<!-- rwfw:generated -->

1. Run `rwfw docs cli-contract` for the commands and field types, and `rwfw docs template-contract` before
   editing `.rwfw/templates`. Both are the version of RWFW this app uses.
2. Generate into an existing module (`--module <name>`); create the module first with
   `rwfw new module <name>` when there is none.
3. The generator writes a new migration. Review it before `rwfw migrate`: once it runs, it can no longer be
   edited.
4. Verify: `cargo check --workspace`, `rwfw migrate`, then create, edit and delete a record under
   `rwfw dev`.
