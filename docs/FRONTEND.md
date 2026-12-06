# Frontend Guide — Hotwire + MiniJinja (zero npm)

RWFW renders HTML **on the server** with [MiniJinja](https://github.com/mitsuhiko/minijinja) templates and
drives the browser with **Hotwire** (Turbo + Stimulus). There is no React, no Inertia, no V8 SSR, and
**no npm/Node** anywhere — `cargo` is the only toolchain. The view layer stays plain HTML, so anyone who
knows HTML/CSS can work on it.

> Why this stack? See the decision record in [FRONTEND_NPM_FREE.md](FRONTEND_NPM_FREE.md).

Paths below use `crates/<app>` — that is `crates/rwfw-app` in this repo's dogfood and `crates/app` in a
generated app. Module paths are `crates/modules/<module>`.

---

## Rendering a page

A route handler takes the `View` extractor and calls `v.render("<module>/<page>", props)`. Props are a
`serde_json::Value`; the template name maps to a `.html.j2` file under the module's `web/templates`.

```rust
// crates/modules/home/src/routes/index.rs
use axum::response::Response;
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(v: View) -> Response {
    v.render(
        "home/index",
        serde_json::json!({ "title": "Welcome to RWFW", "description": "Zero npm." }),
    )
}
```

```jinja
{# crates/modules/home/web/templates/index.html.j2 #}
{% extends "layouts/app.html.j2" %}
{% block title %}{{ title }}{% endblock %}
{% block content %}
  <h1 class="text-4xl font-bold mb-4">{{ title }}</h1>
  <p class="text-lg text-gray-600">{{ description }}</p>
{% endblock %}
```

**Template resolution.** `"home/index"` → the `home` module's `web/templates/index.html.j2`. App-level
templates (layouts, components) live in `crates/<app>/web/templates/`. Each crate exposes its `web/` dir
via `web_root()` (using `CARGO_MANIFEST_DIR`), so resolution is independent of the working directory and
works the same in dev, tests, and the production container.

**Shared props.** Middleware injects these into every template automatically — no need to pass them:

| Prop | Contents |
|---|---|
| `auth` | `{ user: { id, name, email }, roles, permissions }` or null |
| `flash` | one-shot `{ success, error, info }` from the previous request |
| `errors` | validation errors (`{ field: "message" }`) |
| `csrf_token` | the CSRF token for forms / the `<meta>` tag |
| `modules` | navigation items from every registered module |

Layouts use them, e.g. the app layout renders the sidebar from `modules` and the signed-in user from `auth`.

They are built by `rwfw_core::view::shared::shared_props_middleware` and stored as the
`rwfw_core::view::shared::SharedProps` request extension (a JSON object). To add an app-wide prop, write a
middleware that runs inside it and edits the extension:

```rust
use axum::{extract::Request, middleware::Next, response::Response};
use rwfw_core::view::shared::SharedProps;

async fn locale_prop(mut request: Request, next: Next) -> Response {
    if let Some(SharedProps(props)) = request.extensions_mut().get_mut::<SharedProps>() {
        props["locale"] = serde_json::json!("pt-BR");
    }
    next.run(request).await
}
```

**Redirect with a flash message.** `RedirectExt` (in the prelude) adds a one-shot message to axum's
`Redirect`; the next page receives it as `flash` and the `<x-flash>` component renders it:

```rust
use rwfw_core::prelude::*; // Redirect + RedirectExt

Redirect::to("/blog/posts").with_success("Post deleted")
Redirect::to("/auth/login").with_error("Unknown SSO provider")
Redirect::to("/settings").with_info("Nothing changed")
```

---

## Forms & validation

HTML forms post normally; the handler takes the `Form` extractor (not JSON). On validation failure the same
template is re-rendered at **422** with `errors` and `old` (the submitted values).

```rust
// POST /blog/posts  (crates/modules/blog/src/routes/posts/index.rs)
async fn post(
    State(state): State<AppState>,
    user: CurrentUser,
    v: View,
    Form(input): Form<CreatePostInput>,
) -> Response {
    let (title, body) = (input.title.clone(), input.body.clone());
    match use_case.execute(&repo, user.id, input).await {
        Ok(output) => Redirect::to(&format!("/blog/posts/{}", output.post.id)).into_response(),
        Err(AppError::Validation(errors)) => v.render_status(
            StatusCode::UNPROCESSABLE_ENTITY,
            "blog/create",
            serde_json::json!({
                "errors": rwfw_core::validation::first_messages(errors),
                "old": { "title": title, "body": body }
            }),
        ),
        Err(error) => error.into_response(),
    }
}
```

```jinja
{# crates/modules/blog/web/templates/create.html.j2 #}
<form method="post" action="/blog/posts" class="space-y-6">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <x-field name="title" label="Title" :value="old.title | default('')" />
  <x-field name="body" label="Content" type="textarea" :value="old.body | default('')" />
  <button type="submit" data-turbo-submits-with="Creating...">Create Post</button>
</form>
```

- **CSRF** — every form includes `<input type="hidden" name="_csrf" value="{{ csrf_token }}">`. Turbo also
  echoes the `<meta name="csrf-token">` token as the `X-CSRF-Token` header, which the middleware verifies
  (double-submit) on `POST`/`PUT`/`PATCH`/`DELETE`. JSON requests and SSO callbacks are exempt.
- **Edit** — HTML can't issue `PUT`, so edit forms `POST` to the edit route (the handler maps it to update).
- **Delete** — use a Turbo link: `<a href="/blog/posts/{{ post.id }}" data-turbo-method="delete"
  data-turbo-confirm="Are you sure?">Delete</a>` (Turbo sends a real `DELETE` with the CSRF header).
- `data-turbo-submits-with="..."` gives the submit button a busy label with no JS.

---

## Components (`<x-...>`)

A component is a folder `web/templates/components/<name>/index.html.j2` declaring its props with a leading
`{#def ... #}` comment. Use it as an HTML tag; the compiler (`rwfw_core::view::tags`) rewrites it to a
MiniJinja include.

```jinja
{# crates/<app>/web/templates/components/field/index.html.j2 #}
{#def name, label, type="text", value="", required=true #}
<div>
  <label for="{{ name }}" class="block text-sm font-medium text-gray-700">{{ label }}</label>
  {% if type == "textarea" %}
  <textarea id="{{ name }}" name="{{ name }}" {% if required %}required{% endif %}>{{ value }}</textarea>
  {% else %}
  <input id="{{ name }}" name="{{ name }}" type="{{ type }}" value="{{ value }}" {% if required %}required{% endif %}>
  {% endif %}
  {% if errors[name] %}<p class="mt-1 text-sm text-red-600">{{ errors[name] }}</p>{% endif %}
</div>
```

```jinja
{# usage #}
<x-field name="email" label="Email" type="email" :value="old.email | default('')" />
```

- **Props** — `prop="value"` is a string literal; `:prop="expr"` is a MiniJinja expression. Defaults come
  from `{#def ... #}`.
- **Default slot** — the tag body is available as `{{ content }}`.
- **Named slots** — `<x-slot name="actions">…</x-slot>` inside the tag is rendered with `{{ slots.actions }}`.
- **Attribute bag** — undeclared attributes are collected and rendered (with class-merge) via the `attrs`
  filter, e.g. a button component:

  ```jinja
  {#def kind="primary" #}
  <button {{ __attrs | attrs(class="btn btn-" ~ kind) }}>{{ content }}</button>
  ```
  `<x-button kind="danger" id="go">Delete</x-button>` → `<button class="btn btn-danger" id="go">Delete</button>`.

**Catalog.** In development, `GET /components` lists every discovered component and its declared props
(a lightweight, npm-free "Storybook").

---

## Interactivity (Hotwire)

- **Turbo Drive** is loaded automatically and intercepts link clicks and form submits to give SPA-like
  navigation without a full reload — no JS to write.
- **Stimulus** is started in the shell (`window.Stimulus = Application.start()`). For custom behaviour, add
  a controller (a small JS file under the app's `web/`), register it in the shell's `<script type="module">`,
  and wire it in HTML with `data-controller="..."` / `data-action="..."`.
- For third-party Web Components (e.g. a date picker), vendor the single ESM file and add it to the import
  map — still no npm.

---

## Turbo Frames and fragments

A link or form inside `<turbo-frame id="results">` makes Turbo send the request with the header
`Turbo-Frame: results`, look for `turbo-frame#results` in the response and swap only that frame. Name a
template block like the frame and put the frame **inside** the block:

```jinja
{% extends "layouts/app.html.j2" %}
{% block content %}
  <h1>Posts</h1>
  {% block results %}
  <turbo-frame id="results">
    {% for post in posts %}{% include "blog/posts/_card.html.j2" %}{% endfor %}
    <a href="?page={{ next_page }}">Next</a>
  </turbo-frame>
  {% endblock %}
{% endblock %}
```

The handler does not change: `v.render("blog/posts/index", props)` answers a request from that frame with
the `results` block alone, and any other request with the full page. The view sends only the block when
all of these hold, and the full page otherwise (Turbo then trims it in the browser, as it always could):

- the frame id is a valid block name (`results`, `post_form`; a hyphen, as in `post-form`, never matches);
- the template, layouts included, has that block;
- the block's HTML contains `<turbo-frame id="results">` (a frame *around* the block does not count);
- the block's HTML appears verbatim in the full page rendered with the same props;
- the page does not set `<meta name="turbo-visit-control" content="reload">`, which Turbo reads from the
  `<head>` a fragment does not have.

The fourth rule is a safety rule. The header comes from the client, and a block rendered on its own ignores
the `if` or `for` around it: a block inside `{% if user.is_admin %}` would otherwise be served to anyone
who asks for it. Keep the condition inside the block. A block inside a `for` loop never qualifies.

`render_status` works the same way, so a form inside a frame that fails validation gets its block back with
status 422. Every response from `render` and `render_status` carries `Vary: Turbo-Frame`, so no cache hands
a fragment to a normal page load.

**Pick a block yourself** with `v.fragment(..)`, which also works for Turbo Stream payloads:

```rust
v.fragment("results").render("blog/posts/index", props)          // Response with the block only
let html = v.fragment("results").render_fragment("blog/posts/index", props); // String
```

The whole page is rendered first, so pass the page's props, not just the block's. A block that is not part
of the rendered page (inside a false `if`, inside a `for`) is a template error. For a payload built from
partial data, such as one new card in a list, keep a partial template and use `render_fragment` on it (see
the next section).

`v.turbo_frame()` returns the `Turbo-Frame` header. Use it when the frame id cannot be a block name, for
example a per-record frame `post_{{ post.id }}`:

```rust
if v.turbo_frame().is_some() {
    return v.fragment("form").render("blog/posts/edit", props);
}
v.render("blog/posts/edit", props)
```

A working example is the demo module's `/demo/frames` page (`crates/modules/demo`).

---

## Real-time (Turbo Streams over SSE)

`AppState` carries a broadcast channel. An SSE endpoint streams `<turbo-stream>` fragments; the page
subscribes with `<turbo-stream-source>`.

```rust
// GET /blog/posts/stream  (crates/modules/blog/src/routes/posts/stream.rs)
async fn get(State(state): State<AppState>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let receiver = state.broadcaster.subscribe();
    let stream = BroadcastStream::new(receiver)
        .filter_map(|m| m.ok().map(|html| Ok(Event::default().data(html))));
    Sse::new(stream).keep_alive(KeepAlive::default())
}
```

```rust
// when a post is created, broadcast a prepend
let card = v.render_fragment("blog/posts/_card", serde_json::json!({ "post": output.post }));
let stream = rwfw_core::view::turbo::TurboStream::new(
    rwfw_core::view::turbo::TurboAction::Prepend, "posts", card,
).render();
let _ = state.broadcaster.send(stream);
```

```jinja
{# the list page #}
<div id="posts" class="space-y-4">
  {% for post in posts %}{% include "blog/posts/_card.html.j2" %}{% endfor %}
</div>
<turbo-stream-source src="/blog/posts/stream"></turbo-stream-source>
```

Anyone viewing the list sees new posts appear live, with no client framework.

---

## Assets & the shell

The base layout loads native ES modules from files — no bundler, and no inline script:

```jinja
{# crates/<app>/web/templates/layouts/base.html.j2 #}
<head>
  <meta name="csrf-token" content="{{ csrf_token }}">
  <link rel="stylesheet" href="/assets/app.css">
  <link rel="modulepreload" href="/vendor/turbo.min.js" integrity="sha384-...">
  <link rel="modulepreload" href="/vendor/stimulus.min.js" integrity="sha384-...">
  <script type="module" src="/assets/boot.js"></script>
</head>
```

```js
// crates/<app>/web/assets/boot.js
import "/vendor/turbo.min.js"
import { Application } from "/vendor/stimulus.min.js"
import ReactiveController from "/assets/reactive.js"
window.Stimulus = Application.start()
window.Stimulus.register("reactive", ReactiveController)
```

- **No inline scripts.** Every script comes from a file, so the CSP can use `script-src 'self'` without
  `'unsafe-inline'` — the config generated by `rwfw new app` does exactly that
  (`rwfw_core::config::STRICT_CONTENT_SECURITY_POLICY`). An inline `<script>`, an inline import map or an
  `onclick=` attribute will be blocked; put the code in `web/assets/` and load it with `src`.
- **Import by path.** There is no import map, so modules import the served path, not a bare specifier:
  `import { Controller } from "/vendor/stimulus.min.js"`. Register app controllers from `boot.js` (or from
  another module it imports).
- **Vendored JS** — `web/vendor/turbo.min.js` and `web/vendor/stimulus.min.js`, pinned with SHA-384
  integrity in `web/vendor.lock`. Served at `/vendor/*`. The layout's `modulepreload` links carry the same
  integrity values, so a modified file is refused by the browser; update `vendor.lock` and the layout
  together when a vendored file changes.
- **CSS** — `web/assets/app.css`, compiled by the **Tailwind standalone binary** (no PostCSS/npm). Served
  at `/assets/*`.

---

## Dev / build / run

All `cargo`, no npm:

```bash
rwfw dev      # local Cargo dev build; Rust auto-restart if cargo-watch exists
rwfw build    # = cargo build --release -p <app>
rwfw migrate
rwfw seed admin --email admin@example.com --password rwfw-admin-123
```

Templates/CSS live reload over RWFW's development SSE endpoint. The production
image (`Dockerfile.prod`) is Rust-only and serves `web/` from disk.

---

## Testing

- **Integration tests** (`crates/rwfw-app/tests/`) spawn the real app and drive it with `reqwest`
  (cookie-aware), asserting rendered HTML, redirects, `422` re-renders, CSRF, sessions, and SSE. They are
  gated behind `RWFW_TEST_DATABASE_URL` (point it at Postgres; e.g. `docker compose -f compose.dev.yaml up -d db`).
- **Browser e2e** (`crates/rwfw-app/tests/e2e.rs`) drives headless Chromium with
  [`chromiumoxide`](https://crates.io/crates/chromiumoxide) — **no Playwright/Node**. It runs under the strict CSP,
  verifying that Turbo and Stimulus boot without `'unsafe-inline'` and that Turbo Drive navigates without a
  full reload. Gated behind `RWFW_E2E=1`; with it set, a Chromium that fails to launch fails the test.

```bash
RWFW_TEST_DATABASE_URL=postgres://rwfw:rwfw@localhost:54329/rwfw_test cargo test --workspace
RWFW_E2E=1 RWFW_TEST_DATABASE_URL=... cargo test -p rwfw-app --test e2e
```
