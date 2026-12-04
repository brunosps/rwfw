# Changelog

What changed in each RWFW release. Upgrade steps live in [UPGRADING.md](UPGRADING.md); the plan for upcoming
releases is in [docs/ROADMAP.md](docs/ROADMAP.md). Releases up to 0.1.0-alpha.7 are described only by their
git history (`git log v0.1.0-alpha.6..v0.1.0-alpha.7`, and so on).

## Unreleased (0.1.0-alpha.8)

### Changed

- Shared props moved from `rwfw_core::inertia::shared` to `rwfw_core::view::shared`.
  `InertiaSharedProps` is now `SharedProps`, and `inertia_shared_middleware` is now
  `shared_props_middleware`. (R01)
- The `auth` module and the generated `shop` example redirect with `Redirect::to(..).with_*(..)`.

### Added

- `rwfw_core::view::RedirectExt`: `with_success`, `with_error`, `with_info` and `with_flash` on axum's
  `Redirect`. Exported from the prelude together with `FlashData`.
- `docs/ROADMAP.md`: what RWFW takes from Laravel Rust, and in which order.

### Deprecated

- `rwfw_core::inertia` (the whole module) is a compatibility shim, removed in 0.1.0-alpha.9. See
  [UPGRADING.md](UPGRADING.md#010-alpha7--010-alpha8).
