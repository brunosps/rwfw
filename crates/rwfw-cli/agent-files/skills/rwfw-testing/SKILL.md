---
name: rwfw-testing
description: "Write or fix tests of an RWFW app: routes, forms, sign-in, flash, turbo-streams, the database, the bus and live pages (streams, blocks), events and listeners, jobs and schedules, the cache, rate limits and budgets, two instances of the app, or anything that depends on the time. Use before adding a test or changing code that reads the current time."
---
<!-- rwfw:generated -->

1. Run `rwfw docs testing` and read the whole guide; it is the version of RWFW this app uses.
2. Rules that matter here:
   - a test of a route is `#[rwfw_macros::test] async fn name(app: TestApp)`, with
     `use rwfw_core::testing::TestApp;`, in `crates/app/tests/`. The app runs in memory with a
     database of its own, so tests run in parallel; never share a database between tests, never add a
     `serial` lock, never make emails unique with a counter;
   - requests go through `app.get(..)`, `app.post(..).form(..)` and the like, then `.await`. CSRF and
     cookies are handled: never fetch a page only to read its token. Sign in with `app.sign_in(user_id)`
     or `app.sign_in_admin()`;
   - create the rows a test needs with factories (`PostFactory::new().create(&app)`,
     `UserFactory::new().role("editor")`), not with SQL or with requests that are not under test. A
     module's factories live in its `src/factories/`, behind its `testing` feature; a unique column
     uses `n`, never a counter of the test's own;
   - `UserFactory` users have a confirmed email; `.unverified()` makes one who has not confirmed. A
     `CurrentUser` built by hand comes from `CurrentUser::new(id, name, email)`, never a struct literal;
   - a link mod-auth mails (reset, confirmation, change) comes from the mail the worker sent: turn the
     feature on with `TestApp::builder().config("auth.password_reset", true)`, then `app.jobs().run_due()`
     runs `auth.link_request`, `app.mail().assert_queued::<T>(..)` checks the mail, a second `run_due()`
     sends it, and `app.mail().last_to(..).link_containing(..)` gives the link. A module's command runs
     with `rwfw_core::command::run_with(..)`;
   - check pages with the asserts (`assert_redirect`, `assert_errors`, `assert_flash`,
     `assert_select`, `assert_see_text`, `assert_turbo_stream`, `app.assert_database_has`), not with
     `contains` on the body: a CSS selector does not break when a class changes;
   - a page that lists rows takes `.assert_no_repeated_queries()`, which fails on a query for each row, and
     `.assert_queries_at_most(n)` when its cost matters (`rwfw docs tracing`);
   - a feature of the app is turned on for one test with `app.set_feature(NEW_CHECKOUT, true).await`
     (`rwfw docs features`);
   - code reads the time with `rwfw_core::clock::now()`, never `chrono::Utc::now()`, so a test can
     move it with `app.travel(..)`, `app.travel_to(..)` and `app.freeze()`. `NOW()` in SQL and `Instant`
     do not follow the test clock;
   - a setting a test needs goes through `TestApp::builder().config(key, value)` in a factory named by
     `#[rwfw_macros::test(app = path::to::factory)]`; never `std::env::set_var`;
   - an app on Postgres tests on Postgres: `config/test.yaml` names the server, and the test user needs
     `CREATEDB`. Each test gets a clone of a migrated template, dropped at the end;
   - a test of a notification creates the user with `UserFactory` (a `Recipient::user` without a row
     in `auth_users` fails the test), then `app.notifications().assert_notified::<N>(to).await`,
     `assert_stored(..)` and, after `app.jobs().drain()`, `app.mail().last_to(..)`;
   - a test of files looks with `app.storage()` (`assert_stored(locator)`, `assert_no_pending().await`,
     `bytes(..)`): the browser's direct upload is `app.storage().upload(&ticket, bytes).await`, and
     `app.travel(..)` then `sweep().await` tests what expires; a multipart form is
     `app.post(path).multipart(Multipart::new().text(..).file(..))`, with `.csrf_in_body()` for one posted
     without Turbo (the `rwfw-storage` skill);
   - a test of what the app publishes takes `let bus = app.bus().await;` before the request, then
     `bus.wait_for("orders.42").await`, and `bus.settle().await` before `bus.assert_not_delivered(..)`.
     Assert on channels, never on how many messages arrived. `bus.gap().await` tests what a subscriber
     does on a gap;
   - a test of two instances uses `app.another_instance(build_router).await`. It, a test that a rollback
     publishes nothing, and a test that reads right after a message from a raw transaction hold only on
     Postgres: an app that also tests on SQLite returns early from them there;
   - a live page (`<x-stream>`) is tested over a real connection: `let token = app.channel_token(pattern,
     &[("id", "42")], Some(user.id));`, `let mut stream = app.stream(&[&token]).open().await;`,
     `stream.wait_for("rwfw-open").await`, then the write, then `stream.assert_refresh().await`. Also
     `assert_stopped(reason)`, `assert_quiet(duration)`, `app.data_stream(path)` and `next_message()`;
     `recheck_user`, `app.sign_out()` and `app.travel(..)` move the checks. A refresh's `channels()` names
     what changed (`None` is everything). A block: `app.get(path).blocks(&["posts"]).await` and
     `.block("posts")`, or `.assert_full_page()`. A test that uses `channel!`, or an event with
     `broadcast`, may need a `[[test]]` of its own (`rwfw docs testing`, "Live pages");
   - events: `app.events().assert_dispatched_where::<E>(|e| ..)`, `assert_dispatched_times::<E>(n)`,
     `assert_not_dispatched::<E>()`, `assert_dispatched_undone::<E>()` for the error path, and
     `assert_listener_queued("<module>.<listener>").await`; the listeners run for real, the queued ones
     with `app.jobs().drain()` (`rwfw docs testing`, "Events");
   - a test of jobs takes `let jobs = app.jobs();` and runs them with `jobs.run_due()`, `jobs.drain()` or
     `jobs.perform(job)`, which on Postgres run each job in its transaction, as the worker does; never a
     worker of its own. A fake service goes in with
     `TestApp::builder().provide(..)` (the `rwfw-jobs` skill);
   - a test of a schedule takes `let schedule = app.schedule();` after `app.freeze()`, then
     `schedule.run_due()` and `schedule.travel_to_next(name).await`; never a sleep (the `rwfw-schedule`
     skill);
   - every request comes from `192.0.2.10` unless `.from_ip("203.0.113.7")` says otherwise, so mod-auth's
     limits count a test's sign-ins together: more than 20 posts to `/auth/login` in quick succession, or
     5 wrong passwords on one email, are refused. Sign in with `app.sign_in(..)`, which does not count;
     a test of the form itself uses `.from_ip(..)` or turns the limit off with
     `TestApp::builder().config("limits.rates.auth.login.ip.enabled", false)`;
   - a test of the cache, a rate limit or a budget looks with `app.cache()` (`assert_cached`,
     `assert_not_cached`), `app.limits()` (`assert_limited(name, key)`, `assert_not_limited`,
     `reset_all`) and `app.budgets()` (`show`, `pause`, `assert_paused`), and moves time with
     `app.travel(..)`.
3. Verify: `cargo test --workspace`. To look at the database of a failed test, run it again with
   `RWFW_TEST_KEEP_DB=1`; to get the same sample data, with the `RWFW_TEST_SEED` its output printed.
