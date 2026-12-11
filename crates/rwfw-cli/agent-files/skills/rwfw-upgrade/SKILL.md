---
name: rwfw-upgrade
description: "Move an RWFW app to another RWFW version, or switch where it gets RWFW from (crates.io, a Git tag, a local path). Use when bumping rwfw-core or any other RWFW crate."
---
<!-- rwfw:generated -->

1. Change every RWFW crate at once, in every `Cargo.toml` (the workspace, `crates/app`, each module): the
   same version and the same source. `rwfw docs distribution` shows the forms each source takes.
2. Run `cargo update -p rwfw-core` so `Cargo.lock` moves too.
3. Run `rwfw docs upgrading` (it now reads the new version) and apply each step between the old version
   and the new one. `rwfw docs changelog` lists the rest of what changed.
4. Run `rwfw agents sync` to refresh this app's agent instructions and skills. An app whose `main.rs`
   does not call `rwfw_core::process::run` moves to it as the upgrading guide says: job workers need
   it (the `rwfw-jobs` skill).
5. Verify: `cargo check --workspace`, `cargo test --workspace`, `rwfw migrate`, then `rwfw dev`.
