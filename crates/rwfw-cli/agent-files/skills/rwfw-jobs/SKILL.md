---
name: rwfw-jobs
description: "Add or change background work in an RWFW app: a job (#[job]), an enqueue, retries, uniqueness, debounce or throttle, the worker's roles and deploy, or `rwfw jobs` to look at the queue. Use before writing code that should run after the request or outside the request's time."
---
<!-- rwfw:generated -->

1. Run `rwfw docs jobs` and read the whole guide; it is the version of RWFW this app uses.
2. Rules that matter here:
   - a job is a struct of its args (`Serialize + Deserialize`) with `#[job(name = "<module>.<job>", ..)]`
     on its `impl Job for T`. The name is stored in every row: never rename it; a change the old args
     cannot be read into takes a new name;
   - enqueue in the request's transaction, `state.jobs.enqueue_in(&db, job)` with the handler's
     `ScopedDb`, so a failed request leaves no job. `enqueue(job)` commits on its own;
   - a module's job that only some apps want takes `when = crate::config::<feature>_on`, a
     `fn(&AppConfig) -> bool`: with it false the worker does not run it, `enqueue_in` returns
     `QueueError::Off` and the waiting ones die at the next maintenance;
   - the job runs with the tenant and user that enqueued it. Write through `ctx.db()`: it commits with the
     job's completion. Get the app's services with `ctx.get::<T>()`, given by `RwfwApp::provide`;
   - a job may run more than once: make what it does outside `ctx.db()` idempotent, and pass
     `ctx.idempotency_key()` to providers that take one;
   - a job a poller enqueues from the state of the domain takes `unique` (or `debounce`) with an explicit
     `key` and `after_dead`, so a broken record does not loop;
   - blocking or CPU work goes in `ctx.spawn_blocking(|flag| ..)`, never a bare
     `tokio::task::spawn_blocking`;
   - a job that calls a rate-limited provider takes a permit of an outbound budget, and a job that counts
     in a rate limit calls `hit`; either way the refusal goes up with `?`, through `anyhow` and
     `.context(..)` too, and the job waits for it without spending an attempt, up to `jobs.max_waits`
     waits. Never `snooze`, sleep or retry by hand for a provider's limit (the `rwfw-limits` skill);
   - work on a timer is a schedule (the `rwfw-schedule` skill); a job that enqueues its own next run is
     only for an interval that depends on the data. Never a `tokio::spawn` loop in `build_app`;
   - work that has an order or a count is a chain or a batch, not a job that enqueues the next by hand:
     `state.jobs.chain_in(&db, Chain::new().then(a).then(b).catch(c))` when each step needs the one before
     (the next is born when the one before ends well, in the transaction of its completion; a dead step
     stops it and sends the `catch`), and `state.jobs.batch_in(&db, Batch::new("name").add_many(..).then(a)
     .catch(b).finally(c))` when all run in parallel and something follows the count. There is no data
     between steps: each writes to the app's table and the next reads it by id. Only `unique = "active"`,
     no `.scope(..)`, `debounce` or `throttle` inside a group; a fan-out across tenants is one batch per
     tenant. `rwfw jobs batches`, `batch <id>` and `cancel --batch <id>` look at them;
   - one job that does several things in order and passes values along, or that waits until a date, records each
     with `ctx.step("name", async { .. Ok(value) }).await?` and `ctx.sleep_until("name", at).await?`. Every attempt
     starts `run` from the top and skips what is recorded, so what is outside a step happens again. Write through
     `ctx.db()` in the step, with no `commit()`, and ask for `ctx.idempotency_key()` inside its `async` block. Steps
     never overlap nor nest, a name is used once per attempt, and of the dedupe rules only `unique = "active"` goes with them. What
     `on_dead` needs to undo goes in a table of the app. A date that may change is a job of its own;
   - what failed or died shows at `/admin/queues` with `jobs.panel: true`, for who has `jobs.view` (and
     `jobs.retry` for the button). It shows every tenant, with errors and args: a job whose args are secret
     takes `sensitive`. A page of the app's own uses `state.jobs.failures(..)`, `details` and `retry`, never
     SQL on `rwfw_jobs`, and checks the permission itself;
   - `main.rs` calls `rwfw_core::process::run`; the roles are `web`, `worker` and `all`;
   - a test uses `let jobs = app.jobs();` with `jobs.run_due()`, `jobs.perform(job)` and the
     `assert_enqueued*` asserts (`assert_waiting()` for a job a budget or a limit refused); a fake service
     goes in with `TestApp::builder().provide(..)`. `jobs.steps(id)` gives the recorded steps, and
     `app.travel(..)` ends a sleep.
3. Verify: `cargo test --workspace`, and `rwfw jobs status` against the dev database.
