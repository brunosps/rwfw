# Changelog

What changed in each RWFW release. Upgrade steps live in [UPGRADING.md](UPGRADING.md); the plan for upcoming
releases is in [docs/ROADMAP.md](docs/ROADMAP.md). Releases up to 0.1.0-alpha.7 are described only by their
git history (`git log v0.1.0-alpha.6..v0.1.0-alpha.7`, and so on).

## Unreleased

### Added

- Turbo Frame requests get only the template block named like the frame (`Turbo-Frame: results` →
  `{% block results %}`) when the block holds `<turbo-frame id="results">` and appears verbatim in the
  rendered page; otherwise the full page, as before. (R03)
- `View::fragment("block")` renders one block of a template as it appears in the page, for `render`,
  `render_status` and `render_fragment`. `View::turbo_frame()` returns the `Turbo-Frame` header, and
  `rwfw_core::view::TURBO_FRAME` names it. (R03)
- Demo page `/demo/frames`. (R03)

### Changed

- Responses from `View::render` and `View::render_status` carry `Vary: Turbo-Frame`. (R03)

## 0.1.0-alpha.9 (2026-12-06)

### Added

- `rwfw docs [<topic>] [--path]` prints the guides of the RWFW version in `Cargo.lock`, read from the
  `rwfw-core` that `cargo metadata` resolves. Two `rwfw-core` in one app are now an error that names
  both, instead of a type mismatch far from the cause. (R02)
- `rwfw agents sync` writes the RWFW block in `AGENTS.md` and `CLAUDE.md` and the `rwfw-module`,
  `rwfw-frontend`, `rwfw-auth`, `rwfw-scaffold` and `rwfw-upgrade` skills in `.agents/skills/` and
  `.claude/skills/`, leaving everything else (the `dev-workflow` block and skills included) alone. (R02)
- Generated apps ship those files and a README section, "Working with Coding Agents". (R02)
- `rwfw-core` packages its guides under `docs/`. (R02)
- `docs/MODULES.md`: a module end to end (registration, file-based routes, migrations, permissions,
  templates, `rwfw new module`). (R02)

### Changed

- The generated config points at `rwfw docs auth` instead of `docs/AUTH.md`, a file the app does not
  have. The generated README names the migration ledger correctly (`rwfw_migrations`).
- `crates/rwfw-cli/template-assets/` holds symlinks instead of copies.

### Removed

- `rwfw_core::inertia`, the compatibility shim kept for one alpha: `Inertia`, `inertia::shared` and
  `prelude::Inertia`. Use `rwfw_core::view::shared` and `RedirectExt`, as in the 0.1.0-alpha.8 notes of
  `UPGRADING.md`. (R01)
- `scripts/sync-cli-template-assets.sh`, which the symlinks made unnecessary.

## 0.1.0-alpha.8 (2026-12-05)

### Security

- `auth_sessions.token` stores the SHA-256 of the session cookie instead of the cookie, and lookups
  compare the hash. A copy of the table no longer works as a set of cookies. Migration
  `202612050001_hash_session_tokens` converts existing rows on Postgres and drops them on SQLite. (S01)
- `auth.password_login`, `auth.registration` and `auth.sso` turn the sign-in routes off (404). (S01)

### Changed

- Shared props moved from `rwfw_core::inertia::shared` to `rwfw_core::view::shared`.
  `InertiaSharedProps` is now `SharedProps`, and `inertia_shared_middleware` is now
  `shared_props_middleware`. (R01)
- The `auth` module and the generated `shop` example redirect with `Redirect::to(..).with_*(..)`.
- An `auth:` config section that does not parse turns the sign-in routes off and logs an error, instead
  of falling back to the defaults silently. (S01)
- `rwfw new app` outside a RWFW checkout makes the app depend on the crates.io release of the CLI,
  pinned exactly (`=0.1.0-alpha.8`). `rwfw new module` falls back to the same pin.

### Added

- `rwfw_core::view::RedirectExt`: `with_success`, `with_error`, `with_info` and `with_flash` on axum's
  `Redirect`. Exported from the prelude together with `FlashData`.
- `rwfw_core::auth::session_token_hash`, for apps that write `auth_sessions` rows themselves. (S01)
- `docs/AUTH.md`: sessions and the sign-in switches. Generated apps list the three switches in their
  config.
- `docs/ROADMAP.md`: what RWFW takes from Laravel Rust, and in which order.
- RWFW is on crates.io: `rwfw-core`, `rwfw-shared`, `rwfw-macros`, `mod-auth`, `rwfw-tauri` and
  `rwfw-cli` (`cargo install rwfw-cli --version 0.1.0-alpha.8`). The dogfood app and the example
  modules are `publish = false`. Release steps in `docs/DISTRIBUTION.md`.
- `scripts/set-version.sh` and `scripts/sync-cli-template-assets.sh`.

### Removed

- `rwfw_tauri::serve_in_background`, which booted the dogfood app and tied `rwfw-tauri` to it. Use
  `serve_in_background_with(config, my_app::build_router)`; `desktop::attach` is unchanged.

### Deprecated

- `rwfw_core::inertia` (the whole module) is a compatibility shim, removed in 0.1.0-alpha.9. See
  [UPGRADING.md](UPGRADING.md#010-alpha7--010-alpha8).
