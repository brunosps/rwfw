# Testing

An RWFW app tests its routes in memory: `#[rwfw_macros::test]` builds the app for each test,
on a database of its own and with a clock of its own, and the test sends requests to it and
checks the responses. No server, no port, no shared data, so the tests run in parallel.

```rust
use rwfw_core::testing::TestApp;

#[rwfw_macros::test]
async fn a_post_without_a_title_goes_back_with_the_error(app: TestApp) {
    app.sign_in_admin().await;

    app.post("/blog/admin/posts")
        .from("/blog/admin/posts/new")
        .form(&[("title", ""), ("body", "Some text")])
        .await
        .assert_redirect("/blog/admin/posts/new")
        .assert_errors(&["title"])
        .follow()
        .await
        .assert_see_text("Title is required");

    app.assert_database_count("blog_posts", 0).await;
}
```

## Setup

`rwfw new app` sets this up; an older app adds it by hand.

- The dev-dependencies of the crate that exports `build_router` (`crates/app`):

  ```toml
  [dev-dependencies]
  rwfw-core = { version = "…", default-features = false, features = ["postgres", "testing"] }
  rwfw-macros = "…"
  serde_json = "1"
  ```

  Use the same version and source as the other RWFW crates, and the same database feature.
  `testing` is on only for tests.
- `config/test.yaml`, read by tests only. An app on Postgres names the server there:

  ```yaml
  database:
    url: "postgres://rwfw:rwfw@localhost:54329/myapp_test"
  ```

  An app on SQLite needs no `database` key.
- Tests live in `crates/app/tests/*.rs`. `cargo test --workspace` runs them.

## The attribute

`#[rwfw_macros::test]` turns an `async fn` into a `#[test]` that runs on a tokio runtime.

- **`app: TestApp`.** The attribute builds the app before the body runs, with the package's
  `build_router` and `run_migrations`: the two fns the `lib.rs` of a generated app exports, with the
  signatures `async fn(AppConfig) -> anyhow::Result<Router>` and
  `async fn(&AppConfig) -> anyhow::Result<MigrationReport>`. In a test under `tests/` that is the
  package's lib; in a `#[cfg(test)]` module inside the lib, `crate`.
- **No parameter.** The attribute only runs the body, like `#[tokio::test]`.
- **`flavor = "multi_thread"`.** The runtime is `current_thread` unless this says otherwise.
- **Return.** `()` or `Result<(), E>` with `E: Debug`; an `Err` fails the test.
- **Other attributes** (`#[ignore]`, `#[should_panic]`) go on the fn as usual.

### Another factory

`#[rwfw_macros::test(app = path::to::factory)]` builds the app with `factory`, an
`async fn() -> TestApp`. Use it for settings a test needs:

```rust
async fn with_three_sign_ins() -> TestApp {
    TestApp::builder()
        .config("limits.rates.auth.login.ip.limit", 3)
        .boot(myapp::build_router, myapp::run_migrations)
        .await
}

#[rwfw_macros::test(app = with_three_sign_ins)]
async fn the_fourth_sign_in_is_refused(app: TestApp) {
    // …
}
```

`.config(key, value)` changes one key, a dotted path, for that app only. Never use
`std::env::set_var` in a test: it changes every test running at the same time.

**Another language.** `.config("app.locale", "pt-BR")` runs the app in Portuguese. In a test a key that
is missing, or that falls back to `en`, fails: a 500 from a template, a panic from `Locale::t`
(`i18n.strict: false` accepts the fallback). `app.error_pages: false` gives the JSON and the text of an
error to a request that asks for HTML. See [I18N.md](I18N.md#tests).

### The configuration

The test app reads, in order:

1. `config/default.*` and `config/test.*` of the nearest folder, from the package of the test
   up, that has a `config/` (the root of a generated app);
2. the `RWFW__SECTION__KEY` variables;
3. the harness's own values: a Postgres pool of 4 connections, `bus.refresh_jitter_ms: 0`, so a live page
   refreshes without the random wait ([The bus](#the-bus)), and `streams.refresh_min_ms: 0`
   ([Live pages](#live-pages));
4. the `.config(..)` of the builder;
5. `env: test` and the test database URL.

It does not read `.env`, which is for development. With `env: test`, `AppConfig::is_development()`
is false: no livereload watcher starts for each test.

## The database

Each test has a database of its own, migrated, and it goes away at the end of the test, even when
the test panics.

**Which server.** The first of:

1. `RWFW_TEST_DATABASE_URL`;
2. `database.url` in `config/default` and `config/test`;
3. SQLite.

**Postgres.**

- The first time a test process needs a database, it creates `<db>_tpl_<hash>` on the server and runs
  `run_migrations` on it. `<db>` is the database of the URL; `<hash>` names the app's
  `run_migrations` and the folder of the package under test, so each checkout of the app (a git
  worktree) has a template of its own and never gets the migrations of another. An advisory lock
  keeps two processes (`cargo nextest`) from doing it at once.
- The template follows the code. It is built again from scratch when a migration fails on it (an
  edited migration has another checksum), or when it has a migration the code no longer has.
- Each test then runs `CREATE DATABASE <db>_t_<time>_<pid>_<n> TEMPLATE <db>_tpl_<hash>`, and drops
  it at the end with `DROP DATABASE … WITH (FORCE)`.
- The database of the URL is never written. A URL that names the development database loses
  nothing; when that database does not exist, the harness works from the `postgres` database.
- `app.db()` and the pool of the requests wait up to 5 min for a connection, and not the 8 s of the app, so a machine that
  freezes the tests to cool down does not fail the one whose connection was opening. A test that holds every connection
  and asks for one more takes as long to fail.
- The server needs Postgres 13 or later, and the user needs `CREATEDB` (the `rwfw` user of the dev
  compose is a superuser). On Postgres 16, a clone of a template of 30 tables took 50 to 90 ms;
  copying the files, as Postgres 13 and 14 do, took 300 to 500 ms. Prefer 15 or later.
- A test killed with Ctrl-C leaves its clone. The next test process drops the clones older than a
  day, and the templates no test process used for a week, such as those of a removed worktree. The
  last use is in the comment of the template (`COMMENT ON DATABASE`).

An app built only with the `sqlite` feature refuses a Postgres URL: unset `RWFW_TEST_DATABASE_URL` for
it when the variable is set for other apps, as in a CI job.

**SQLite.** The template is a file in the temp dir, migrated once per process; each test gets a
copy, deleted at the end. The path in the URL is not used.

**Keep it.** `RWFW_TEST_KEEP_DB=1 cargo test the_failing_test` keeps the database of each test and
prints its name or its file, to look at it. A kept database goes after a day, like a clone left behind.

**From the test.** `app.db()` is a pool on the test's database, to prepare data or check it;
`app.database_url()` is its URL. `app.state()` is the app's `AppState`, for a function of the app or of a
module that takes it: `mod_auth::links::send_invite(app.state(), app.db(), user_id)`. It fails the test when
the router did not come from `RwfwApp::build`.

**The runtime role.** With `database.runtime_role` in `config/test.yaml`, the app under test acts as
that role, as in production, and the boot's checks run. `app.db()` stays the login, the owner of the
tables, which passes the policies: it prepares and checks every tenant's rows. The guide is `rwfw docs
tenancy`, with `assert_tenant_tables_protected`, the test that a tenant's table has its policy.

## Requests

`app.get(path)`, `post`, `put`, `patch` and `delete` start a request; `.await` sends it through
every layer of the app (the client's address, CSRF, live validation, shared props) and the router, as a
server would, and gives a `TestResponse`.

| Method | What it does |
|---|---|
| `.form(&[("title", "Hi")])` | a form body; a slice of pairs or a struct; a repeated name is a list |
| `.json(&value)` | a JSON body, and `Accept: application/json` |
| `.header(name, value)` | any header |
| `.from("/posts/new")` | the `Referer`, which a form with errors goes back to |
| `.turbo_frame("id")` | the `Turbo-Frame` header |
| `.accept_turbo_stream()` | the `Accept` Turbo sends with a form |
| `.accept_json()` | `Accept: application/json` |
| `.multipart(Multipart::new().text(..).file(..))` | a `multipart/form-data` body with its `Content-Length` (`rwfw docs storage`, "Tests") |
| `.csrf_in_body()` | the CSRF token in the body, as a form without Turbo sends it: the first part `_csrf` of a multipart body, or a `_csrf` field of a `.form(..)` one; no header |
| `.without_csrf()` | no CSRF token: a form post gets 403 |
| `.from_ip("203.0.113.7")` | the address the request comes from, as the socket the server sees |

- **Cookies.** The app keeps a cookie jar across its requests: what a response sets, the next request
  sends; a cookie past its `Max-Age` or `Expires`, on the app's clock, is dropped. `app.cookie(name)`,
  `app.set_cookie(name, value)` and `app.remove_cookie(name)` reach it.
- **CSRF.** A POST, PUT, PATCH or DELETE sends the token in `X-CSRF-Token`, so a test does not open
  the page to read it. To post the `_csrf` field as a browser without Turbo does, add `.csrf_in_body()`: it
  takes the jar's token and sends it in the body, with no header. (Before 0.1.0-alpha.29 the way was to open
  the page, take `app.cookie("rwfw_csrf")` and send it with `.without_csrf()`; that still works.)
- **Host.** Requests go to `localhost`.
- **Address.** Every request comes from `192.0.2.10` (TEST-NET-1, not a trusted proxy) unless
  `.from_ip(..)` says otherwise, so the limits by address count all of a test's requests in one key.
  `.from_ip("10.0.0.1")`, a trusted proxy by default, with an `X-Forwarded-For` header goes through the
  proxy path ([LIMITS.md](LIMITS.md)). A request to `app.serve()` comes from `127.0.0.1`, which there
  counts as the client, not as a proxy, unless the config sets `server.trusted_proxies`.

### Signing in

- `app.sign_in(user_id).await` creates a session for the user and puts its cookie in the jar. It
  lasts `auth.session_ttl` seconds (a day when absent). It passed the second step, if the account has or
  needs one, and was confirmed now (`rwfw_core::auth::Confirmed`): `app.travel` of 16 minutes ends that.
- `app.second_factor(user_id).await` turns two-step sign-in on for the user and gives the authenticator, with
  `.code()` and `.recovery()` ([SECOND_FACTOR.md](SECOND_FACTOR.md#tests)). Call it before `sign_in`: the other
  sessions of the user go.
- `app.sign_in_admin().await` creates the admin (`rwfw_core::testing::ADMIN_EMAIL`, with the `admin`
  role and a confirmed email) the first time and signs in; it returns the id.
- `app.sign_out().await` deletes the session and its cookie.
- With `auth.email_confirmation: required`, a user who has not confirmed the email is signed in but pending:
  a protected page answers with a redirect to `/auth/email/pending` (a 403 `email_not_confirmed` to JSON).
  The users of `UserFactory` are confirmed unless `.unverified()` ("Users" below).
- A test of a router of its own, whose middleware puts the user in the request, builds it with
  `CurrentUser::new(id, name, email)`: a confirmed email, no roles, no permissions, changed with
  `.roles(..)`, `.permissions(..)` and `.verified(false)`. `CurrentUser` is `#[non_exhaustive]` since
  0.1.0-alpha.24, so a struct literal of it no longer compiles.

### Roles on a resource

```rust
app.sign_in(ana.id).await;
app.grant(ana.id, &vault, VaultRole::Admin).await;
app.get("/vaults/7").await.assert_ok();
```

- `app.grant(user, &resource, role).await` writes in the framework's table (`Memberships::framework()`), with
  the resource's tenant. A type with its memberships in a table of the app fails the test: insert the row there.
- `assert_filter_matches::<Project>(&app, &[ana.id, ben.id], ProjectAction::Publish).await`
  (`rwfw_core::authz::testing`) fails when the list of `Authz::filter` and the check of `Authz::find` disagree
  on a row, which is what a `refine` without its `refine_sql` does. `assert_filter_matches_in::<Vault>(&app,
  tenant, ..)` is for a type whose resources have a tenant.

### Guests

```rust
let grant = app.guest(&quote, QuoteRole::Filler).await;
app.get("/quotes/42/form").await.assert_ok();
assert_filter_matches_guest::<Quote>(&app, &[grant], None, QuoteAction::Fill).await;
```

- It needs `.config("auth.guests", true)`. `app.guest(&resource, role)` gives a grant to
  `guest@example.com` and puts its access in the jar, as if the link had been opened. It sends no mail.
  `app.guest_as(email, &resource, role)` uses another email. A second call adds to the same cookie.
- The route has to be under `.guests()`. With an account signed in too, the account answers first.
- `assert_filter_matches_guest` (`rwfw_core::authz::testing`) compares `filter` and `find` for the grants
  given. Its third argument is an account signed in with them, or `None`.

`rwfw docs auth` has the policies themselves.

### API tokens

```rust
let token = app.token(&project, ProjectRole::Author).await;
app.get("/api/projects/1").bearer(&token).await.assert_ok();
```

- It needs `.config("api_tokens.enabled", true)` and `.config("api_tokens.prefix", "cs")`.
- `app.token` and `app.token_on` give a token of the resource, `app.my_token` and `app.my_token_on` a
  personal one. `.bearer(..)` sends neither cookies nor a CSRF token.
- `assert_filter_matches_token` (`rwfw_core::authz::testing`) compares `filter` and `find` for a token.

`rwfw docs api-tokens` has the rest.

## Asserts

The asserts of a `TestResponse` take it and give it back, to chain. A failure names the line of the
test and shows the status, the `Location`, the `Content-Type` and the start of the body.

| Assert | Passes when |
|---|---|
| `assert_status(code)` | the status is `code` |
| `assert_ok()`, `assert_no_content()`, `assert_forbidden()`, `assert_not_found()`, `assert_unprocessable()` | 200, 204, 403, 404, 422 |
| `assert_redirect(path)` | a 3xx to `path`, written as a path or as a URL on the test host |
| `assert_header(name, value)` | the header has that value |
| `assert_see(text)`, `assert_dont_see(text)` | the raw body has (not) `text` |
| `assert_see_text(text)`, `assert_dont_see_text(text)` | the text of the page has (not) `text`: no tags, no `<script>` or `<style>`, entities decoded, whitespace collapsed |
| `assert_see_in_order(&[a, b])` | the raw body has `a`, then `b` |
| `assert_select(css)`, `assert_dont_select(css)` | an element matches the CSS selector (none does) |
| `assert_select_count(css, n)` | `n` elements match |
| `assert_select_text(css, text)` | an element that matches has `text` |
| `assert_turbo_stream(action, target)` | a turbo-stream response with `<turbo-stream action=… target=…>` |
| `assert_errors(&[fields])` | the form failed on these fields (others may fail too) |
| `assert_no_errors()` | the form had no error |
| `assert_flash(kind, message)` | the response left the flash `success`, `error` or `info` |
| `assert_queries_at_most(n)` | the request sent at most `n` statements to the database ([TRACING.md](TRACING.md)) |
| `assert_no_repeated_queries()` | no statement ran 5 times or more in the request |
| `assert_json(pointer, value)` | the JSON at the pointer (`/errors/title/0`, or `""` for all) equals `value` |

To read rather than assert: `status()`, `header(name)`, `text()`, `bytes()`, `json::<T>()`,
`select(css)` (a list of `Node`, with `text()`, `html()`, `inner_html()`, `attr(name)` and its own
`select`), `turbo_stream(action, target)` (the `Node` of its `<template>`), `carried()` and `queries()`.

- `follow().await` sends the GET a redirect asks for, with the jar.
- **Errors and flash** of a form that goes back to its page (`rwfw docs frontend`, "Forms &
  validation") are read from the row the response left, without taking it: the next page still gets
  them. A 422 JSON answer has its `errors` in the body.

### The database

```rust
app.assert_database_has("blog_posts", json!({ "title": "Hello", "published": true })).await;
app.assert_database_missing("blog_posts", json!({ "slug": "draft" })).await;
app.assert_database_count("blog_posts", 1).await;
```

The values are strings, numbers, booleans or null. A string compares with the column's text: a
uuid matches in any case, on both databases; a timestamp must be written as the database prints it.

### A feature

`app.set_feature(NEW_CHECKOUT, true).await` turns a feature on or off for that app alone
([FEATURES.md](FEATURES.md)).

## The clock

Code reads the time with `rwfw_core::clock::now()`. Outside a test it is the system time; in a test,
the app's clock, which the test moves:

```rust
#[rwfw_macros::test]
async fn the_session_expires_after_a_day(app: TestApp) {
    app.sign_in_admin().await;
    app.travel(chrono::Duration::hours(25));
    app.get("/blog/admin/posts").await.assert_redirect("/auth/login");
}
```

| Method | What it does |
|---|---|
| `app.travel(duration)` | moves the clock; a negative duration moves it back |
| `app.travel_to(instant)` | moves it to `instant` |
| `app.freeze()` | stops it |
| `app.travel_back()` | back to the system time, running |
| `app.now()` | the time on the clock |

- The clock runs with the system time until it is frozen. For an exact time, `app.freeze()` first,
  then `app.travel_to(instant)`.
- Each test app has its own clock: a `travel` in one test never moves another. Every request of the
  app runs inside it, and so does the body of a `#[rwfw_macros::test]`.
- Sessions, the flash, the cache, the rate limits, the outbound budgets and the `created_at` of the
  generated code read this clock. A session created before a `travel_to` far ahead has expired there:
  travel first, then sign in.

**What the clock does not reach:**

- `chrono::Utc::now()` called directly. Use `rwfw_core::clock::now()`. To catch the calls left,
  add to `clippy.toml`:

  ```toml
  disallowed-methods = [
    { path = "chrono::Utc::now", reason = "use rwfw_core::clock::now(), which tests can move" },
  ]
  ```

- `NOW()` and `CURRENT_TIMESTAMP` in SQL, and column defaults that use them: pass the time from Rust.
- Code that measures with `Instant`.
- A task spawned without the clock. A task the app spawns from a request carries it:
  `tokio::spawn(state.clock.clone().scope(work))`.

`rwfw_core::clock::Clock` is the clock itself: `Clock::current()`, `clock.scope(future)` and, in
tests of your own, `Clock::controlled()`.

## Factories

A factory writes the rows a test needs and fills in what the test does not say.

```rust
// crates/modules/blog/src/factories/post.rs
use rwfw_core::testing::fake::faker::lorem::en::{Paragraph, Sentence};
use rwfw_core::testing::{Factory, UserFactory};

use crate::models::post::Post;

#[derive(Clone, Debug, Factory)]
#[factory(model = Post, timestamps)]
pub struct PostFactory {
    #[factory(fake = Sentence(2..5))]
    pub title: String,
    #[factory(fake = Paragraph(1..3))]
    pub body: String,
    #[factory(belongs_to = UserFactory)]
    pub author_id: uuid::Uuid,
    #[factory(default = true)]
    pub published: bool,
}

impl PostFactoryBuilder {
    /// A post that is not published yet.
    pub fn draft(self) -> Self {
        self.published(false)
    }
}
```

```rust
let post = PostFactory::new().title("Hello").create(&app).await;
let drafts = PostFactory::new().draft().create_many(&app, 3).await;
```

`rwfw_core::testing::Factory` is both the derive and its trait, as `serde::Serialize` is.

### The struct

Each field is a column. The struct says where the rows go:

- **`model = Post`:** a SeaORM entity, its `Model` or the alias of it. The table comes from the entity,
  and `create` returns the model as the database wrote it. The compiler checks that each field is a
  column of the model, with the same type.
- **`table = "billing.accounts"`:** a table without an entity, for an app that writes its SQL by hand.
  `create` returns a `Row`, read with `row.get::<String>("name")`. With `returns = Account`, a type that
  derives SeaORM's `FromQueryResult`, it returns that type.
- **`timestamps`:** `created_at` and `updated_at` take the test's clock. Without it they keep the
  database's default, the server's time, which `app.travel` does not move.

A column the struct leaves out keeps the database's default, such as a serial `id`.

### The fields

| Attribute | The value of the field |
|---|---|
| none | `Default::default()`: `""`, `0`, `false`, `None` |
| `default = expr` | the expression; `n`, the row's number in the factory's sequence, is in scope |
| `fake` | a value of the field's type from `fake`'s `Faker` |
| `fake = expr` | a faker: `Sentence(2..5)`, `SafeEmail()`, `1..100`, `Name()` from `faker::name::pt_br` |
| `belongs_to = UserFactory` | the `id` of a parent row (see "Relations"); `key = field` reads another field of the parent |
| `setter = name` | the name of the field's setter, for a field named like a method of the builder (`state`, `sequence`, `make`, `create`, `create_many`) |

`n` counts from 1 in each test, per factory, and `make` takes a number too. A unique column uses it:
`#[factory(default = format!("user{n}@example.test"))]`. A fake value can repeat; `n` does not.

### The builder

`PostFactory::new()` returns a `PostFactoryBuilder`:

- **A setter per field,** such as `.title("Hello")`. It takes anything that converts into the field's
  type, and the value holds for every row of the call.
- **`.state(|post| ...)`** changes the row after the defaults. Setters and states apply in the order of
  the calls. A field that depends on another, such as a slug from the title, is a state.
- **`.sequence(|post, i| ...)`** is a state that gets the index of the row in the call:
  `.sequence(|post, i| post.published = i % 2 == 0)`.
- **A named state** is a method the app writes on the builder, like `draft()` above.
- **Writing:**
  - `.create(&app).await` writes one row and returns it;
  - `.create_many(&app, n).await` writes `n` rows;
  - `.make(&app)` builds the row without writing anything, to post it in a form or compare it. A
    `belongs_to` field keeps the default of its type.

A database error fails the test at its line, with the factory, the table and the error.

### The seed

`rwfw_core::testing::fake` is the `fake` crate, so the app does not declare it. Each test draws a seed
for its sample data and prints it:

```text
rwfw test seed: 16306753972273941043 (RWFW_TEST_SEED=16306753972273941043 repeats this test's sample data)
```

`cargo test` shows that line when the test fails. `RWFW_TEST_SEED=<seed> cargo test <name>` gives the
test the same values again. `TestApp::builder().seed(42)` fixes the seed of one app, and `app.seed()`
reads it. Two tests running at once never share a generator.

### Relations

- **Belongs to:** a row without a value for a `belongs_to` field gets a parent of its own.
- **One parent for every row:** the derive writes a `for_<name>` for each `belongs_to`, named after the
  field without `_id`. `PostFactory::new().for_author(UserFactory::new().admin()).create_many(&app, 3)`
  writes one user and three posts by that user.
- **A parent that exists:** the field's setter, `.author_id(user.id)`. No parent is written.

The parent is a factory with `model` or `returns`, because the derive reads its `id`.

### Users

`rwfw_core::testing::UserFactory` writes to `auth_users`, the table of mod-auth:

```rust
let editor = UserFactory::new().role("editor").create(&app).await;
app.sign_in(editor.id).await;
```

- The name comes from `fake`, the e-mail is `user{n}@example.test` and the password is `password`.
  `.name(..)`, `.email(..)` and `.password(..)` set them.
- The e-mail is confirmed: the row has `email_verified_at` (0.1.0-alpha.24). `.unverified()` leaves it
  empty, for a test of the confirmation or of a user who has not confirmed.
- `.role("editor")` gives a role, created when the app has none of that name. `.admin()` is
  `.role("admin")`.
- `.permission("blog.posts.create")` gives a permission through a role of the user's own. A permission
  no module declares fails the test.
- It returns a `TestUser { id, name, email, password }`, with the password in clear for a sign-in form.

### Where factories live

A module keeps its factories in `src/factories/`, behind a `testing` feature of its own, so they stay
out of the production build:

```rust
// the module's src/lib.rs
#[cfg(feature = "testing")]
pub mod factories;
```

```toml
# the module's Cargo.toml
[features]
testing = ["rwfw-core/testing"]
```

```toml
# the app's Cargo.toml: `cargo test` turns the feature on, `cargo build` does not
[dev-dependencies]
mod-blog = { path = "../modules/blog", features = ["testing"] }
```

A factory that only the app's tests use can live in its `tests/`, without a feature. `rwfw generate model`
and `rwfw generate scaffold` write the factory and these lines; the scaffold also writes a test of its
pages in `crates/app/tests/<module>_<resource>.rs`.

## A real server

Some things need TCP: a browser, an SSE stream (it never ends, so its body cannot be read whole;
[Live pages](#live-pages) has helpers for the framework's own), a client of your own.

- `app.serve().await` serves the same app (same database, same clock) on a free port of `127.0.0.1`
  and returns its URL. It stops when the app goes. Its requests do not use the jar.
- `rwfw_core::testing::serve(router).await` serves any `Router`: a stub of an outside service the app
  calls, such as an API or an identity provider. It returns a `TestServer`; the server stops when
  that value goes. `serve_with(|url| router)` is for a stub that names its own URL in its answers,
  such as an OIDC discovery document.

A browser test of a flow that mails a link serves the test app itself, `app.serve()`, so the jobs and the
`memory` transport are the harness's: after the browser sends the form, `app.jobs().drain().await` sends the
mail, and the link from `app.mail().last_to(..)` is opened in the browser. The browser tests of the RWFW
repository do this for the password reset and the confirmed sign-up (`crates/rwfw-app/tests/e2e.rs`).

## The bus

`app.bus().await` gives a `TestBus`, which records every message the app's bus delivers from that moment
on, with no limit. The bus itself is in [BUS.md](BUS.md) (`rwfw docs bus`).

```rust
#[rwfw_macros::test]
async fn paying_an_order_tells_its_page(app: TestApp) {
    let bus = app.bus().await;
    app.sign_in_admin().await;

    app.post("/orders/42/pay").await.assert_redirect("/orders/42");

    let message = bus.wait_for("orders.42").await;
    assert_eq!(message.id(), "42");
    bus.settle().await;
    bus.assert_not_delivered("orders.43");
}
```

| Method | What it does |
|---|---|
| `bus.wait_for(channel).await` | waits up to 5 s for a message on the channel and returns the first one; fails with what did arrive |
| `bus.assert_delivered(channel)` | fails unless a message on the channel was recorded |
| `bus.assert_not_delivered(channel)` | fails if one was |
| `bus.settle().await` | waits until everything committed so far has reached the recorder and the app's subscriptions |
| `bus.gap().await` | sends a gap to every subscription of the app, as when the bus loses its connection |
| `bus.delivered()` | the messages recorded so far, in the order the bus delivered them |
| `bus.app_bus()` | the app's `Bus`, to subscribe or publish from the test |

The two asserts give the `TestBus` back, to chain:
`bus.assert_delivered("orders.42").assert_not_delivered("orders.43")`.

The test uses the driver of its database. On Postgres the recorder sees what the listener heard: what
committed, after the commit, and nothing of a rollback. On SQLite the memory bus records each message
when it is published.

On Postgres a message comes back through the database a moment after the request answers. So
`wait_for` a message before you assert on it, and `settle` before `assert_not_delivered`, which would
pass too early otherwise. `settle` publishes a marker of its own through the app's pool and waits for
it. The bus delivers in the order of the commits, so what committed before the marker has arrived. It
does not wait for what a subscriber does after it receives, such as the refresh a live page sends. The
marker reaches no subscription and is not in `delivered()`. `settle` fails the test, with the state of
the bus, when the bus does not listen or the marker does not come back within 5 s.

Assert on which channels got a message, never on how many. Postgres folds identical messages of one
transaction into one, and the memory bus does not.

On Postgres, `app.bus()` opens the bus's listener, so the tests that call it hold one more connection to
their database. It fails the test when the bus does not listen within 5 s, and when the router did not
come from `RwfwApp::build`. When the test ends, the app closes its bus before its database goes.

A live page's stream is tested with `app.stream(..)` ([Live pages](#live-pages)), not with the bus's
recorder.

### Another instance

`app.another_instance(build_router).await` boots a second instance of the same app on the same database,
for what two instances do together:

```rust
#[rwfw_macros::test]
async fn an_order_paid_on_one_instance_reaches_the_other(app: TestApp) {
    if app.db().get_database_backend() != sea_orm::DatabaseBackend::Postgres {
        return; // on SQLite each instance has a bus of its own
    }
    let other = app.another_instance(myapp::build_router).await;
    let bus = app.bus().await;

    other.sign_in_admin().await;
    other.post("/orders/42/pay").await.assert_redirect("/orders/42");

    bus.wait_for("orders.42").await;
}
```

- It takes the first instance's config, with its `.config(..)`, and runs no migration: the database is
  migrated already.
- It shares the clock and the factories' sequences with the first, so a factory does not write
  `user1@example.test` twice.
- It has its own bus, so its own `bus()` recorder, and its own cookies and pools, `db()` included.
- The database goes with the last instance, not the first.

### Only on Postgres

The memory bus of SQLite does not see commits, and it lives in one process. Three kinds of test hold
only on Postgres:

- a test that a rollback publishes nothing. On SQLite a message goes out when it is published, before
  the commit, also in a transaction that then rolls back; and `ScopedDb` there has no transaction for
  the request;
- a test that reads with `app.db()` right after `wait_for` a message published in a raw transaction
  (`Scope::begin`, `db.begin()`). On SQLite the message can arrive before that commit, and `app.db()`,
  another pool, reads the last commit at once;
- a test of two instances. A message crosses from one instance to the other only through Postgres.

An app that tests on both databases returns early from those on SQLite, as in the example above. An app
whose `config/test.yaml` names a Postgres server runs all of them.

## Live pages

A live page listens to a channel with `<x-stream>` ([STREAMS.md](STREAMS.md), `rwfw docs streams`).
`app.stream(..)` opens its stream, `GET /__rwfw/stream`, and reads it event by event. It opens a real
connection to one `serve()` of the app, with the jar's session cookie: the in-memory requests
(`app.get`) read the whole body, so they cannot read a stream that never ends. The server is the
same app, with the same database and clock, and the first stream of a test starts it.

```rust
#[rwfw_macros::test]
async fn a_new_post_refreshes_the_list(app: TestApp) {
    let token = app.channel_token("blog.posts", &[], None);
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;

    app.sign_in_admin().await;
    app.post("/blog/posts")
        .form(&[("title", "Live Post"), ("body", BODY)])
        .await
        .assert_status(303);
    // The page's GET brings the new card, by morph.
    stream.assert_refresh().await;
    app.get("/blog/posts").await.assert_ok().assert_see_text("Live Post");
}
```

Wait for `rwfw-open` before you publish: the stream subscribes before it sends it, so a message
sent after it is not lost.

### The token and the request

- `app.channel_token(pattern, &[("id", "42")], Some(user.id))` makes the token a page of that user's
  session would get from `channel('pattern', ..)`; `None` is a visitor without a session. It fails
  the test when the pattern is not declared or a parameter is missing. Or read the token from the
  page: the `channel` attribute of its `<rwfw-stream>`.
- `app.stream(&[&token])` takes more tokens, as a page with several `<x-stream>` sends, and then:

| Method | The request |
|---|---|
| `.since(ms)` | `?since=`: the page knows everything up to `ms` of the system clock (`rwfw_core::streams::now_ms()`) |
| `.back()` | `r=back`: the tab came back |
| `.retry()` | `r=retry`: the same tokens again, after an error or a stop |
| `.header(name, value)` | a header, such as `Origin` or `Last-Event-ID` |
| `.same_origin()` | the `Origin` of the served app, as a page of it sends |

  and `.open().await` sends it. The headers have arrived when `open` returns; the events come as they
  go out.
- `app.data_stream("/sync/events")` opens a route of the app's own that answers with
  [`streams::Data`](STREAMS.md#outside-the-browser-streamsdata), with the session's cookie too. Give
  it the route's own credentials with `.header(..)`:

```rust
let mut stream = app
    .data_stream("/live/sync/5")
    .header("x-device", "5")
    .open()
    .await;
assert_eq!(stream.status(), 200);
stream.wait_for("rwfw-open").await;
// ... publish on the device's channel
let message = stream.next_message().await;
assert_eq!(message.json()["channel"], "live.devices.5");
```

### Reading the stream

A `TestStream` is an open stream. Every wait fails the test, with the line that called it, when
nothing comes in 5 s.

| Method | What it does |
|---|---|
| `next_event().await` | the next event; `None` once the stream ended |
| `next_within(duration).await` | the next event within `duration`; `None` when the stream ended or nothing came, which is how a test asserts a silence |
| `wait_for(name).await` | skips events until one named `name`, and fails with the ones it skipped |
| `assert_refresh().await` | the next `rwfw-refresh` |
| `assert_stopped(reason).await` | the next `rwfw-stop`, with that `reason` (`denied`, `signed_out`, `full`, `renew`, `invalid`) |
| `assert_quiet(duration).await` | nothing but ticks for `duration` |
| `next_message().await` | the next message of a data stream, an unnamed event, skipping ticks |
| `status()`, `header(name)` | the answer's status and a header, for a refusal that is not a stream |

A `StreamEvent` has `name`, `id`, `retry` and `data`, and `json()` reads the data. `channels()` reads
a refresh's channels, `Some(vec!["blog.posts"])`, and gives `None` for a refresh of everything.

### Blocks

A page whose `<x-stream>` has `block="posts"` answers its refresh with that block alone
([STREAMS.md](STREAMS.md#blocks)). The request and the response have helpers for it:

```rust
#[rwfw_macros::test]
async fn the_list_refreshes_its_block(app: TestApp) {
    PostFactory::new().title("Live Post").create(&app).await;
    let answer = app.get("/blog/posts").blocks(&["posts"]).await.assert_ok();
    assert!(answer.block("posts").contains("Live Post"));

    // A name the template does not have as a block: the whole page.
    app.get("/blog/posts").blocks(&["nope"]).await.assert_full_page();
}
```

- `TestRequest::blocks(&["posts"])` sends `X-Rwfw-Refresh: 1` and `X-Rwfw-Block: posts`, as the
  script does.
- `TestResponse::block("posts")` gives the HTML inside `<template data-rwfw-block="posts">`, and
  fails when the whole page came or the block is not in the answer.
- `assert_full_page()` checks that no block came.

### Access that changes

The stream checks its rules again while it lives, and a test moves what the check reads:

```rust
#[rwfw_macros::test]
async fn taking_the_role_stops_the_page() {
    let app = TestApp::boot(build, rwfw_app::run_migrations).await;
    let admin = app.sign_in_admin().await;
    let token = app.channel_token("admin.board", &[], Some(admin));
    let mut stream = app.stream(&[&token]).open().await;
    stream.wait_for("rwfw-open").await;

    sql!("DELETE FROM auth_user_roles WHERE user_id = {admin}")
        .execute(app.db())
        .await
        .unwrap();
    rwfw_core::streams::recheck_user(&app.state().bus, app.db(), admin)
        .await
        .unwrap();
    // The refresh first: the page's GET shows what the person may see now.
    stream.assert_refresh().await;
    stream.assert_stopped("denied").await;
}
```

- `rwfw_core::streams::recheck_user(&app.state().bus, app.db(), user)` sends the notice that a role
  change in the app would send. `recheck_all` and `recheck_key` are the other two.
- `app.sign_out()` ends the jar's session and publishes `auth.signed_out`, as the logout does: the
  streams of that session stop with `signed_out`, and the user's other sessions stay.
- `app.travel(..)` moves the clock the periodic check reads. A session that expired is found at the
  next check:

```rust
let app = TestApp::builder()
    .config("streams.recheck_secs", 1)
    .boot(build, rwfw_app::run_migrations)
    .await;
// ... sign in, open the stream
app.travel(chrono::Duration::days(2));
stream.assert_refresh().await;
stream.assert_stopped("signed_out").await;
```

### What the harness changes

- It sets `streams.refresh_min_ms: 0`, so a refresh does not wait after the one before.
- It accepts `streams.*` values below their range, which the boot refuses elsewhere: a lifetime
  (`max_lifetime_secs: 3`) or a check (`recheck_secs: 1`) in seconds, a tick (`tick_secs: 1`) and
  a presence TTL (`presence_ttl_secs: 1`).
- It never starts the presence actor: a test runs its rounds with `app.streams().sweep()`.
- A page rendered in the instance's first 2 s refreshes once when its stream opens
  ([STREAMS.md](STREAMS.md#changed-since)). A test that checks for silence opens the stream without
  `since`, or waits that long first.
- The stream reads the system clock for `since` and `now_ms()`, not the app's clock, which
  `app.travel(..)` moves.

### A test binary of its own

Every `channel!` linked into a binary is checked at the boot of every app built in that binary: a
channel the app does not declare stops the boot. A crate whose tests use `channel!` and build apps
that do not declare that channel puts the stream tests in a `[[test]]` of their own:

```toml
# crates/rwfw-core/Cargo.toml: tests/streams.rs declares its channels itself
[[test]]
name = "streams"
required-features = ["testing"]
```

An [event](EVENTS.md) with `broadcast` counts as a `channel!`: the app of every binary it is linked
into declares its channels.

### Sockets and presence

`app.socket(path)` opens a real WebSocket on a route that answers with
[`streams::Socket`](SOCKETS.md), and `app.streams()` runs the presence's rounds:

```rust
let mut socket = app
    .socket("/api/wired/socket")
    .header("authorization", &format!("Bearer {token}"))
    .open()
    .await;
socket.assert_open().await;
let tasks: Vec<Task> = socket.call("wired.pending", json!(null)).await.unwrap();
app.streams().sweep().await;
app.streams().assert_online("device:7").await;
```

`TestSocket` has `assert_message`, `assert_resync`, `assert_stop`, `assert_closed(code)`,
`call::<T>` with a `CallError { status, body }`, `send_call` and `reply(ref)`, `ping`, `close` and
`drop_connection`; `.refused()` reads an answer before the upgrade. The whole list, and what
`app.travel(..)` moves, are in [SOCKETS.md](SOCKETS.md#testing).

### In the browser

`crates/rwfw-app/tests/e2e.rs` drives `<x-stream>` in Chromium, for what only a browser shows: the
morph of a refresh, two streams of a page sharing one connection, a stream that ends and opens again,
a block applied with the rest of the page left alone, a refresh that waits for a form in flight.
It runs with `RWFW_E2E=1` ([A real server](#a-real-server)) and skips without it.

## Events

`app.events()` records each `state.dispatch` of the app since it was built, with the typed event and
its outcome ([EVENTS.md](EVENTS.md)). The listeners run for real: those of the transaction inside the
dispatch, the queued ones with `app.jobs().drain()`. There is no fake that cuts them off.

```rust
#[rwfw_macros::test]
async fn an_edit_dispatches_post_updated(app: TestApp) {
    app.sign_in_admin().await;
    let post = PostFactory::new().create(&app).await;
    let location = format!("/blog/posts/{}", post.id);
    app.put(&location)
        .form(&[("title", "After"), ("body", BODY)])
        .await
        .assert_redirect(&location);
    app.events()
        .assert_dispatched_where::<PostUpdated>(|event| event.post_id == post.id)
        .assert_not_dispatched::<PostCreated>();
}
```

| Method | What it checks |
|---|---|
| `assert_dispatched::<E>()` | at least one `E` held |
| `assert_dispatched_where::<E>(\|e\| ..)` | one that held passes the check |
| `assert_dispatched_times::<E>(n)` | exactly `n` held |
| `assert_not_dispatched::<E>()` | none held |
| `assert_nothing_dispatched()` | no event held |
| `assert_dispatched_undone::<E>()` | one was undone |
| `assert_listener_queued(name).await` | the job of the queued listener `name` went in, in any state |

A dispatch is **undone** when a listener of its own failed, when an outer dispatch rolled back, or
when the request's transaction rolled back (Postgres; on SQLite a request has no transaction, so its
dispatches stay). The asserts leave the undone ones out, except `assert_dispatched_undone`, which
tests the error path. What reached the live pages is `app.bus()`, which on Postgres sees only what
committed. Without the router of `RwfwApp::build`, `app.events()` panics.

## Jobs

`app.jobs()` runs the app's jobs on the real table, with the real runner, in the test's task and on the
app's clock. No worker, watcher or `on_worker` hook starts by itself in a test: the test says when jobs
run.

```rust
#[rwfw_macros::test]
async fn paying_sends_the_receipt(app: TestApp) {
    let jobs = app.jobs();
    app.post("/billing/invoices/42/pay").send().await.assert_redirect();
    jobs.assert_enqueued_where::<SendReceipt>(|job, info| job.invoice_id == 42 && info.tenant() == Some("7"))
        .await;
    jobs.run_due().await.assert_all_completed();
    app.assert_database_has("invoices", json!({"id": 42, "receipt_sent": true})).await;
}

#[rwfw_macros::test]
async fn a_failing_receipt_retries_then_dies(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Enqueue::new(SendReceipt { invoice_id: 42 }).scope(Scope::new().tenant(7)))
        .attempt(10)
        .await
        .assert_dead();
}
```

- **`run_due()`** claims what is due by the app's clock, from every queue, and runs it in the test's task.
  What those jobs enqueue waits for the next pass. The report has `assert_all_completed()`,
  `assert_ran(n)`, `completed()`, `retrying()`, `dead()` and `names()`.
- **`drain()`** runs passes until nothing is due, and fails past 1000 attempts: a job keeps enqueuing
  another. A retry waits for its backoff, so `app.travel(..)` moves to it.
- **`perform(job)`** puts in a real row and runs it at once; `.attempt(n)` runs it as attempt `n`, to
  test the last attempt. The result has `assert_completed()`, `assert_retrying()`, `assert_snoozed()`,
  `assert_waiting()` (a budget or a rate limit refused it, and it waits without spending an attempt),
  `assert_cancelled()`, `assert_dead()` and `assert_dead_with("fatal")`. A dead job's `on_dead` runs as
  a job of its own: `drain()` after it.
- **The asserts** look at rows in any state and decode their args as the type, so they also check that
  the args go through serde: `assert_enqueued::<J>()`, `assert_enqueued_where::<J>(|job, info| ..)`,
  `assert_enqueued_times::<J>(n)`, `assert_not_enqueued::<J>()` and `assert_nothing_enqueued()`.
  `waiting::<J>()` returns the waiting jobs with their rows.
- **`maintain()`** is one round of the maintenance: the due jobs staged, lapsed leases rescued, expiry
  and retention, and the sweeps of the cache, the rate limits and the budgets. With `app.travel(..)` it
  tests them.
- **`watch_once()`** is one round of the watcher: the backlog sample, the brake and the alarms, the
  schedules' included. The growth
  alarm wants five rounds a minute apart (`app.travel(Duration::minutes(1))` between them).
- **`start_worker()`** starts a real worker in the background, with the app's `on_worker` hooks, for a
  test of two instances; it stops when the guard it returns goes, or as SIGTERM stops it with
  `guard.shutdown(deadline)`, which gives the running jobs back and returns their ids. `wait_idle()` waits up to 5 s until it
  runs nothing and nothing is due.
- **Services.** `TestApp::builder().provide(value)` puts a fake in place of a service the app provides,
  before the boot, so `state.get::<T>()` in a handler and `ctx.get::<T>()` in a job get the fake.
  `another_instance` gets the same fakes. A fake of a type the app never provided fails the boot: provide
  the exact type the app gets, such as `Arc<dyn MailBackend>`.
- **Chains and batches** ([JOBS.md](JOBS.md#chains)). `drain()` runs a whole chain when its steps have no
  `delay`; a step with a `delay` waits for its time, so `app.travel(..)` first. Past 1000 attempts `drain()`
  fails, so for a batch of more than 1000 members check the rows of `rwfw_jobs`. The report's `names()` has the
  order of the steps, and `cancelled()` counts the attempts that left a job cancelled. `jobs.batch(id)` returns
  a `BatchInfo { name, total, pending, completed, failed, cancelled, caught, cancelled_at, finished }`, and
  `assert_batch_finished(id)` and `assert_batch_open(id)` check the end. `assert_chained::<A, B>()` checks
  that a job `A` has `B` as the next step of its chain.

  ```rust
  let made = state.jobs.batch_in(&db, Batch::new("import").add_many(rows).then(ImportDone { import })).await?;
  jobs.drain().await.assert_all_completed();
  jobs.assert_batch_finished(&made.id).await;
  assert_eq!(jobs.batch(&made.id).await.completed, 50);
  ```

  What a failed parent leaves, in a chain or a batch, is atomic only on Postgres: a test of "the parent that
  fails leaves no next step", of "two workers finish the last members together and the `then` runs once"
  (`start_worker()` twice), of `cancel_batch_in` with members ending at the same time, and of the `DELETE` of
  `completed_hours = 0` that still counts, runs only when `RWFW_TEST_DATABASE_URL` is set. On SQLite the
  request's connection commits each command, so those cases do not exist there.
- **Steps** ([JOBS.md](JOBS.md#steps)). `jobs.steps(id)` gives the names a job recorded, in order. A `sleep_until` ends the
  attempt, which counts as one that waits: `run_due()`, then `app.travel(..)` past the date, then `run_due()` again.

  ```rust
  jobs.run_due().await.assert_ran(1);                          // provision, welcome, and it sleeps
  assert_eq!(jobs.steps(id).await, ["provision", "welcome", "trial-end"]);
  app.travel(chrono::Duration::days(15));
  jobs.run_due().await.assert_all_completed();                 // close
  ```

- **The transaction**, as in the worker. On Postgres each job runs in its transaction: what it writes
  through `ctx.db()` commits with its completion and goes back when it fails, `ctx.db().commit()` ends it
  early, and the scope's settings are in it (`rwfw.tenant_id`, `rwfw.user_id`, the role of an unscoped
  job), which the app's row-level security policies read. On SQLite each command commits, in the worker as in
  the test.
- On Postgres a request that rolls back leaves no job. On SQLite the request's connection commits each
  command, and the job stays, as the data does.

## Schedules

The scheduler never runs by itself in a test either. `app.schedule()` registers the app's schedules and runs
the rounds that are due on the app's clock, by the code of the worker's loop (`docs/SCHEDULE.md`).

```rust
#[rwfw_macros::test]
async fn reconcile_runs_every_fifteen_minutes(app: TestApp) {
    app.freeze();
    let schedule = app.schedule();
    schedule.run_due().await.assert_nothing_fired();       // registers: counts from now
    schedule.travel_to_next("accounts.reconcile").await;
    schedule.run_due().await.assert_fired("accounts.reconcile");
    app.jobs().drain().await.assert_all_completed();
}

#[rwfw_macros::test]
async fn a_failing_reconcile_is_retried_at_the_next_time(app: TestApp) {
    app.freeze();
    let schedule = app.schedule();
    schedule.run_due().await;
    schedule.travel_to_next("accounts.reconcile").await;
    schedule.run_due().await.assert_fired("accounts.reconcile");
    assert_eq!(app.jobs().run_due().await.retrying(), 1);  // the provider is down
    schedule.travel_to_next("accounts.reconcile").await;
    schedule.run_due().await.assert_advanced("accounts.reconcile");
}
```

- **`run_due()`** registers the rows (a new row starts at the clock's time, so nothing is due yet) and runs a
  round of every schedule due by the app's clock. A round enqueues; `app.jobs()` runs what it enqueued.
- **`travel_to_next(name)`** moves the clock to the next time of `name` after its mark, exactly, and returns
  it: `Missed::Skip` and the schedules of seconds stay deterministic. Freeze the clock first.
- **`fire(name)`** enqueues the job now, as `rwfw schedule run`.
- **`upcoming(name, n)`** gives the next `n` times after the clock from the definition alone, to check a cron
  and its time zone across a change of daylight saving time.
- **The report** of `run_due()`: `assert_fired(name)`, `assert_not_fired(name)`, `assert_skipped(name)` (the
  previous job still waited or ran), `assert_advanced(name)` (the previous job's retry runs now),
  `assert_failed(name)` (the round rolled back; returns the error) and `assert_nothing_fired()`, and
  `missed(name)`, `times(name)`, `jobs(name)` and `outcome(name)`.
- `app.travel(..)` past several times then `run_due()` tests the missed policy; `start_worker()` does not
  start the scheduler.

## The cache, rate limits and budgets

The cache, the rate limits and the outbound budgets ([CACHE.md](CACHE.md), [LIMITS.md](LIMITS.md)) run as
they do in production, on the test's database and the app's clock: `app.travel(..)` moves their
deadlines, windows and pauses. Each test has a database of its own, and the `memory` driver, which
`auto` picks on SQLite, belongs to the app, so what one test counts never reaches another.

```rust
#[rwfw_macros::test]
async fn the_price_is_cached_for_an_hour(app: TestApp) {
    app.get("/plans").await.assert_ok();
    app.cache().assert_cached("stripe:price:pro").await;
    app.travel(chrono::Duration::minutes(61));
    app.cache().assert_not_cached("stripe:price:pro").await;
}

#[rwfw_macros::test]
async fn five_wrong_passwords_lock_the_email_from_that_address(app: TestApp) {
    app.freeze();
    let user = UserFactory::new().create(&app).await;
    let wrong = [("email", user.email.as_str()), ("password", "not-the-password")];
    for _ in 0..5 {
        app.post("/auth/login").from_ip("203.0.113.7").from("/auth/login").form(&wrong).await;
    }
    app.limits()
        .assert_limited("auth.login.email_ip", &format!("{}|203.0.113.7", user.email))
        .await;
    // the owner, from another address, signs in
    let right = [("email", user.email.as_str()), ("password", user.password.as_str())];
    app.post("/auth/login").from_ip("198.51.100.4").from("/auth/login").form(&right).await
        .assert_redirect("/home");
}
```

| Helper | What it has |
|---|---|
| `app.cache()` | `get_raw(key)`, the JSON of a fresh value; `assert_cached(key)`, `assert_not_cached(key)`; `clear()`, which empties the table, the memory and `local()` |
| `app.limits()` | `assert_limited(name, key)`, `assert_not_limited(name, key)`; `reset_all()`, which forgets every key of every limit |
| `app.budgets()` | `show(name)` and `show_partition(name, partition)`: the pause, the failures, the slots taken, and what the current period spent and holds reserved; `pause(name, duration)`, as a provider's `Retry-After`; `assert_paused(name)`, `assert_not_paused(name)`; `charge_expired()`; `get(name)` and `all()`, to acquire from the test |

- The asserts of `app.limits()` look without counting. They take the key the app passes, not the stored
  one: the address for a limit by address, `"{email}|{address}"` for `auth.login.email_ip`.
- `app.cache()` sees the app's keys, not those of `for_tenant(..)`.
- `show` first waits for what the budgets give back in the background, such as a permit dropped without
  `finish`. On the test's clock the expired reservations are charged only by `charge_expired()` or
  `app.jobs().maintain()`, and a `max_wait` never sleeps: the acquire returns the refusal.
- A limit or a budget shared by two instances is a test with `another_instance`, on Postgres only: on
  SQLite the `auto` driver counts the rate limits in each instance's memory.
- Each helper fails the test when the router did not come from `RwfwApp::build`.

**A test that signs in a lot** meets mod-auth's limits ([AUTH.md](AUTH.md)). Every request comes from
`192.0.2.10`, so more than 20 posts to `/auth/login` in quick succession are refused, and so are the
attempts after 5 wrong passwords on one email. `app.sign_in(..)` does not post the form and does not
count. A test that posts it many times gives the requests their own `.from_ip(..)`, calls
`app.limits().reset_all()`, or turns the limit off in its app's factory:
`.config("limits.rates.auth.login.ip.enabled", false)`.

## Mail

Under the test harness every transport of the config is a `memory` transport with the same name, and
without `mail:` there is one named `memory`. `app.mail()` reads the ledger and those transports
([MAIL.md](MAIL.md), "Tests"):

```rust
#[rwfw_macros::test]
async fn checkout_sends_the_receipt(app: TestApp) {
    app.post("/checkout").form(&input).await.assert_redirect("/orders/1");

    app.mail().assert_queued::<Receipt>(|m| m.to.email() == "ana@example.com").await;
    app.jobs().run_due().await;

    let mail = app.mail().last_to("ana@example.com");
    assert_eq!(mail.subject(), "Your receipt");
    let link = mail.link_containing("/orders/").unwrap();
}
```

- `assert_queued` reads the job's data: check it before `run_due()`, since a sensitive mail's data leave
  the job once it is sent.
- `app.mail().render(value).await` renders a mail without sending it; `fail_next(MailFault::..)` and
  `transport(name).fail_next(..)` make the next send fail with a class, for failover tests.
- `app.url` is `http://localhost`, and the real templates are used: a missing one stops the boot.

### A link from a mail a job sends

mod-auth's "Forgot your password?", the sign-up with the confirmation on, the new link of a confirmation and
the change of email answer the request at once and enqueue the job `auth.link_request`. The mail is enqueued
only when that job runs, so a test runs the queue twice and takes the link from the mail the worker sent:

```rust
use mod_auth::mail::PasswordReset;
use rwfw_core::testing::{TestApp, UserFactory};

async fn with_resets() -> TestApp {
    TestApp::builder()
        .config("auth.password_reset", true)
        .boot(myapp::build_router, myapp::run_migrations)
        .await
}

#[rwfw_macros::test(app = with_resets)]
async fn a_reset_from_the_mail_to_the_new_password(app: TestApp) {
    UserFactory::new().email("ana@example.com").create(&app).await;
    app.post("/auth/password/forgot")
        .from("/auth/password/forgot")
        .form(&[("email", "ana@example.com")])
        .await
        .assert_redirect("/auth/password/forgot");

    app.jobs().run_due().await;                                  // runs auth.link_request
    app.mail()
        .assert_queued::<PasswordReset>(|mail| mail.to.email() == "ana@example.com")
        .await;                                                  // before the send, while the data exist
    app.jobs().run_due().await;                                  // sends the mail
    let link = app.mail().last_to("ana@example.com").link_containing("/auth/password/reset/").unwrap();
    let path = link.strip_prefix("http://localhost").unwrap();

    app.post(path)
        .form(&[
            ("_back", path),
            ("password", "a-new-one-42"),
            ("password_confirmation", "a-new-one-42"),
        ])
        .await
        .assert_redirect("/auth/login")
        .assert_flash("success", "Your password was changed. Sign in with the new one.");
}
```

- The five features of mod-auth that mail links (`auth.password_reset`, `auth.invites`, `auth.login_link`,
  `auth.email_confirmation`, `auth.email_change`) are off unless the config turns them on, and `rwfw new app`
  turns them on, but `login_link`, only in `config/development.yaml` and `config/production.yaml`. With
  `login_link` on, `app.sign_in_by_link(email)` asks for the link, reads it in the mail and signs in. A test turns on the one it
  needs in its factory; with it off, the routes answer 404 and its Mailables are refused
  (`MailSendError::Off`).
- `app.jobs().drain().await.assert_all_completed()` runs both passes at once, for a test that does not look
  at the queued mail.
- A page of a link sends no `Referer` (`Referrer-Policy: no-referrer`), so its form carries its own path in
  `_back` for an error to come back to it. The test posts `_back` instead of `.from(..)`, as the browser does.
- `app.travel(..)` past the link's life tests its expiry; `.from_ip(..)` and `app.limits()` test the limits on
  the requests ("The cache, rate limits and budgets").

## Notifications

`app.notifications()` reads what the app sent (`rwfw docs notifications`, "Tests"):

```rust
let ana = UserFactory::new().create(&app).await;
app.sign_in(ana.id).await;
app.post("/shop/orders/7/ship").send().await.assert_redirect("/shop/orders/7");
app.notifications().assert_notified::<OrderShipped>(Recipient::user(ana.id)).await;
app.notifications().assert_stored(ana.id, |row| row.title == "Order 1042 shipped").await;
app.jobs().drain().await.assert_all_completed();
assert_eq!(app.mail().last_to(&ana.email).subject(), "Your order 1042 has shipped");
```

- A send counts while one of its rows or jobs is in the database: a send in a transaction that rolled back
  does not count.
- A `Recipient::user` without a row in `auth_users` fails the test at `send_in`: create the user with
  `UserFactory`.
- `outcomes()` and `assert_skipped::<N>(to, "mail", Skip::OptedOut)` tell what each job did;
  `render(value, to).await` builds the row and renders the mail without sending.
- The bell is `app.get("/__rwfw/notifications/bell")`; its channel,
  `app.channel_token("rwfw.notifications.{user}", &[("user", &id)], Some(user))`. A binary whose
  notification has `to_database` puts the bell in every signed-in page: a test that reads a page's
  `<rwfw-stream>` skips the one with `frame="rwfw-bell-.."`.

## Storage

`app.storage()` reads what the app stored (`rwfw docs storage`, "Tests"). Under the harness every disk of the
`storage:` section is a `memory` with its name, so a test needs no folder and no credential; without the section
`app.storage()` panics.

```rust
let ticket: UploadTicket = app
    .post("/posts/uploads")
    .json(&json!({ "filename": "cover.png", "content_type": "image/png", "byte_size": PNG.len() }))
    .await
    .assert_ok()
    .json();
app.storage().upload(&ticket, PNG).await;                  // the browser's PUT
app.post("/posts").form(&[("title", "Hi"), ("cover", ticket.token.as_str())]).await.assert_redirect("/posts");
app.storage().assert_stored(&Post::last(app.db()).await.cover);
app.storage().assert_no_pending().await;
```

- `files(disk)`, `bytes(key)`, `assert_stored(key)` and `assert_missing(key)` look at the objects; `pending()`
  and `assert_no_pending()` at the rows of `rwfw_storage_pending`: an object not claimed, a delete not done.
- `app.travel(..)` past `storage.pending_hours`, then `app.storage().sweep().await`, deletes what nobody
  claimed; a `delete_in` takes effect at a `sweep()`. The same `travel` expires a signed URL (410), and
  `app.get(url)` follows the URL of a `memory` disk.
- `app.storage().fail_next(StorageOp::Write)` makes the next operation fail once, as a provider's 503.
- A form with a file: `app.post("/tickets").multipart(Multipart::new().text("title", "x").file("attachment",
  "a.pdf", "application/pdf", PDF))`, with `.csrf_in_body()` for a form posted without Turbo.

## Commands

A command of `rwfw` that runs inside the app's binary (`__rwfw <command>`), a module's own included
([MODULES.md](MODULES.md), "Commands"), runs in a test through `rwfw_core::command::run_with`, on the test's
database and clock, and prints into a buffer:

```rust
/// `<app> __rwfw <args>`: what the command printed, or that and its error.
async fn command(app: &TestApp, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let config = app.config().clone();
    let mut out = Vec::new();
    let result = app
        .clock()
        .scope(rwfw_core::command::run_with(
            &args,
            &config,
            myapp::run_migrations,
            myapp::registered_modules,
            &mut out,
        ))
        .await;
    let text = String::from_utf8(out).unwrap();
    match result {
        Ok(()) => Ok(text),
        Err(error) => Err(format!("{text}{error:#}")),
    }
}

#[rwfw_macros::test(app = with_resets)]
async fn send_reset_queues_a_link(app: TestApp) {
    UserFactory::new().email("ana@example.com").create(&app).await;
    let printed = command(&app, &["auth:send-reset", "ana@example.com"]).await.unwrap();
    assert!(printed.starts_with("Queued a reset link for a***@example.com"), "{printed}");
    app.jobs().drain().await.assert_all_completed();
    assert!(app.mail().last_to("ana@example.com").link_containing("/auth/password/reset/").is_some());
}
```

- `app.config()` carries the test database's URL, so the command connects to it, and `app.clock().scope(..)`
  gives the command the app's clock.
- The command enqueues; nothing runs until the test runs the queue with `app.jobs()`.
- A module's command runs every module's `check` first, as in production: an error of the config comes back
  as the command's error.

## Without the attribute

`TestApp::boot(build_router, run_migrations).await` and `TestApp::builder()` work in any async test.
Requests through the app still run inside its clock; the body of the test does not, so read the time
there with `app.now()`.

## What is not here yet

- Fakes for storage and outside HTTP come with each of those services. Until then, a service of the
  app is swapped with `TestApp::builder().provide(..)` ([Jobs](#jobs)).
