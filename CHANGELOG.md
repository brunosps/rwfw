# Changelog

What changed in each RWFW release. Upgrade steps live in [UPGRADING.md](UPGRADING.md); the plan for upcoming
releases is in [docs/ROADMAP.md](docs/ROADMAP.md). Releases up to 0.1.0-alpha.7 are described only by their
git history (`git log v0.1.0-alpha.6..v0.1.0-alpha.7`, and so on).

## Unreleased (0.1.0-alpha.8)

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

### Added

- `rwfw_core::view::RedirectExt`: `with_success`, `with_error`, `with_info` and `with_flash` on axum's
  `Redirect`. Exported from the prelude together with `FlashData`.
- `rwfw_core::auth::session_token_hash`, for apps that write `auth_sessions` rows themselves. (S01)
- `docs/AUTH.md`: sessions and the sign-in switches. Generated apps list the three switches in their
  config.
- `docs/ROADMAP.md`: what RWFW takes from Laravel Rust, and in which order.

### Deprecated

- `rwfw_core::inertia` (the whole module) is a compatibility shim, removed in 0.1.0-alpha.9. See
  [UPGRADING.md](UPGRADING.md#010-alpha7--010-alpha8).
