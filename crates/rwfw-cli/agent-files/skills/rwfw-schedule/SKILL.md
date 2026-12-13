---
name: rwfw-schedule
description: "Add or change work that runs on a timer in an RWFW app: a schedule (every, cron, time zone), what happens to missed times and to a run that overlaps the last one, pausing, disabling one in an environment, `rwfw schedule` to look at them, or a test of one. Use before writing code that should run every N minutes, at a time of day or on a day of the month."
---
<!-- rwfw:generated -->

1. Run `rwfw docs schedule` and read the whole guide; it is the version of RWFW this app uses. The job a
   schedule enqueues is an ordinary job: use the `rwfw-jobs` skill for it.
2. Rules that matter here:
   - declare in the module's `src/schedule.rs`, which `Module::schedule` calls
     (`s.job(value).every(15.minutes())` or `.cron("0 3 * * *").tz("America/Sao_Paulo")`), or with
     `RwfwApp::schedule(|s| ..)` in `build_app` for what depends on the config. Never a `tokio::spawn`
     loop, and never a job that enqueues its own next run for a fixed interval;
   - the schedule's name is its job type's name, or `.name(..)`: never rename one, since a new name
     starts from scratch and the old one runs during the deploy;
   - `every` is under a day; daily and longer, or anything at a local time, is a `cron` with a time zone
     (the entry's `.tz(..)` or `schedule.timezone`). Check a cron's times with `rwfw schedule show`;
   - the job runs without a tenant or a user. With `database.runtime_role`, its type is
     `#[job(unscoped = "why")]`; work per tenant fans out from it with `Enqueue::new(..).scope(..)`,
     `unique` and `after_dead`;
   - the args are fixed at boot: what changes per run comes from the database or from
     `ctx.scheduled_for()`, which also tells a job that runs late after an outage how late it is;
   - keep `Missed::Once` and `Overlap::Skip` unless the guide's tables say otherwise; a schedule of
     seconds gets few `attempts`;
   - what must not run in staging goes in that environment's `schedule.disabled`;
   - a test takes `let schedule = app.schedule();`, `app.freeze()`, then `schedule.run_due()` and
     `schedule.travel_to_next(name).await`, with the asserts of what fired; the job itself is tested
     with `app.jobs().perform(job)`.
3. Verify: `cargo test --workspace` (the boot checks every schedule), then `rwfw schedule list` against
   the dev database.
