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
| `app_title` | the app's name (`app.title`, default `RWFW`) |
| `locale` | the language of the request, `app.locale` unless the app chooses ([I18N.md](I18N.md)) |
| `app_url` | the app's public URL (`app.url`), without the trailing slash, or null |
| `is_development` | `true` under `RWFW_ENV=development` |

Layouts use them, e.g. the app layout renders the sidebar from `modules` and the signed-in user from `auth`.

They are built by `rwfw_core::view::shared::shared_props_middleware` and stored as the
`rwfw_core::view::shared::SharedProps` request extension (a JSON object). To add an app-wide prop, write a
middleware that runs inside it and edits the extension:

```rust
use axum::{extract::Request, middleware::Next, response::Response};
use rwfw_core::view::shared::SharedProps;

async fn support_prop(mut request: Request, next: Next) -> Response {
    if let Some(SharedProps(props)) = request.extensions_mut().get_mut::<SharedProps>() {
        props["support_email"] = serde_json::json!("help@example.com");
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

## Links and redirects

Write internal links with `route()` in templates and redirects with `route!` in Rust. Both take the route's
full path pattern, as the app mounts it, and fill its parameters:

```jinja
<a href="{{ route('/blog/posts/{id}', id=post.id) }}">{{ post.title }}</a>
<a href="{{ route('/auth/register', return_to=return_to) }}">Register</a>
<x-button :href="route('/blog/posts/{id}/edit', id=post.id)">Edit</x-button>
```

```rust
use rwfw_macros::route;

Redirect::to(&route!("/blog/posts/{id}", id = post.id))
Redirect::to(&route!("/auth/login", return_to = target)).with_error("Sign in first")
```

**The boot checks every link.** `RwfwApp::build()` builds the app's route table and fails when a link names
no route, with the whole list:

```text
route check failed: 2 links to fix
  crates/modules/blog/web/templates/posts/show.html.j2:12  route("/blog/post/{id}")
      no such route; did you mean "/blog/posts/{id}"?
  crates/modules/blog/src/routes/posts/index.rs:67  route!("/blog/posts/{post_id}")
      no such route; did you mean "/blog/posts/{id}"?
```

- It reads every `route!` linked into the binary.
- It reads every `route('…')` whose path is a string literal, in the templates of every layer: the disk
  overlay, the app, the modules and the embedded copy, components and `:attr` expressions included.
  `{# … #}` and `{% raw %}` are skipped.
- A literal call must also give every parameter.

Renaming a route file or a module stops the boot with the links to fix, instead of a user getting a 404. The
test suite catches it too, because the tests build the app. A path held in a variable (`route(path)`) is
checked when it renders, and so is a template edited while the dev server runs. Hand-written URLs keep
working; the check only covers `route()` and `route!`.

**Parameters, query and encoding.**

- **Parameters.**
  - The keyword named after a parameter fills it (`id=`).
  - A catch-all `{*path}` takes `path=` and keeps its slashes.
  - In Rust, write `id = expr`, or just `id`; a missing parameter is a compile error.
- **Query.** Any other keyword becomes the query string, sorted by name. In a template, an undefined or
  `none` value is left out, so `return_to=return_to` replaces
  `{% if return_to %}?return_to={{ return_to }}{% endif %}`.
- **Encoding.** Values are percent-encoded:
  - in the path, only `A-Z a-z 0-9 - . _ ~` stay as they are;
  - the query is form-encoded.

  A hand-written `?return_to={{ return_to }}` is escaped for HTML, not for the URL, so a `return_to`
  holding `&` loses everything after it.
- **Errors.** In a template, a parameter that is missing, undefined, `none` or empty is a render error, and
  so is a path the table does not have.
- **Output.** In an `.html.j2` template the URL comes out marked safe, with `&` written `&amp;`, so the HTML
  reads `href="/blog/posts/42"` (MiniJinja's escaping would write each `/` as `&#x2f;`).

**What the table holds.**

- **Module file routes**, under `/<module>`: `posts/[id].rs` is `/blog/posts/{id}`, and `index.rs` at the
  module root is `/blog`. The `rwfw_routes` macro declares them.
- **Routes a module writes by hand**, wrapped in `declare`: `.route(declare("/counter"), get(counter))`
  (MODULES.md). Without it the route works, but `route()` does not know it.
- **API routes**, under the module's `api_prefix`, the same way.
- **The framework's own:** `/health`, `/favicon.ico`, `/components`, `/vendor/{*path}`, `/assets/{*path}`
  and `/__rwfw/…`.
- **Routes the app mounts after `build()`** (`.route("/install.sh", ..)`, a `.merge(..)`), declared with
  `RwfwApp::declare_route("/install.sh")`.

The layouts keep `href="/"` and the `/auth/…` links written by hand. They cannot know whether the app mounts a
root route and `mod-auth`.

---

## Forms & validation

A form's handler takes an input struct marked `#[rwfw_macros::input]`. The attribute makes the struct an
extractor that authorizes the request, reads the body and validates it before the handler runs, so the
handler only sees input that is allowed and valid. The same struct validates the form live, as the user
leaves each field ([Live validation](#live-validation)).

```rust
// crates/modules/blog/src/use_cases/create_post.rs
#[rwfw_macros::input(authorize = can("blog.posts.create"))]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct CreatePostInput {
    #[validate(length(min = 1, max = 200, message = "Title is required"))]
    pub title: String,
    #[validate(length(min = 10, message = "Body must be at least 10 characters"))]
    pub body: String,
}

// POST /blog/posts  (crates/modules/blog/src/routes/posts/index.rs)
async fn post(
    State(state): State<AppState>,
    user: CurrentUser,
    input: CreatePostInput,
) -> Result<Response, AppError> {
    let repo = PostRepository::new(state.db.clone());
    let output = CreatePostUseCase.execute(&repo, user.id, input).await?;
    Ok(Redirect::to(&route!("/blog/posts/{id}", id = output.post.id)).into_response())
}
```

```jinja
{# crates/modules/blog/web/templates/create.html.j2 #}
<form method="post" action="{{ route('/blog/posts') }}" data-controller="precognition" class="space-y-6">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <x-field name="title" label="Title" :value="old.title | default('')" />
  <x-field name="body" label="Content" type="textarea" :value="old.body | default('')" />
  <button type="submit" data-turbo-submits-with="Creating...">Create Post</button>
</form>
```

The handler asks for `input: CreatePostInput`, with no `Form(..)` around it. Like every body extractor, it
goes last in the handler's arguments. `Form<CreatePostInput>` would compile too, but read the body without
`authorize` and the rules. The derives stay yours: the attribute adds none, and
`derive(Validate)` needs `validator = { version = "0.20", features = ["derive"] }` in the module's
`Cargo.toml`.

### Who may send it: `authorize`

`authorize` is required: a struct without it does not compile, and the error lists the rules.

- `anyone`: anyone, signed in or not (a contact form, the login form).
- `authenticated`: a signed-in user.
- `can("permission")`: a signed-in user with the RBAC permission. An admin has every permission, as with
  `CurrentUser::can`.
- The path of your own `async fn(&mut Authorize<'_>) -> Result<bool, AppError>`, for a rule about the
  resource. `Authorize` gives `user()`, `can(..)`, `state()`, `parts()` and `path::<T>().await`, the
  route's parameters as `Path<T>` reads them.

```rust
#[rwfw_macros::input(authorize = owns_post)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct UpdatePostInput { /* .. */ }

async fn owns_post(auth: &mut Authorize<'_>) -> Result<bool, AppError> {
    let Some(user_id) = auth.user().map(|user| user.id) else { return Ok(false) };
    let id: i32 = auth.path().await?;
    let repo = PostRepository::new(auth.state().db.clone());
    let post = repo.find_by_id(id).await.map_err(AppError::Internal)?;
    Ok(post.is_some_and(|post| post.author_id == user_id))
}
```

The rule runs before the body is read, so it cannot see what was sent. A rule that depends on the body
(who may grant the `owner` role) belongs in the use case, which returns `AppError::Forbidden`.

### Rules that need the app: `check`

`validator`'s rules are synchronous and see only the struct. A rule that asks the database, such as "email
already taken", goes in `check`, the path of an
`async fn(&Input, &mut Authorize<'_>) -> Result<(), AppError>`:

```rust
// crates/modules/auth/src/use_cases/register_user.rs
#[rwfw_macros::input(authorize = anyone, check = email_is_free)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct RegisterUserInput {
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
    #[validate(must_match(other = "password", message = "Passwords do not match"))]
    pub password_confirmation: String,
    // ..
}

async fn email_is_free(input: &RegisterUserInput, auth: &mut Authorize<'_>) -> Result<(), AppError> {
    if !auth.validates("email") || !validator::ValidateEmail::validate_email(&input.email) {
        return Ok(());
    }
    let repo = UserRepository::new(auth.state().db.clone());
    if repo.find_by_email(&input.email).await.map_err(AppError::Internal)?.is_some() {
        return Err(AppError::Validation(HashMap::from([(
            "email".to_string(),
            vec!["Email already taken".to_string()],
        )])));
    }
    Ok(())
}
```

- **Errors.** `Err(AppError::Validation(..))` gives errors of fields. Another `AppError` answers as usual
  (a database failure is a 500).
- **When it runs.** After the validation, whenever the body was read: on submit and in live validation.
  The values may have failed the validation, so the fn skips what it cannot look up (an empty or malformed
  email). Its errors join the validation's, after them: a field shows the validation's message first.
- **`auth.validates("email")`** is false only in live validation, for a field the user has not touched.
  A `check` that costs (a query, a call to another service) skips that field.
- **The handler runs only when `check` passes.** Two sign-ups with the same email at the same time both pass
  it, so the use case still handles the race (the unique index decides).
- mod-auth's own sign-up skips this check when `auth.email_confirmation` is on, where neither the form nor
  the live check may say whether an email has an account ([AUTH.md](AUTH.md), "Email confirmation").
- `Authorize` is the one of `authorize`: `user()`, `can(..)`, `state()`, `parts()`, `path::<T>().await`.

### The order: authorize, read, validate, check

1. **Authorize.** Nobody signed in and the rule says no: a page goes to
   `/auth/login?return_to=<the form's page>`, an API gets 401. Signed in and the rule says no: 403.
2. **Read** the body by its `Content-Type`. A form (`application/x-www-form-urlencoded`) fills a `Vec<T>`
   from a repeated field (`tags=a&tags=b`). JSON works too. Another type gets 415.
   - A value that does not fit its field is an error of that field: "Invalid value for price", or "The title
     field is required." when it is missing.
   - A body that names no field, such as broken JSON, gets 400.
3. **Validate** with `Validate::validate`.
4. **Check** with the input's `check`, when it has one.

A failure in 3 or 4 is `AppError::Validation`, with the errors of both.

Authorizing first is the order of Laravel's `FormRequest`: who may not send the form does not learn its
rules.

**An empty field.** In a form, an empty value of an `Option<T>` field is `None`, as with Laravel's
`ConvertEmptyStringsToNull`; a `String` field keeps `""`. A `validator` rule on an `Option` runs only on
`Some`, so a field that must be filled adds `required`:

```rust
// crates/modules/blog/src/use_cases/update_post.rs
#[validate(
    required(message = "Title is required"),
    length(min = 1, max = 200, message = "Title is required")
)]
pub title: Option<String>,
```

On a `String`, `rwfw_core::validation::not_blank` refuses an empty or blank value:

```rust
#[validate(custom(function = "rwfw_core::validation::not_blank", message = "Name is required"))]
pub name: String,
```

### A form with errors goes back to its page

When the answer is `AppError::Validation` and the request is an HTML form, the answer becomes
`303 See Other` back to the page the form was on, and that page gets:

- `errors`: `{field: first message}`;
- `old`: the fields as they were sent, as text. A repeated field is a list.

This covers the errors of `#[input]` (its `check` included) and the ones the handler or the use case
returns later, such as "wrong password".

A request is an HTML form when all of these hold:

- the method is not GET or HEAD;
- the body is a form (urlencoded or multipart);
- `Accept` does not ask for JSON;
- the path is outside `/api/`.

Anything else (a JSON body, `Accept: application/json`, `/api/*`) gets the 422 JSON:
`{"errors": {"field": ["message", ...]}, "code": "validation"}`.

**The page to go back to**, in this order:

1. the form's `_back` field, when it is a local path: it starts with `/` and has no `//`, `/\` or `://`
   (the rule of the login's `return_to`);
2. the `Referer`, when it is from the same origin (the request's host or `app.url`);
3. `/`.

The `Referer` is normally there: rwfw sends `Referrer-Policy: strict-origin-when-cross-origin`, and Turbo
sends the current page as the referrer of its fetch. A form inside a lazy frame, whose `src` is not the
page, or an app that sets `no-referrer`, adds `_back`:

```jinja
<input type="hidden" name="_back" value="{{ route('/settings') }}">
```

**With Turbo** the redirect to the page the user is on is a refresh. With the layout's morph tags (see
"Navigation policy") the page comes back with the errors in place and keeps its scroll. A form inside a
`<turbo-frame>` gets back only the frame (see "Turbo Frames and fragments").

**A page that reloads** posts its form with `data-turbo="false"`. That is a page with
`turbo-visit-control: reload`, such as the login and sign-up pages. With Turbo, the fetch that follows the
redirect would read the errors, and the reload after it would show the page without them.

### `old` in the template

- **Create form:** `old.title | default('')`.
- **Edit form:** `old.title | default(post.title)`. `default` replaces only what was not sent, so a field
  the user cleared comes back empty, as they left it.
- **Checkbox:** an unchecked box is not sent. Read it from `old` only after a submit with errors. `old` is
  `{}` on a page opened normally, so `if old` is false there:

```jinja
<input type="checkbox" name="active" value="on"
       {% if (old.active is defined) if old else post.active %}checked{% endif %}>
```

A prop the handler passes as `old` or `errors` replaces the shared one. Give the page's own data other
names.

**What never goes in `old`:**

- `_csrf`, `_method` and `_back`;
- any field with `password` in its name, or with the word `secret` (`client_secret`, not `secretary`);
- the names in `forms.secret_fields`. A name also covers the field inside brackets: `cpf` covers
  `cliente[cpf]`.

```yaml
forms:
  secret_fields: [cpf, cnpj]
```

`old` holds at most 64 KB. Above that the longest values are left out, and the log names them. A multipart
form gets `errors` back and no `old`.

**Where it is kept.** `errors`, `old` and the flash of `with_success`, `with_error` and `with_info` go in
the `rwfw_flash` table, which the core's own migration creates (`rwfw migrate`).

- The `rwfw_flash` cookie carries only a random token (HttpOnly, SameSite=Lax, 5 minutes). The table keeps
  its SHA-256.
- The next page reads the row once and deletes it. A prefetch does not read it.
- Without the table (an app updated without running `migrate`), the boot logs an error. A form with errors
  then gets the 422 JSON, and the flash is lost with a log line.

**Without `#[input]`.** A handler with axum's `Form<T>` keeps working, and gets `old` back too when it
returns `AppError::Validation`. A handler that renders the form again itself with
`v.render_status(422, ..)` keeps working: only `AppError::Validation` goes back.

### Live validation

A form that validates live shows the error of a field as the user leaves it, without a reload. Add
`data-controller="precognition"` to the form; its handler must take an `#[input]`:

```jinja
<form method="post" action="{{ route('/blog/posts') }}" data-controller="precognition">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <x-field name="title" label="Title" :value="old.title | default('')" />
  <x-field name="body" label="Content" type="textarea" :value="old.body | default('')" />
  <button type="submit">Create Post</button>
</form>
```

The controller (`web/assets/precognition.js`, registered in `boot.js`) sends the form with
`Precognition: true`. The route's `#[input]` authorizes, reads, validates and checks as on submit, answers
with the result, and the handler does not run. Nothing is saved, and nothing goes to the next page: the
flash, `errors` and `old` stay as they were.

**When it validates.**

- A field the user left changed (its `change` event): the controller validates it.
- A select, a checkbox or a radio: as soon as it changes.
- A field that shows an error: also while the user types in it, 400 ms after the last key, so the error
  goes as soon as it is fixed.

**What it validates.** Only the fields the user touched. A field that came back from the server with an
error (`aria-invalid="true"`) counts as touched. A field never touched never shows an error.

**What it sends.**

- The body is the whole form as `application/x-www-form-urlencoded`, like the submit, without its files.
  It goes as a POST to the form's `action`; `_method` stays in the body.
- The headers are `Precognition: true`, `Precognition-Validate-Only` (the touched fields, separated by
  commas), `Accept: application/json` and `X-CSRF-Token` (from the layout's
  `<meta name="csrf-token">`).
- One request at a time: a new one cancels the one before, and a submit cancels it too.

**Where the error goes.**

- `<x-field>` has a place for it: an element marked `data-precognition-error-for="<field name>"`, hidden
  when empty, with the text in its `[data-precognition-message]`.
- The input gets `aria-invalid="true"` and `aria-describedby` pointing at that element.
- Its classes swap between `data-valid-class` and `data-invalid-class`. These are classes the template
  already uses, so `app.css` needs no new rule.
- A form written by hand marks its own elements. Without a marked element, the controller only sets
  `aria-invalid` on the field:

```jinja
<input id="email" name="email" type="email" aria-describedby="email-error"
       data-invalid-class="border-rose-300" data-valid-class="border-slate-300"
       class="border {{ 'border-rose-300' if errors.email else 'border-slate-300' }}">
<p id="email-error" data-precognition-error-for="email"{% if not errors.email %} hidden{% endif %}>{{ errors.email }}</p>
```

Keep `display` classes (`flex`, `block`) off the marked element: Tailwind's `hidden` rule loses to them.
Put them on a child, as `<x-field>` does.

**The submit does not change.** It goes as without the controller, and a form with errors goes back to its
page ([above](#a-form-with-errors-goes-back-to-its-page)).

**The protocol** is Laravel's Precognition, so a page with its own JavaScript (or Laravel's client) can use
it without the controller:

- **Request:** the form's method and body, with `Precognition: true` and, optionally,
  `Precognition-Validate-Only: title,body`. Without that header every field is validated; an empty one
  validates none.
- **Valid:** `204 No Content` with `Precognition-Success: true`.
- **Invalid:** `422` with `{"errors": {"field": ["message", ...]}}`, the errors of any 422, without its
  `code`. A field covers the ones inside it: `author` covers `author.name` and `tags` covers `tags[0]`.
- **Every answer from the `#[input]`:** `Precognition: true`, `Vary: Precognition` and
  `Cache-Control: no-store`. Without permission: 401 or 403 JSON, with the same headers.

**A route without `#[input]` never gets the body.** A layer of the core (`rwfw_core::precognition`)
takes the body of a precognitive POST, PUT, PATCH or DELETE before the routes and keeps it for `#[input]`
alone. axum's `Form<T>` and `Json<T>` then refuse the request with 415, so a handler that would save never
runs.

- An answer without `Precognition: true` (the 415, or a handler that runs) is logged with the method and the
  path. The controller turns itself off for that form, with an error in the console.
- A handler with no body extractor at all still runs: never put the attribute on a form whose handler does
  not read its fields.
- The layer sits inside the CSRF check, which reads the `_csrf` field of the real body first. The
  controller sends the `X-CSRF-Token` header anyway.

**Limits.**

- serde stops at the first value that does not fit its field (a number field with letters). That error
  comes back even for a field the user has not touched, since the other fields went unchecked. The
  controller shows only the touched fields, so they look valid until the submit.
- Files are not sent, and nested names with wildcards (`users.*.email`) are not supported.
- A `check` runs on every field the user leaves; skip a costly part with `auth.validates(..)`.

### CSRF and the busy label

- **CSRF:** every form includes `<input type="hidden" name="_csrf" value="{{ csrf_token }}">`.
  - Turbo echoes the `<meta name="csrf-token">` token as the `X-CSRF-Token` header. A form posted without
    Turbo (`data-turbo="false"`, or before Turbo loads) sends the field instead.
  - On `POST`, `PUT`, `PATCH` and `DELETE`, the middleware checks the header, or else the field of a
    form-encoded body, against the cookie (double-submit).
  - A `multipart/form-data` form without Turbo has no header: its `_csrf` field must be the **first part** of
    the body, ending within the first 16 KiB, which browsers do when the field is the first in the form.
    Any other order is a 403 (`CSRF token missing: put the _csrf field first in a multipart form`).
  - JSON requests, `/api/*` and SSO callbacks are exempt.
  - **A page a shared cache may keep** (`Cache-Control: public` or `s-maxage`) goes without the cookie, or the
    cache would give one token to everybody. For the same reason it has no form and its layout does not print
    `csrf_token`: a form there answers 403. Send the person to a page of their own for the form.
- **Edit and delete:** a form with a `_method` field reaches the route's `PUT` or `DELETE` handler; see
  below.
- **Busy label:** `data-turbo-submits-with="..."` gives the submit button a busy label with no JS.

### A file: `<x-upload>`

A form with a file uses `<x-upload>`. The browser sends the file straight to the storage, with a progress bar,
and the form stays urlencoded: it carries only the ticket's token, in a hidden field of the same `name`.

```jinja
<form method="post" action="{{ route('/posts') }}">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <x-field name="title" label="Title" :value="old.title | default('')" />
  <x-upload name="cover" :url="route('/posts/uploads')" accept="image/png,image/jpeg" />
  {% if errors.cover %}<p>{{ errors.cover }}</p>{% endif %}
  <button type="submit">Save</button>
</form>
```

- `name` and `url` (the app's route that emits the ticket) are required; `accept`, `multiple` (one ticket and
  one hidden field per file) and `required` are optional. Two uploads on a page need two names.
- The component holds the form's submit while a file goes, and sends it when the last one ends. A
  stream's refresh of the page leaves it as it is, with its token.
- The handler confirms the token and claims the file: `rwfw docs storage`, "Direct upload". The app's
  `components/upload/index.html.j2` replaces the framework's.
- A multipart form posted to the server, for a client with no JavaScript, is `storage::Form` (`rwfw docs
  storage`, "The form posted to the server"): `enctype="multipart/form-data"`, and with `data-turbo="false"` the
  `_csrf` field first in the form.

### PUT, PATCH and DELETE from a form

HTML forms send only GET and POST. Keep `method="post"` and put the real method in a hidden `_method` field:
`rwfw_core::method_override` turns the request into that method before routing, so it reaches the route's
`.put(..)`, `.patch(..)` or `.delete(..)` handler.

```jinja
{# edit page: PUT /blog/posts/{id} #}
<form method="post" action="{{ route('/blog/posts/{id}', id=post.id) }}">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <input type="hidden" name="_method" value="put">
  <x-field name="title" label="Title" :value="post.title" />
  <button type="submit">Save</button>
</form>

{# post page: DELETE /blog/posts/{id} #}
<form method="post" action="{{ route('/blog/posts/{id}', id=post.id) }}" data-turbo-confirm="Delete this post?">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <input type="hidden" name="_method" value="delete">
  <button type="submit">Delete</button>
</form>
```

```rust
// crates/modules/blog/src/routes/posts/[id].rs
pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).put(put).delete(delete)
}
```

The same form works with Turbo, which posts it with `fetch` and `_method` in the body, without Turbo, and
with `data-turbo="false"`. Without Turbo the delete has no confirmation, as with Rails' `button_to`.
`rwfw generate scaffold` and the `rwfw new` examples write update and delete this way.

- Do not write `<form method="put">`. Turbo would send a PUT, but without Turbo the browser turns it into a
  GET with the fields in the URL.
- A link with `data-turbo-method="delete"` sends a real DELETE with Turbo, but without Turbo it is a GET to
  the resource. Prefer the form.
- `_method` is read only from a POST with a form-encoded body (`application/x-www-form-urlencoded`, the
  default) of up to 2 MiB, and only `put`, `patch` and `delete`, in any case. Another value leaves a POST; it
  never becomes a GET. A bigger body gets `413`. The query string, headers, JSON and `multipart/form-data`
  are not read: a form with a file upload stays on a POST route.
- Paths the CSRF check exempts (`/api/*`, SSO) keep their method, so every request `_method` changes goes
  through the CSRF check.
- The field stays in the body; `#[input]` and `Form<T>` ignore it, as they ignore `_csrf`.

**Where it runs.** Axum picks the handler by method before any `Router::layer` middleware runs, so
`RwfwApp::build()` returns the app as the fallback of an outer router that runs `method_override` first.
Routes, merges and layers added to the returned router keep working, but a `.fallback(..)` on it replaces
the whole app. Give the app's 404 page to `RwfwApp::fallback(handler)` instead (ARCHITECTURE.md).

---

## Components (`<x-...>`)

A component is a folder `web/templates/components/<name>/index.html.j2` declaring its props with a leading
`{#def ... #}` comment. Use it as an HTML tag; the compiler (`rwfw_core::view::tags`) rewrites it to a
MiniJinja include.

```jinja
{# crates/<app>/web/templates/components/field/index.html.j2, shortened #}
{#def name, label, type="text", value="", required=true #}
<div>
  <label for="{{ name }}" class="block text-sm font-medium text-gray-700">{{ label }}</label>
  <input id="{{ name }}" name="{{ name }}" type="{{ type }}" value="{{ value }}"
         aria-describedby="{{ name }}-error"{% if errors[name] %} aria-invalid="true"{% endif %}
         {% if required %}required{% endif %}>
  <div id="{{ name }}-error" data-precognition-error-for="{{ name }}"{% if not errors[name] %} hidden{% endif %}>
    <p class="mt-1 text-sm text-red-600" data-precognition-message>{{ errors[name] }}</p>
  </div>
</div>
```

The error's place is always there, hidden when empty, so [live validation](#live-validation) can fill it.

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
  With `:attr="expr"`, a number is written, `true` is the bare name (`disabled`), and `false` and `none` leave
  the attribute out. `aria-*` and `data-*` get `"false"`, and `aria-*` gets `"true"`.

**In a module.** A module's `web/templates/components/<name>/index.html.j2` (on disk, or compiled in with
`templates()`) is a component of the whole app: `<x-name>` finds it on any page. The tag has no namespace, so
two modules with the same component name clash (the first module wins) and the app's own
`web/templates/components/<name>/` wins over both.

**Catalog.** In development, `GET /components` lists every discovered component and its declared props
(a lightweight, npm-free "Storybook").

**The framework's own.** rwfw brings `<x-stream>` ("Real-time"), `<x-bell />` (`rwfw docs notifications`)
and `<x-upload>` ("A file: `<x-upload>`"), compiled into `rwfw-core`. The app's
`web/templates/components/stream/index.html.j2` replaces `<x-stream>`, as any app template replaces a lower
one.

---

## Interactivity (Hotwire)

- **Turbo Drive** is loaded automatically and intercepts link clicks and form submits to give SPA-like
  navigation without a full reload — no JS to write.
- **Stimulus** is started in the shell (`window.Stimulus = Application.start()`). For custom behaviour, add
  a controller (a small JS file under the app's `web/`), register it in the shell's `<script type="module">`,
  and wire it in HTML with `data-controller="..."` / `data-action="..."`.
- For a third-party library or Web Component (a chart, a date picker), `rwfw vendor add <package>` copies
  it into `web/vendor`, pinned — still no npm — and the import map lets code import it by its name. See
  [Third-party JavaScript](#third-party-javascript-rwfw-vendor).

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
status 422. Every response from `render` and `render_status` carries `Vary: Turbo-Frame` and
`Vary: X-Rwfw-Block` (a live page's blocks, [STREAMS.md](STREAMS.md#blocks)), so no cache hands a fragment to a
normal page load.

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

## Slow parts and polling

Two components, `<x-lazy>` and `<x-poll>`, build on frames and fragments. `rwfw new app` puts them in
`web/templates/components/`, with their Stimulus controllers in `web/assets/lazy.js` and
`web/assets/poll.js`, registered in `boot.js`.

### A slow part: `<x-lazy>`

The page answers at once, and the slow part loads from its own route once it is on screen:

```jinja
<x-lazy id="stats" :src="route('/dashboard/stats')">
  <div class="h-4 rounded bg-gray-200"></div>
  <x-slot name="error"><p>Could not load the stats.</p></x-slot>
</x-lazy>
```

- **The body is the skeleton**, shown until the part arrives.
- **The `error` slot** replaces the skeleton when the load fails: an error status (rwfw's `AppError`
  answers JSON, which Turbo would ignore, leaving the skeleton up for good), a network error, or HTML
  without the frame. Without the slot, a short default text shows. A failure after the first load keeps
  what is there.
- **Props:** `id` and `src` (required), `loading="lazy"` (`eager` loads as soon as the page opens) and
  `target="_top"`. Other attributes go to the frame; `class` adds to it.
- **Links inside navigate the page.** That is what `target="_top"` does; a plain frame would load the link
  inside itself.
- **A page morph keeps the part.** The frame has `refresh="morph"`. When a form redirects back to the page
  and Turbo morphs it (see "Navigation policy"), the frame keeps its content and reloads from `src`.
  Without it, the skeleton would come back until the part answered again.

The route answers with the frame. Give it a template that extends the layout and holds a block named
like the frame: a request from the frame gets the block alone (see "Turbo Frames and fragments"), and
someone who opens the URL gets a page.

```rust
async fn stats(v: View) -> Result<Response, AppError> {
    let stats = Stats::slow_query(&db).await?;
    Ok(v.render("dashboard/stats", json!({ "stats": stats })))
}
```

```jinja
{# dashboard/stats.html.j2 #}
{% extends "layouts/app.html.j2" %}
{% block content %}
  {% block stats %}
  <turbo-frame id="stats">{{ stats.orders }} orders today</turbo-frame>
  {% endblock %}
{% endblock %}
```

- **Guard the route like the page.** It is a route like any other: a page behind login needs its slow
  part behind login too.
- **Name the frame like a block.** The id must be a valid block name (`stats`, `order_totals`, not
  `order-totals`); otherwise the route sends the whole page and Turbo trims it in the browser.
- **An expired session takes the user to sign in.** The login page reloads the whole window (see
  "Navigation policy"), as it does for any other request.

### Polling: `<x-poll>`

A part of the page that reloads from `src` every `every` while the tab is visible:

```jinja
{% block export %}
<x-poll id="export" every="5s" :src="route('/exports/{id}', id=export.id)" :until="export.done">
  {{ export.progress }}%
</x-poll>
{% endblock %}
```

- **The body is the current state**, rendered with the page. The first reload comes after `every`; the
  page does not request the part again on entry. An empty body loads at once.
- **Props:** `id` and `src` (required), `every="10s"`, `until=false` and `target="_top"`. Other attributes
  go to the frame.
- **`every`** is a whole number and a unit: `500ms`, `10s`, `2m`. The minimum is `1s`. Anything else is a
  template error when the page renders.
- **`until` stops the polling.** The answer replaces what is inside the frame. While `until` is false, it
  carries the element the `poll` controller lives on; once `until` is true it does not, and the polling
  stops.
- **The page can poll itself.** With the `<x-poll>` inside a block named like its id, `src` can be the
  page's own URL: a poll gets the block alone. Give it a route of its own when the page does work the poll
  does not need.

The `poll` controller:

- sends one request at a time; the next wait starts when the answer arrives;
- sends nothing while the tab is hidden; back on the tab, a reload that is due goes at once;
- keeps the content when a poll fails (an error status, a network error, HTML without the frame) and
  doubles the wait after each failure in a row, up to five minutes; a success goes back to `every`;
- counts a reload it did not start, such as the one after a page morph, as a fresh answer;
- reloads at once on a page restored from Turbo's cache when the reload is due.

Each reload morphs the frame's content, so a field being typed in would lose its value. Keep forms out of
an `<x-poll>`, or give the field an `id` and `data-turbo-permanent`.

**The frame's own answer has no `src`.** Turbo refuses a matching frame whose `src` is the URL it came
from, and would empty the frame. Templates see the request's `Turbo-Frame` header as `turbo_frame`, and
both components leave `src` out when it is their id. The frame on the page keeps its `src`, because an
answer only replaces what is inside the frame.

Working examples are the demo module's `/demo/lazy` and `/demo/poll` pages (`crates/modules/demo`).

A part that changes because someone else, or a job, changed something does not need to poll: a live
page refreshes when the change is published ("Real-time").

---

## Navigation policy

The layouts decide how Turbo navigates: morph on refresh, prefetch on hover, which pages stay out of
Turbo's cache, and which links and forms leave Turbo. The demo module shows the first two at
`/demo/refresh` and `/demo/report`.

**Morph on refresh.** `layouts/base.html.j2` sets:

```html
<meta name="turbo-refresh-method" content="morph">
<meta name="turbo-refresh-scroll" content="preserve">
```

For Turbo, a form that redirects back to the exact URL the user is on (query string included) is a refresh
of the page. With these tags it morphs the page, changing only what differs, and keeps the scroll. A
redirect anywhere else is a normal visit. Each value is a block, so a page that wants the whole `<body>`
replaced and the scroll reset overrides them:

```jinja
{% block turbo_refresh_method %}replace{% endblock %}
{% block turbo_refresh_scroll %}reset{% endblock %}
```

An element that the morph must leave alone (a playing video, a third-party widget) gets an `id` and
`data-turbo-permanent`.

**Prefetch.** Turbo fetches a link after the pointer rests on it for 100 ms, sending
`X-Sec-Purpose: prefetch`, and uses that response if the user clicks within 10 s. It already skips links to
another origin, links with `target` or `download`, links to the current page, and links with
`data-turbo="false"`, a `data-turbo-method` other than GET, `data-turbo-confirm` or `data-turbo-stream`.

- One link, or every link inside an element: `data-turbo-prefetch="false"`.
- The whole app: `{% block turbo_prefetch %}false{% endblock %}` in the app's base layout (or in one page),
  which renders `<meta name="turbo-prefetch" content="false">`.
- A GET route that is expensive or changes something on the server: `rwfw_core::view::no_prefetch`.

```rust
pub fn route() -> MethodRouter<AppState> {
    routing::get(get).layer(axum::middleware::from_fn(rwfw_core::view::no_prefetch))
}
```

A prefetch (Turbo's `X-Sec-Purpose: prefetch`, or the browser's own `Sec-Purpose: prefetch`) gets
`204 No Content` with `Cache-Control: no-store`, and the handler does not run. On the click Turbo finds no
HTML in that answer and reloads the URL, so the page opens by a normal page load. Mark the link with
`data-turbo-prefetch="false"` as well, which saves the wasted request; the middleware covers a link someone
forgot to mark. `mod-auth` guards the start of an SSO login this way, because it calls the identity
provider and stores the login state.

**Sensitive pages.** A page whose data must not stay in the browser after logout (a statement, a medical
record) goes behind `rwfw_core::view::sensitive`, on the route or on the whole module:

```rust
// one route
routing::get(get).layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
// every route of the module, in Module::routes
Router::new().route(..).route(..).layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
```

Every response of those routes (pages, redirects, JSON) gets `Cache-Control: no-store`, so the browser
does not store it. The `View` also passes `sensitive: true` to the template, whatever the handler passes
under that name, and the base layout then renders `<meta name="turbo-cache-control" content="no-cache">`:
Turbo keeps no snapshot of the page to show as a preview when the user comes back to it. The cost is that
coming back fetches the page again. mod-auth's pages with a token in the URL are sensitive (the reset, the
confirmation, the change of email and its undo); no other rwfw page is, so mark the ones with personal data.

**Leaving Turbo.** Some links and forms need a normal browser navigation, which `data-turbo="false"` gives:

- **A link or form whose answer redirects to another site**, such as an identity provider. Turbo follows
  redirects with `fetch`, which cannot reach another origin (CORS, and `connect-src 'self'` in the CSP):
  the request fails and the page stays as it was. The SSO buttons of the login template use it, and so
  does the layout's logout form, because an SSO logout redirects to the provider's `end_session_endpoint`.
- **Logout.** A normal page load also drops what Turbo keeps in the page's memory: page snapshots and
  prefetched responses. The logout response carries `Cache-Control: no-store`.

A form posted without Turbo still carries its `_csrf` field, which the middleware checks when the
`X-CSRF-Token` header is missing.

**The login page reloads.** `layouts/auth.html.j2` sets `<meta name="turbo-visit-control" content="reload">`.
A Turbo visit or frame request that ends on the login page, for example after the session expired, becomes
a full page load, instead of drawing the login form inside the old page or "Content missing" in a frame.

The base layout has an empty `{% block head %}` at the end of `<head>` for a layout's or a page's extra
tags; the auth layout puts the reload tag there. A page that extends the auth layout and fills `head` calls
`{{ super() }}` to keep it.

---

## Page metadata

A page describes itself in blocks, and `layouts/base.html.j2` turns them into `<title>`, the description
and the Open Graph tags that link previews read (Slack, WhatsApp, LinkedIn, X):

```jinja
{% extends "layouts/app.html.j2" %}
{% block title %}{{ post.title }}{% endblock %}
{% block description %}{{ post.body | striptags | truncate(160) }}{% endblock %}
{% block image %}{{ post.cover_url }}{% endblock %}
{% block og_type %}article{% endblock %}
{% block canonical %}/blog/posts/{{ post.id }}{% endblock %}
```

| Block | Default | Renders |
|---|---|---|
| `title` | empty | `<title>Title · App</title>`, or `App` alone when empty; `og:title` |
| `description` | empty | `<meta name="description">` and `og:description`, when not empty |
| `image` | empty | `og:image`, and `twitter:card` becomes `summary_large_image` |
| `og_type` | `website` | `og:type` |
| `canonical` | empty | `<link rel="canonical">` and `og:url` |
| `robots` | empty | `<meta name="robots">`, such as `noindex` |

`og:site_name` (the app's name), `og:title`, `og:type` and `twitter:card` are always there. X reads the
`og:*` tags, so there is no `twitter:title`, `twitter:description` or `twitter:image`.

**Only the page's own title.** The layout adds the app's name: write `{% block title %}Members{% endblock %}`,
not `Members · Acme`. The format is one line of the base layout,
`{% if page_title %}{{ page_title }} · {% endif %}{{ site_name }}`; change the separator or the order there.

**Text, not markup.** The layout runs every block through `striptags` before it goes into `<title>` or an
attribute: tags go, whitespace collapses, and the text comes out escaped once. Quotes written straight in a
block (`{% block description %}The "best" plan{% endblock %}`) cannot break the attribute. A title whose
text holds `<em>` (from a prop, so escaped) keeps it as text.

**App defaults.** Text written in a block of the app's own `layouts/base.html.j2` is the default for every
page. Fill the empty blocks there:

```jinja
{%- set head_description %}{% block description %}Acme makes anvils.{% endblock %}{% endset %}
{%- set head_image %}{% block image %}/static/card.png{% endblock %}{% endset %}
```

A page that fills the block replaces the default, and `{{ super() }}` keeps it:
`{% block description %}Anvil 3000. {{ super() }}{% endblock %}`.

**Absolute URLs: `app.url`.** A link preview needs absolute URLs for `og:image` and `og:url`. Set the
public URL in the config, `app.url` (or `RWFW__APP__URL`). Templates get it as `app_url`, without the
trailing slash, and the layout puts it in front of an `image` or `canonical` that starts with `/`. A full
URL (`https://cdn.example.com/a.png`, `//cdn.example.com/a.png`) stays as written, and so does a path when
`app.url` is unset. The generated app sets `http://localhost:3000` in `config/development.yaml`; set the
real one in production. rwfw does not fill `canonical` from the request: the `Host` header comes from the
client, and a list with a page or a filter in the query string would point each variation at itself.

**Public pages.** A link-preview robot does not sign in: on a page behind login it reads the login page
("Sign In · App"). Metadata matters on public pages, such as posts, documentation, a landing page or the
signup. In rwfw's own demo the post page needs the `blog.posts.view` permission, so it shows the blocks but
cannot be previewed.

**Turbo.** On each visit Turbo swaps `<title>` and the head's meta and link tags (not scripts or
stylesheets) for those of the new page, so the tab title and the tags follow the page. The robots that
build previews do not run JavaScript: they read the HTML the server renders, which is what the blocks fill.

**Filters.** `striptags` and `truncate` work in any template, with Jinja2's semantics:

- `striptags` removes tags and comments, collapses whitespace and decodes HTML entities. It returns plain
  text, which autoescape escapes on output.
- `truncate(length=255, killwords=false, end="...")`, plus `leeway=5` by name only: a text up to
  `length + leeway` characters stays whole; a longer one is cut so that, with `end`, it fits in `length`.
  Without `killwords` the cut drops the last, possibly partial, word. It counts characters, not bytes.

`duration_ms` is rwfw's own: `"10s" | duration_ms` gives `10000`. It takes a whole number and `ms`, `s` or
`m`, and `duration_ms(min="1s")` also refuses a shorter duration; anything else is a template error that
shows the expected format. `<x-poll>` uses it for `every`.

`local_path` is rwfw's own too: `{{ link | local_path }}` is the text when it is a path of the app
(`/shop/orders/7`: visible ASCII, no `//`, no `/\`, no scheme) and `#` otherwise. A link built from data the
template does not trust (a notification's `data`, a user's input) goes through it.

**Names inside the layout.** The layout builds `page_title`, `description`, `image` and the rest inside a
`{% with %}`, so a prop with one of those names still reaches the page's blocks.

---

## Real-time (`<x-stream>`)

A page that shows what other people change is a live page. It listens to a channel with
`<x-stream>`. When a handler writes and then publishes on that channel, the page GETs itself again
and Turbo morphs it in place. The page is the HTML its own route renders; the stream only says "it
changed". The whole guide is [STREAMS.md](STREAMS.md) (`rwfw docs streams`), and the bus that carries
the message to every instance of the app is [BUS.md](BUS.md) (`rwfw docs bus`). The blog's list of
posts is the example here.

**The layout comes first.** The refresh is a morph that keeps the scroll only with the two tags of
"Navigation policy", which `layouts/base.html.j2` of `rwfw new app` has:

```html
<meta name="turbo-refresh-method" content="morph">
<meta name="turbo-refresh-scroll" content="preserve">
```

Without them each message replaces the `<body>` and scrolls to the top; on `localhost` the browser's
console says so. A `<turbo-frame>` with a `src` on a live page needs `refresh="morph"`, as `<x-lazy>`
and `<x-poll>` have, or a refresh puts it back to the page's HTML.

**The channel** is declared, with who may listen, in the module's `src/channels.rs`
([MODULES.md](MODULES.md), "Channels"):

```rust
// crates/modules/blog/src/channels.rs
use rwfw_core::streams::{Channels, rules};

pub fn declare(c: &mut Channels) {
    // A message with the id of a new post. The list is public, and so is its channel.
    c.channel("blog.posts", rules::anyone);
}
```

**The page** listens:

```jinja
{# crates/modules/blog/web/templates/posts/index.html.j2 #}
<div id="posts" class="space-y-4">
  {% for post in posts %}{% include "blog/posts/_card.html.j2" %}{% endfor %}
</div>
<x-stream :channel="channel('blog.posts')" />
```

- `channel()` works like `route()`, with the parameters by name:
  `channel('shop.orders.{id}', id=order.id)`. The boot checks a literal pattern and its parameters
  against the declarations. The function signs the name for this page and this session, so it works
  only in a page's render, and the page goes out with `Cache-Control: private`.
- A variable named `channel` (`{% for channel in channels %}`) hides the function in its scope.
- The component comes with the framework, as does its script; an app replaces it with its own
  `web/templates/components/stream/index.html.j2`. It renders a hidden `<rwfw-stream>`, and all the
  `<x-stream>` of a tab share one connection.

**The handler** writes, then publishes:

```rust
// crates/modules/blog/src/routes/posts/index.rs, POST /blog/posts
let output = CreatePostUseCase.execute(&repo, user.id, input).await?;
let post_id = output.post.id;
let channel = rwfw_core::channel!("blog.posts")?;
if let Err(error) = state.bus.publish(Message::new(channel, post_id)).await {
    tracing::error!(%error, post_id, "could not publish the new post on the bus");
}
```

The blog writes through `state.db`, outside a transaction, so `publish` goes out at once, after the
post. The post is saved by then, so a failure to publish goes to the log and the request goes on. A
handler that writes through `ScopedDb` publishes in its transaction instead,
`state.bus.publish_in(&db, message).await?`: the message goes out at the commit, and not at all on a
rollback. `channel!` checks the parameters when the code compiles and the pattern at boot.

**What the refresh keeps:** the scroll, the field in focus, what the person typed in any field, and an
`<x-upload>` with its token. What JavaScript controls, such as an open menu, goes back to the server's
HTML, unless it has an `id` and `data-turbo-permanent`. Messages that come together make one refresh.

**A GET never publishes.** A page whose own GET publishes on a channel it listens to would refresh in
a loop; the script stops it after 5 refreshes in 10 s and warns in the console.

Anyone viewing the list sees new posts appear, whichever instance took the POST. The demo's
`/demo/exports/{id}` is a second example: a job writes its progress and publishes at each step. Tests
open the stream with `app.stream(..)` ([TESTING.md](TESTING.md), "Live pages").

---

## Assets & the shell

The base layout loads native ES modules from files, with no bundler. The import map is its only inline
script:

```jinja
{# crates/<app>/web/templates/layouts/base.html.j2 #}
<head>
  <meta name="csrf-token" content="{{ csrf_token }}">
  {{ importmap(preload=["@hotwired/turbo", "@hotwired/stimulus"]) }}
  {% block head %}{% endblock %}
  <link rel="stylesheet" href="{{ asset('app.css') }}" data-turbo-track="reload">
  <script type="module" src="{{ asset('boot.js') }}" data-turbo-track="reload"></script>
</head>
```

```js
// crates/<app>/web/assets/boot.js
import "/vendor/turbo.min.js"
import { Application } from "/vendor/stimulus.min.js"
import ReactiveController from "/assets/reactive.js"
import LazyController from "/assets/lazy.js"
import PollController from "/assets/poll.js"
import PrecognitionController from "/assets/precognition.js"
window.Stimulus = Application.start()
window.Stimulus.register("reactive", ReactiveController)
window.Stimulus.register("lazy", LazyController)
window.Stimulus.register("poll", PollController)
window.Stimulus.register("precognition", PrecognitionController)
```

- **One inline script, allowed by its hash.** Every other script comes from a file, so the CSP can use
  `script-src 'self'` without `'unsafe-inline'`, as the config generated by `rwfw new app` does
  (`rwfw_core::config::STRICT_CONTENT_SECURITY_POLICY`). The server adds the hash of the import map to the
  CSP of the page ([The import map](#the-import-map-importmap)). An inline `<script>` of your own or an
  `onclick=` attribute is blocked: put the code in `web/assets/` and load it with `src`.
- **Import by name or by path.** A package that `rwfw vendor add` brought is imported by its name:
  `import { Chart } from "chart.js"`. Turbo, Stimulus and the files of `web/assets` are imported by path:
  `import { Controller } from "/vendor/stimulus.min.js"`. Either way the import map gives the URL its
  version. Register app controllers from `boot.js` (or from another module it imports).
- **Vendored JS** — `web/vendor/turbo.min.js`, `web/vendor/stimulus.min.js` and whatever
  `rwfw vendor add` brings, pinned with SHA-384 in `web/vendor.lock`. Served at `/vendor/*`. The import map
  gives the browser the SHA-384 of each file, so a file changed without updating the lock is refused. So is
  every module that imports it, up to `boot.js`: no script of the page runs. `rwfw vendor verify` checks
  that the files and the lock agree; run it before a commit and in CI.
- **CSS** — `web/assets/app.css`, compiled by the **Tailwind standalone binary** (no PostCSS/npm). Served
  at `/assets/*`.

### `asset()` and the browser cache

Link a file of `web/assets` from a template with `asset()`, never with the path written by hand:

```jinja
<link rel="stylesheet" href="{{ asset('app.css') }}" data-turbo-track="reload">
<img src="{{ asset('brand/logo.svg') }}" alt="">
```

`asset('app.css')` gives `/assets/app.css?v=3f2a9c0d1e4b7a68`. The `v` is the first 16 hex digits of the
SHA-256 of the file that `/assets/app.css` serves: the disk overlay (`<exe>/web/assets`), then the app's
`web/assets`, then the copy embedded in the binary. The path is relative to `web/assets`, with no leading
`/`, no `..` and no query. A file that is not there is a template error that suggests a close name, and the
boot checks every `asset('…')` with a literal path, as it checks `route('…')`:

```text
asset check failed: 1 asset to fix
  layouts/base.html.j2:62  asset("app.cs")
      no such file under web/assets; did you mean "app.css"?
```

The check only sees files that exist when the app starts: a file Tailwind has not built yet fails it. It
reads `asset('…')` in `{{ }}`, `{% %}` and component expressions (`:src="asset('x.svg')"`), and skips
comments, `{% raw %}` and other names (`my_asset(`, `x.asset(`). A renderer built outside `RwfwApp`
(`ViewRenderer::new`) has no files to look at: its `asset()` gives the path without `v`.

What the server sends:

| Request | `Cache-Control` | |
|---|---|---|
| `/assets/app.css?v=<current version>`, `/vendor/turbo.min.js?v=<current version>` | `public, max-age=31536000, immutable` | the browser does not ask again for a year |
| `?v=<another version>` | `no-cache` | today's file, never a 404: a tab opened before a deploy keeps working |
| no `v` | `no-cache` | the browser asks again with the `ETag`, and gets a `304` when nothing changed |

`asset()` puts the `v` in the URLs a template writes, and the import map puts it in the URLs of the
modules. A file named by a CSS `url()` has no `v`, so it is revalidated with its `ETag`.

Every response has a strong `ETag` with the version, and `If-None-Match` gets a `304` without a body. The
version follows the file: a file on disk is hashed again when its size or modification time changes, so in
development an edited file gets a new URL on the next render, without a restart. None of these responses sets
a cookie, so a shared cache can keep them.

- **`data-turbo-track="reload"`** on the stylesheet, on `boot.js` and on the import map. When a deploy
  changes one of them, the next Turbo visit finds another tag in the new page's `<head>` and loads the whole
  page, instead of putting the new HTML under the old CSS and JS. In development the live reload swaps the
  stylesheet in place with its own `?v=`, so the next visit after a CSS edit is a full load too. Track only
  tags of the layout every page shares: a tracked tag that some pages have and others do not makes every
  visit between them a full load.

### The import map: `importmap()`

`{{ importmap() }}` writes the page's import map, built from `web/vendor.lock` and the JS files of
`web/assets`:

```html
<script type="importmap" data-turbo-track="reload">
{
  "imports": {
    "/assets/boot.js": "/assets/boot.js?v=5c1f0e9a2b7d4c33",
    "/assets/reactive.js": "/assets/reactive.js?v=9a0d27c4e18b6f50",
    "/vendor/chart.js@4.4.9.js": "/vendor/chart.js@4.4.9.js?v=e4b1c08f3a9d2275",
    "/vendor/turbo.min.js": "/vendor/turbo.min.js?v=0c7e5a91d2f4b368",
    "@hotwired/turbo": "/vendor/turbo.min.js?v=0c7e5a91d2f4b368",
    "chart.js": "/vendor/chart.js@4.4.9.js?v=e4b1c08f3a9d2275"
  },
  "integrity": {
    "/vendor/chart.js@4.4.9.js?v=e4b1c08f3a9d2275": "sha384-…",
    "/vendor/turbo.min.js?v=0c7e5a91d2f4b368": "sha384-NI8CHsRk…"
  }
}
</script>
<link rel="modulepreload" href="/vendor/turbo.min.js?v=0c7e5a91d2f4b368" integrity="sha384-NI8CHsRk…">
```

- **Paths.** Every JS file of the lock, and every `.js` or `.mjs` of `/assets`, maps to its own URL with
  `?v=`. An `import "/vendor/turbo.min.js"` loads `/vendor/turbo.min.js?v=…`, which the server caches for a
  year, and every module that imports that path gets the same copy.
- **Names.** Each JS file the app asked `rwfw vendor add` for gets a name: the package for its ESM build
  (`chart.js`), `<package>/<subpath>` for a subpath (`lit/decorators.js`), and `<package>/<path>` for a
  `--file`, plus the package's name when it is the only JS file asked for from that package. That is how
  the lock's Turbo and Stimulus get `@hotwired/turbo` and `@hotwired/stimulus`. A dependency has no name:
  the files that import it name its path.
- **`integrity`.** The SHA-384 of each vendored file, from the lock. The browser checks it on every import
  of the file, not only on a preload (Chrome 127, Safari 18 and Firefox 138 on; older browsers load the
  file without checking it).
- **`preload=[…]`** adds a `modulepreload` for each name, with the URL the import resolves to and its
  integrity. A name the map does not have is a template error. Preload what every page imports: a library
  only some pages use loads when they import it.

The rules:

- **Before any module.** The browser applies an import map only if it comes before the first module the
  page loads or preloads. Call `importmap()` before `{% block head %}` and before any
  `<script type="module">` or `modulepreload`, once per page.
- **The CSP.** When a template calls `importmap()`, the server adds the hash of the map to the
  `script-src` of each HTML response: `script-src 'self' 'sha256-…'`. It adds it to `script-src-elem` too
  when the policy has one, and to a new `script-src` with the sources of `default-src` when the policy has
  no `script-src`. A policy that already allows inline scripts (`'unsafe-inline'`) stays as configured: a
  hash would turn `'unsafe-inline'` off, and the map runs without one.
- **A handler that sets its own `Content-Security-Policy`** keeps it, so it adds the hash itself:

  ```rust
  let map = state.assets.import_map();
  let csp = map.add_to_csp("default-src 'self'; script-src 'self' https://maps.example");
  ```

- **Turbo.** When a deploy changes a file the map lists, the map changes, and its
  `data-turbo-track="reload"` makes the next Turbo visit load the whole page, with the new map and the new
  CSP. In development, editing a controller does the same on the next visit.
- **At boot**, when a template calls `importmap()`, the app does not start if the lock does not read, or
  names a JS file that `/vendor` does not serve:

  ```text
  import map check failed: 1 file to fix
    crates/app/web/vendor.lock [chart.js]
        vendor/chart.js@4.4.9.js is not in web/vendor; run `rwfw vendor verify`
  ```

  Without a `vendor.lock`, the map has the files of `web/assets` only.
- A file in `web/vendor` that the lock does not list stays out of the map, with its plain path. A renderer
  built outside `RwfwApp` (`ViewRenderer::new`) writes nothing for `importmap()`.

### Third-party JavaScript: `rwfw vendor`

A library from npm enters the app as files in `web/vendor`, pinned in `web/vendor.lock`. The CLI fetches
them from jsDelivr: there is no npm, no `node_modules` and no CDN in the HTML.

```bash
rwfw vendor add chart.js              # the latest version
rwfw vendor add chart.js@4.4          # the latest 4.4.x
rwfw vendor add flatpickr@4.6.13 --file dist/flatpickr.min.css
rwfw vendor remove chart.js
rwfw vendor verify                    # no network: run it before a commit and in CI
rwfw vendor verify --remote           # also downloads the package files again and compares
```

Run them in the app's folder. They work on `crates/app/web`, or on the folder `--web <folder>` names.

**`add <package>`** downloads jsDelivr's ESM build of the package (`/npm/chart.js@4.4.7/+esm`) and every
build it imports, points each import at the local copy and drops the source-map line:

```text
$ rwfw vendor add chart.js@4.4.7
chart.js 4.4.7 → crates/app/web/vendor/chart.js@4.4.7.js
  @kurkle/color 0.3.4 → crates/app/web/vendor/@kurkle/color@0.3.4.js

Import it as "chart.js".
```

```js
// crates/app/web/assets/chart_controller.js
import { Controller } from "/vendor/stimulus.min.js"
import { Chart, registerables } from "chart.js"
```

Import it by the name `add` prints: the [import map](#the-import-map-importmap) resolves it to the
vendored file, with its version and integrity. The path with the version (`/vendor/chart.js@4.4.7.js`)
works too, and is what `add` prints when no template of the app calls `importmap()`.

Each file gets an entry in `vendor.lock` with the SHA-384 of the copy in the repository. An entry that came
in with another one says `dependency = true`, and `requires` lists the entries a file imports. Nothing is
written until every file has downloaded and passed the checks, so a failure leaves the app as it was.

The copy in the repository is the reference, not the URL: jsDelivr builds `+esm` files on request and may
build them again. Commit the files in `web/vendor` with the lock.

**`add --file <path>`** copies one file of the package byte for byte, such as a stylesheet or an ES module
with no imports, to `web/vendor/<package>@<version>/<path>`. When a `.js` file imports a bare name
(`from "x"`) or a relative path, `add` warns that it will not load from `/vendor` on its own: the ESM
build, without `--file`, brings its imports along.

**Upgrading.** `add` on a package the lock already has keeps the kind of entry it had and moves it to the
new version:

```text
$ rwfw vendor add chart.js@4.4
chart.js 4.4.7 → 4.4.9 → crates/app/web/vendor/chart.js@4.4.9.js
Updated crates/app/web/assets/chart_controller.js
```

An import by name needs no change: the import map follows the lock. An import by the old path, and an old
integrity, are replaced with the new ones, as exact text, in `web/templates/**/*.j2` and
`web/assets/**/*.js` of the app and of each module (`crates/modules/*/web`). Review the files listed after
`Updated` in `git diff`. A vendored file of another package that imports the old version moves to the new
one when its `package.json` range takes it, and keeps the old version, as a dependency, when it does not.
The rest of the old version is deleted.

Turbo and Stimulus keep their fixed names, because `boot.js` and the controllers import them by path:
`rwfw vendor add @hotwired/turbo@8.0.20` writes over `vendor/turbo.min.js`, and the import map gives it its
new version and integrity. The old copy cannot stay under that name, so when a vendored package imports the
file and its range does not take the new version, `add` changes nothing:

```text
$ rwfw vendor add @hotwired/stimulus@4.0.0
Error: @stimulus-components/clipboard 5.0.0 imports vendor/stimulus.min.js and asks for @hotwired/stimulus ^3.0.0, which 4.0.0 is outside of; nothing was changed
```

**`remove <package>`** removes what the app asked for, then the dependencies nothing else imports, and
lists any template or script that still names a deleted file. A package that another one imports stays,
as a dependency.

**One copy of each module.** jsDelivr resolves a build's dependency ranges when it builds it, so packages
built at different times import different versions of the same dependency: `lit` 3.3.3 imports `lit-html`
3.3.2, and the `lit-element` it imports was built against 3.3.1. After every `add`, each import between
vendored files moves to the newest copy of the same module that the importer's `package.json` accepts (in
`dependencies`, `peerDependencies` or `optionalDependencies`), the way npm keeps one copy in
`node_modules`. The copies nobody imports any more are not written, or are deleted:

```text
$ rwfw vendor add lit@3.3.3
lit 3.3.3 → crates/app/web/vendor/lit@3.3.3.js
  @lit/reactive-element 2.1.2 → crates/app/web/vendor/@lit/reactive-element@2.1.2.js
  lit-html 3.3.2 → crates/app/web/vendor/lit-html@3.3.2.js
  lit-element 4.2.2 → crates/app/web/vendor/lit-element@4.2.2/lit-element.js
  lit-html 3.3.2 → crates/app/web/vendor/lit-html@3.3.2/is-server.js
One copy of each module:
  lit-element 4.2.2 imports @lit/reactive-element 2.1.2, not 2.1.1 (it asks for ^2.1.0)
  lit-element 4.2.2 imports lit-html 3.3.2, not 3.3.1 (it asks for ^3.3.0)
```

The copy can also be a file the app vendored with `--file`, when it is the file the build was made from
(jsDelivr's header names it) and it imports nothing by name. A Stimulus component from npm
(`@stimulus-components/*`, `stimulus-use`) imports the build of `@hotwired/stimulus`, made from
`dist/stimulus.js`, which is the app's `vendor/stimulus.min.js`. The component then extends the app's
`Controller`, and the page loads one Stimulus:

```text
  @stimulus-components/clipboard 5.0.0 imports @hotwired/stimulus 3.2.2 from vendor/stimulus.min.js (it asks for ^3.0.0)
```

An import never moves to an older version. It stays where it is when the range does not take the newer
copy, or is in a form the CLI does not read (a git URL, `npm:`, `workspace:`, a tag), or when the file that
imports does not match the lock. Then the page loads both copies, and `add` says why:

```text
  warning: chart.js loads twice, 4.4.9 and 4.5.0: the app asked for 4.4.9; `rwfw vendor add chart.js@4.5.0` moves it
```

Most libraries work with two copies, at the cost of the download. A library that keeps state in its module
(a registry, a singleton) can break, so check its notes.

**`verify`** reads no network. It fails (exit code 1) when a file is missing or its SHA-384 is not the
lock's, when an entry's `source` is not a `https://cdn.jsdelivr.net/npm/` URL or its `file` is not under
`vendor/`, when a `requires` names an entry the lock does not have, when a vendored ESM build imports a
`/vendor/` file the lock does not have, or when a `<link>` or `<script>` in a template gives a vendored
file an `integrity` that is not the lock's:

```text
vendor check failed: 2 problems to fix
  crates/app/web/vendor/lit@3.3.3.js
      its sha384 is sha384-7aAhF2F4…, vendor.lock says sha384-MZ79PjFo…
  crates/app/web/templates/base.html.j2:2  /vendor/lit@3.3.3.js
      integrity sha384-old, vendor.lock says sha384-MZ79PjFo…
```

A file in `web/vendor` that the lock does not list is a note, not a failure, so an app can keep its own
build output there. `--remote` downloads each package file again (the `--file` entries, Turbo and
Stimulus) and compares it with the lock. It skips the ESM builds, which jsDelivr builds on request.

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

- **Routes, forms and pages** are tested in memory with `#[rwfw_macros::test]` and `TestApp`: each
  test gets the app with a database and a clock of its own, sends requests and checks the responses
  with CSS selectors, turbo-stream, errors, flash and database asserts. The guide is
  [TESTING.md](TESTING.md) (`rwfw docs testing`).
- **Live pages** are tested over a real connection: `app.stream(&[&token]).open().await` reads the
  stream event by event ([TESTING.md](TESTING.md), "Live pages").
- **Browser e2e** (`crates/rwfw-app/tests/e2e.rs`) drives headless Chromium with
  [`chromiumoxide`](https://crates.io/crates/chromiumoxide) — **no Playwright/Node**. It runs under the strict CSP,
  verifying that Turbo and Stimulus boot without `'unsafe-inline'` and that Turbo Drive navigates without a
  full reload. Gated behind `RWFW_E2E=1`; with it set, a Chromium that fails to launch fails the test.

In the RWFW repository, the tests run on SQLite by default and on Postgres with `RWFW_TEST_DATABASE_URL`:

```bash
cargo test --workspace
RWFW_TEST_DATABASE_URL=postgres://rwfw:rwfw@localhost:54329/rwfw_dev cargo test --workspace
RWFW_E2E=1 cargo test -p rwfw-app --test e2e
```
