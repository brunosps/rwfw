# Upgrading RWFW

Each section lists what an app has to change when it moves its RWFW tag. Breaking changes ship with a
compatibility shim for one alpha when that is cheap; the section says when the shim goes away.

## 0.1.0-alpha.7 → 0.1.0-alpha.8

### The `inertia` module is now `view::shared` + `RedirectExt`

The React/Inertia renderer left RWFW a while ago; what stayed under `rwfw_core::inertia` was the shared props
and the flash redirects. They moved to their real home. **`rwfw_core::inertia` still compiles in alpha.8 as a
shim and is removed in alpha.9.** Only the `Inertia` struct emits a deprecation warning: Rust does not warn on
deprecated re-exports, so `InertiaSharedProps` keeps compiling silently until alpha.9. Search for it.

| Before | After |
|---|---|
| `rwfw_core::inertia::shared::InertiaSharedProps` | `rwfw_core::view::shared::SharedProps` |
| `rwfw_core::inertia::shared::inertia_shared_middleware` | `rwfw_core::view::shared::shared_props_middleware` |
| `rwfw_core::inertia::{SharedData, shared::FlashData, ...}` | `rwfw_core::view::shared::{SharedData, FlashData, ...}` |
| `Inertia::redirect(url)` | `Redirect::to(url).into_response()` |
| `Inertia::redirect_with_success(url, msg)` | `Redirect::to(url).with_success(msg)` |
| `Inertia::redirect_with_error(url, msg)` | `Redirect::to(url).with_error(msg)` |
| `Inertia::redirect_with_info(url, msg)` | `Redirect::to(url).with_info(msg)` |
| `inertia.redirect_back_with_errors(errors)` | no direct replacement yet; a session-based redirect back arrives with `#[rwfw::input]` (roadmap R12). Re-render the form with `v.render_status(422, ..)` meanwhile. |

`SharedProps` is the same type the shim exports as `InertiaSharedProps`, so a middleware that reads or
edits the extension keeps working during the transition, whichever name it uses.

`Redirect` is axum's (`axum::response::Redirect`), and `RedirectExt` lives in `rwfw_core::view`. Both are in
`rwfw_core::prelude`.

Mechanical part, from the app root (review the diff afterwards):

```bash
# shared props
grep -rl --include=*.rs 'InertiaSharedProps\|inertia_shared_middleware\|rwfw_core::inertia::' crates \
  | xargs -r sed -i -E \
    -e 's/rwfw_core::inertia::shared::InertiaSharedProps/rwfw_core::view::shared::SharedProps/g' \
    -e 's/\bInertiaSharedProps\b/SharedProps/g' \
    -e 's/rwfw_core::inertia::shared::inertia_shared_middleware/rwfw_core::view::shared::shared_props_middleware/g' \
    -e 's/rwfw_core::inertia::shared::/rwfw_core::view::shared::/g'

# single-line redirect calls whose first argument has no comma
grep -rl --include=*.rs 'Inertia::redirect' crates \
  | xargs -r sed -i -E \
    -e 's/Inertia::redirect_with_(success|error|info)\(([^,]+), /Redirect::to(\2).with_\1(/g' \
    -e 's/Inertia::redirect\(([^()]*)\)/Redirect::to(\1).into_response()/g' \
    -e 's/use rwfw_core::inertia::Inertia;/use rwfw_core::view::RedirectExt;/'
```

Then by hand:

- calls the regex skipped (multi-line, or a first argument such as `&format!("/x/{}", id)`):
  `grep -rn 'Inertia::' crates`;
- make sure each touched file imports `axum::response::Redirect` (and `IntoResponse` where
  `.into_response()` appeared), or uses `rwfw_core::prelude::*`;
- `cargo check`.
