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
async fn with_rate_limit() -> TestApp {
    TestApp::builder()
        .config("security.rate_limit.enabled", true)
        .config("security.rate_limit.max_requests", 3)
        .boot(myapp::build_router, myapp::run_migrations)
        .await
}

#[rwfw_macros::test(app = with_rate_limit)]
async fn the_fourth_sign_in_is_refused(app: TestApp) {
    // …
}
```

`.config(key, value)` changes one key, a dotted path, for that app only. Never use
`std::env::set_var` in a test: it changes every test running at the same time.

### The configuration

The test app reads, in order:

1. `config/default.*` and `config/test.*` of the nearest folder, from the package of the test
   up, that has a `config/` (the root of a generated app);
2. the `RWFW__SECTION__KEY` variables;
3. the `.config(..)` of the builder;
4. `env: test`, the test database URL and a Postgres pool of 4 connections.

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
`app.database_url()` is its URL.

## Requests

`app.get(path)`, `post`, `put`, `patch` and `delete` start a request; `.await` sends it through
every layer of the app (CSRF, rate limit, live validation, shared props) and the router, as a server
would, and gives a `TestResponse`.

| Method | What it does |
|---|---|
| `.form(&[("title", "Hi")])` | a form body; a slice of pairs or a struct; a repeated name is a list |
| `.json(&value)` | a JSON body, and `Accept: application/json` |
| `.header(name, value)` | any header |
| `.from("/posts/new")` | the `Referer`, which a form with errors goes back to |
| `.turbo_frame("id")` | the `Turbo-Frame` header |
| `.accept_turbo_stream()` | the `Accept` Turbo sends with a form |
| `.accept_json()` | `Accept: application/json` |
| `.without_csrf()` | no CSRF token: a form post gets 403 |

- **Cookies.** The app keeps a cookie jar across its requests: what a response sets, the next request
  sends; a cookie past its `Max-Age` or `Expires`, on the app's clock, is dropped. `app.cookie(name)`,
  `app.set_cookie(name, value)` and `app.remove_cookie(name)` reach it.
- **CSRF.** A POST, PUT, PATCH or DELETE sends the token in `X-CSRF-Token`, so a test does not open
  the page to read it. To post the `_csrf` field as a browser without Turbo does, open the page,
  take `app.cookie("rwfw_csrf")` and send it with `.without_csrf()`.
- **Host.** Requests go to `localhost`.

### Signing in

- `app.sign_in(user_id).await` creates a session for the user and puts its cookie in the jar. It
  lasts `auth.session_ttl` seconds (a day when absent).
- `app.sign_in_admin().await` creates the admin (`rwfw_core::testing::ADMIN_EMAIL`, with the `admin`
  role) the first time and signs in; it returns the id.
- `app.sign_out().await` deletes the session and its cookie.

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
| `assert_json(pointer, value)` | the JSON at the pointer (`/errors/title/0`, or `""` for all) equals `value` |

To read rather than assert: `status()`, `header(name)`, `text()`, `bytes()`, `json::<T>()`,
`select(css)` (a list of `Node`, with `text()`, `html()`, `inner_html()`, `attr(name)` and its own
`select`), `turbo_stream(action, target)` (the `Node` of its `<template>`) and `carried()`.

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
- Sessions, the flash and the `created_at` of the generated code read this clock. A session created
  before a `travel_to` far ahead has expired there: travel first, then sign in.

**What the clock does not reach:**

- `chrono::Utc::now()` called directly. Use `rwfw_core::clock::now()`. To catch the calls left,
  add to `clippy.toml`:

  ```toml
  disallowed-methods = [
    { path = "chrono::Utc::now", reason = "use rwfw_core::clock::now(), which tests can move" },
  ]
  ```

- `NOW()` and `CURRENT_TIMESTAMP` in SQL, and column defaults that use them: pass the time from Rust.
- Code that measures with `Instant`, such as the rate limit.
- A task spawned without the clock. A task the app spawns from a request carries it:
  `tokio::spawn(state.clock.clone().scope(work))`.

`rwfw_core::clock::Clock` is the clock itself: `Clock::current()`, `clock.scope(future)` and, in
tests of your own, `Clock::controlled()`.

## A real server

Some things need TCP: a browser, an SSE stream (it never ends, so its body cannot be read whole),
a client of your own.

- `app.serve().await` serves the same app (same database, same clock) on a free port of `127.0.0.1`
  and returns its URL. It stops when the app goes. Its requests do not use the jar.
- `rwfw_core::testing::serve(router).await` serves any `Router`: a stub of an outside service the app
  calls, such as an API or an identity provider. It returns a `TestServer`; the server stops when
  that value goes. `serve_with(|url| router)` is for a stub that names its own URL in its answers,
  such as an OIDC discovery document.

## Without the attribute

`TestApp::boot(build_router, run_migrations).await` and `TestApp::builder()` work in any async test.
Requests through the app still run inside its clock; the body of the test does not, so read the time
there with `app.now()`.

## What is not here yet

- Factories for test data come with R14a. Until then, create rows through the app's routes, its
  repositories with `app.db()`, or SQL.
- Fakes for mail, queues, storage and outside HTTP come with each of those services.
