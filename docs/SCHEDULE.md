# Schedules

Work that runs on a timer: every 15 minutes, every hour, at 03:00 in São Paulo, on the 1st of the month. A
schedule is declared in code, next to its job. The worker enqueues the job at each time, once across every
instance, through the job queue of `docs/JOBS.md`. Nothing else is needed: no cron on the host, no Redis, no
leader to elect.

- Each time runs once, whatever the number of replicas, their clocks, or a replica that wakes up late.
- A time missed while no worker ran (a deploy, a closed desktop app) runs once when one comes back, or not, as
  the schedule says.
- A schedule's job does not pile up behind a slow or stuck run.
- `cron` follows a time zone, and its daylight saving time, from a tz database built into the binary.
- The same code runs on Postgres and on SQLite.

```rust
// crates/modules/accounts/src/schedule.rs
use rwfw_core::schedule::{Missed, Schedule, Units};

use crate::jobs::{PurgeTokens, Reconcile, Report};

pub fn declare(s: &mut Schedule) {
    s.job(Reconcile::default()).every(15.minutes());
    s.job(PurgeTokens).cron("0 3 * * *").tz("America/Sao_Paulo");
    s.job(Report::monthly())
        .name("accounts.report_monthly")
        .cron("0 6 1 * *")
        .tz("America/Sao_Paulo")
        .missed(Missed::Skip);
}
```

```rust
// crates/modules/accounts/src/lib.rs
impl Module for AccountsModule {
    fn schedule(&self, s: &mut rwfw_core::schedule::Schedule) {
        schedule::declare(s)
    }
    // ..
}
```

## Declaring

`s.job(value)` takes a value of a `#[job]` type and serializes it when the app boots: each time enqueues
those args. The value is fixed; what changes from run to run, the job reads from the database or from
`ctx.scheduled_for()`. Then one of `.every(..)` or `.cron(..)`, and, as needed, `.tz(..)`, `.name(..)`,
`.missed(..)` and `.overlap(..)`.

Where:

- **`Module::schedule`**, which `rwfw new module` writes, calling the module's `schedule.rs`.
- **`RwfwApp::schedule(|s| ..)`** in `build_app`, for what depends on the config or belongs to no module. It may
  be called more than once.

```rust
let billing: BillingConfig = config.module_config("billing")?;
let mut app = RwfwApp::new(config);
if billing.stripe_key.is_some() {
    app = app.schedule(|s| {
        s.job(ReconcileBilling).every(1.hours());
    });
}
```

`Units` gives `15.minutes()`, `10.seconds()` and `1.hours()` to integers; a `Duration` works too.

**The name.** A schedule is named after its job type (`J::NAME`, such as `accounts.purge_tokens`). A type
scheduled more than once needs `.name(..)` on every entry but one, which keeps the type's name, so adding an
entry never renames the one that is there. Names follow the rule of job names (`[a-z0-9_.:-]`, up to 100
bytes); `rwfw.` is the framework's.

**Renaming is a new schedule.** The new name starts from scratch, with nothing to make up, and the old row is
deleted 7 days later. During a rolling deploy the old binary runs the old name and the new one the new name,
so a time that falls in the middle runs twice. Give the job `unique` if a rename is coming.

**The boot checks everything,** in `build()` and `build_app()`, so any test that boots the app finds the
mistake. Each refusal names the schedule and says what to change:

- one of `every` and `cron`, not both, not neither;
- `every` in whole seconds, from 1 s to under a day;
- a `cron` that reads, has five fields (no seconds field: under a minute is `every`), and has a next time
  (`0 3 31 2 *` has none);
- a time zone from the tz database, required when the cron names an hour, a day or a month; no `.tz(..)` with
  `every`;
- a job type that is registered;
- args that serialize, fit `jobs.max_args_bytes`, and give a key of up to 200 bytes;
- `Missed::All` with `Overlap::Allow`, on a job without `unique`, debounce or throttle, and `max` from 1 to
  1000;
- with `database.runtime_role` in the config, a job declared `#[job(unscoped = "..")]` ([the scheduled
  job](#the-scheduled-job));
- no name twice, none under `rwfw.`.

## When

### `every`

`every(d)` runs at the multiples of `d` counted from 1970-01-01T00:00:00Z: `every(15.minutes())` at :00, :15,
:30 and :45 of every UTC hour, `every(1.hours())` at the turn of every UTC hour, `every(7.minutes())` at fixed
times, if odd ones. Every instance computes the same instants.

`every` goes from 1 s to under a day. Daily and longer is a `cron` with a time zone: `every(1.days())` would
run at 00:00 UTC, 21:00 in São Paulo. In the zones with a fractional offset (India, Nepal, Newfoundland, parts
of Australia), the UTC hour does not turn with the local one: `every(1.hours())` lands at :30 or :45 local.

### `cron`

The five-field Unix cron, read by `croner`: minute, hour, day of month, month, day of week.

- The day of month and the day of week combine with OR, as in Vixie cron: `0 0 1 * 1` is "every 1st and every
  Monday".
- `L`, `W`, `#`, month and day names, and `@yearly`, `@annually`, `@monthly`, `@weekly`, `@daily` and
  `@hourly` work. `@reboot` and a seconds field do not.

**The time zone:** the entry's `.tz(..)`; without it, the config's `schedule.timezone`; without it, UTC. A cron
that names an hour, a day or a month (`0 3 * * *`, `0 */6 * * *`, `0 0 * * 1`, `@daily`) needs one, and the
boot says where to put it. A cron of minutes only (`*/5 * * * *`, `15 * * * *`) runs on UTC minutes without
one, which differ from the local ones only in the fractional zones: give it the zone there.

**Daylight saving time:**

- A cron at a fixed time (minute and hour fields without `*` or a step) that falls in the hour that does not
  exist runs at the first instant after the jump: `30 2 * * *` in New York on 08/03/2026 runs at 03:00. In the
  hour that happens twice, it runs once, on the first pass: `30 1 * * *` on 01/11/2026.
- An interval cron (a `*` or a step in the minute or hour field) runs at every real instant: `*/15 * * * *`
  runs eight times in the repeated hour and keeps its 15 minutes across the jump.

Two cases to know:

- A fixed time restricted to a day, whose gap ends on the next day, does not run that day. In Nuuk on
  30/03/2024, 23:00 jumped to midnight: `30 23 30 * *` skipped March, because the end of the gap is on the
  31st.
- In a zone that jumps at midnight (Chile, Paraguay, Brazil until 2019), `0 */6 * * *` is an interval cron and
  skips its 00:00 on that day, while `0 0,6,12,18 * * *` is fixed and runs at 01:00. Write the hours out when
  the midnight run matters.

**The tz database is the one built into the binary** (`jiff`'s bundled copy of the IANA data), never the
host's: every replica of a binary computes the same instants, a container without tzdata works, and so does
Windows. The scheduler logs its version when it starts (`tzdata 2026f`). A new zone rule arrives with
`cargo update -p jiff-tzdb`, in the app or in a release of RWFW.

`rwfw schedule show <name>` lists the next 10 times in the zone and in UTC, to check a change of daylight
saving time before it happens.

## One run per time

The table `rwfw_schedules` has a row per schedule. Its column `through` is the mark: every time up to it was
handled (run, skipped or dropped on purpose). Each instance computes, with its own definition, the next time
after the mark, and sleeps until then.

A round of a schedule is one transaction: it locks the row (`FOR UPDATE SKIP LOCKED` on Postgres, the write
lock on SQLite) if the row is not paused and its mark is before the time, takes the database's time, computes
the times since the mark, enqueues the job through `enqueue_in(&tx, ..)`, and moves the mark to that time. The
job and the mark commit together or not at all. An instance that comes second finds the row locked or the mark
past its time, and does nothing. The mark is the time the round read when it locked the row, so a time that
falls due during a slow round is the next round's.

A worker registers its schedules when it starts. A new row starts at the database's time: the first run is the
next time after the boot, and nothing before it runs. A row that exists gets the binary's job, args and
policies, and its definition when it changed ([changing](#changing-pausing-disabling-and-removing)).

## Missed times

More than one time falls due when nobody handled the row on time: every worker down, a long deploy, a closed
desktop app, a stuck instance, or a round that is only late.

| `.missed(..)` | What runs | The rest |
|---|---|---|
| `Missed::Once` (default) | the latest time | counted in `missed` |
| `Missed::Skip` | the latest time, if the round handles it within 60 s of it; none otherwise | counted |
| `Missed::All { max }` | the `max` latest times, oldest first, each with its own time | counted |

- The time that just fell due is in the interval too, so in a normal round `Once` and `Skip` run the same job.
  They differ after an absence.
- With `Once`, a deploy at 03:00 runs the daily job as soon as a worker is back. The job gets its time in
  `ctx.scheduled_for()` and decides whether it still matters: a 09:00 digest that arrives at 15:00 can go out,
  or do nothing.
- `Skip` is for what is worthless late. With workers up, a round more than 60 s late also skips its time.
- `All` is for a job per time, each with its own data (the report of each hour). It needs
  `Overlap::Allow`, since the jobs of one round wait together.
- The `info` log says "missed 7 runs" when the oldest missed time is more than 60 s old; a round only a little
  late logs at `debug`. The count stops at 1000 ("1000+ runs"), and the latest time is computed without
  walking the interval.

## Overlap

`last_job_id` holds the schedule's last job. Before it runs a time, the round looks at that job:

| `.overlap(..)` | The last job waits its turn or runs | The last job failed and waits for its retry | The last job ended, died, was cancelled or pruned |
|---|---|---|---|
| `Overlap::Skip` (default) | nothing runs; the mark moves on (`overlap`, counted in `skipped`) | the retry runs now, with the new time (`advanced`) | it runs |
| `Overlap::Allow` | it runs | it runs | it runs |

- **A schedule does not stop for a retry.** The queue's backoff goes from 15 s to an hour over 10 attempts: a
  10 s schedule calling a provider that is down would go hours without running. Under `Skip`, the schedule's
  next time runs the waiting retry now instead, so the schedule keeps its pace with one job. The attempts
  count: when they run out, the job dies (with its `on_dead`), and the next time enqueues a new one. Give a
  schedule of seconds few `attempts`.
- Only a retry after a failure is brought forward. A snoozed job asked to wait, and a job given back while its
  code may still run (a blocking closure past its timeout, the reaper's rescue) would run twice at once: those
  are waited for, as a job that runs.
- With `Skip`, a paused queue (`rwfw jobs pause`), a worker that does not serve the queue, or a 2-hour job on
  an hourly schedule holds one job, not one per time. It is Kubernetes' `concurrencyPolicy: Forbid`.
- **The type's `unique` still holds,** and is another thing: it compares with any job of the key, from the
  scheduler or from a handler. The outcome (`duplicate`, `merged`, `throttled`, `held_by_dead`) is the row's
  `last_outcome`. A job a handler enqueued does not hold the schedule's overlap; a `merged` job passes to the
  schedule, with its time.

## The scheduled job

`ctx.schedule()` gives the schedule's name and `ctx.scheduled_for()` the time it came from (the nominal time,
not when it was enqueued or claimed). Both are `None` for a job enqueued by hand. `JobInfo` and
`rwfw jobs show` show them too.

```rust
#[job(name = "accounts.digest", unscoped = "sends to every account")]
impl Job for Digest {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let due = ctx.scheduled_for().unwrap_or_else(rwfw_core::clock::now);
        if rwfw_core::clock::now() - due > chrono::Duration::hours(6) {
            return Ok(()); // yesterday's digest, after an outage: not worth sending
        }
        // ..
        Ok(())
    }
}
```

**The scheduled job runs without a tenant and without a user,** as an enqueue outside a request. With row-level
security (`docs/TENANCY.md`), an empty scope sees no protected row: a cleanup job would complete every day
having deleted nothing. So with `database.runtime_role` in the config, the boot requires a scheduled type
declared `#[job(unscoped = "why")]`. The rule reads the config on every backend, so a test on SQLite finds
what Postgres would refuse.

**The work of each tenant fans out from there.** The unscoped job reads the tenants and enqueues a job per
tenant with its scope, each with `unique` and `after_dead`:

```rust
/// Every hour: the dunning of each tenant whose local day turned.
#[derive(Default, Serialize, Deserialize)]
pub struct DunningSweep;

#[job(name = "billing.dunning_sweep", unscoped = "fans out to every tenant")]
impl Job for DunningSweep {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let jobs = &ctx.state().jobs;
        for tenant in tenants_whose_day_turned(ctx.db(), ctx.scheduled_for()).await? {
            let dunning = Dunning { day: tenant.local_day };
            jobs.enqueue_in(ctx.db(), Enqueue::new(dunning).scope(Scope::new().tenant(&tenant.id)))
                .await?;
        }
        Ok(())
    }
}

#[job(name = "billing.dunning", unique = "pending", key = "{day}", after_dead = "1d")]
impl Job for Dunning { /* runs in the tenant's scope */ }
```

A time zone per tenant works the same way: an hourly schedule, and the job checks in each tenant's zone
whether its time came.

## Changing, pausing, disabling and removing

**A new definition** (another `every`, `cron`, zone, or `schedule.timezone`) takes effect when a worker of the
new binary registers it. Past times of the new definition are not made up, but one that fell due in the last
minute runs. The policies and the args are not part of the definition: changing them changes nothing else.
The log says `schedule accounts.purge_tokens changed: cron 0 3 * * * America/Sao_Paulo → cron 0 4 * * *
America/Sao_Paulo`.

During a rolling deploy the old binary and the new one each run their own times, without repeating one and
without undoing the change: an instance whose definition differs from the row's only runs what fell due in
the last minute.

**Pause:** `rwfw schedule pause <name> --reason ".."` stops the rounds of a schedule everywhere. `rwfw schedule
resume <name>` starts it again from now: the paused times are not made up. A pause lives in the database, for
an incident or an investigation.

**Disable by config:** `schedule.disabled: [names]` in an environment's config makes its processes register the
row but never run it. It is the durable way not to run in staging what belongs to production: a staging
database that is recreated runs nothing before someone pauses it.

**Remove:** delete the entry from the code. The row stays, shown by `rwfw schedule list` as "not seen by a
worker since ..", and a worker that does not declare it deletes it 7 days after a worker last saw it. A
desktop app closed for a month keeps its rows. `rwfw schedule forget <name>` deletes the row sooner, and
refuses one a worker saw in the last 2 hours. A row deleted while a worker that declares it runs comes back
at once, from now.

**The clock:** the mark never moves back. A mark more than a period (and 5 minutes) ahead of the database's
time, after a desktop clock was corrected or a failover to a server with a late clock, warns "the clock went
back" and moves back to now, since the times in between have not happened. Less than that, the instances wait
for the clock to reach it.

## Where it runs

The scheduler runs in the worker: the `worker` and `all` roles, `rwfw_core::process::run`, and the desktop's
`attach_app`. **Never in the `web` role.** `schedule.enabled: false` turns it off in a process that runs jobs
(a worker of one heavy queue, say). With no schedule declared, nothing starts.

Any number of workers may run it: they share the rows. A time is in the queue, as `available`, usually within
100 ms of it, and the queue's notice wakes a worker at once. Every round is a short transaction: a
`every(1.seconds())` on three replicas costs three reads and three lock attempts a second, one of which
writes. On SQLite, each round is a short write on the app's single connection.

On Postgres the worker's control pool grows from 2 to 3 connections when the app declares schedules
(`docs/JOBS.md`, Connections).

## Commands

They run inside the app's binary, from the rows, as `rwfw jobs` does:

| Command | What it does |
|---|---|
| `rwfw schedule list` | per schedule: its job, when it runs, the next time in its zone and in UTC, the last one (time, outcome, job and its state), the counts, the policies, the pause, the last failure, and when a worker last saw it |
| `rwfw schedule show <name>` | the whole row, the next 10 times in the zone and in UTC, and the last 5 jobs |
| `rwfw schedule run <name>` | enqueue the job now; ignores the overlap but not the type's `unique`, works on a paused schedule, and leaves the mark alone. After an outage, a `run` and the `Once` of the comeback both run |
| `rwfw schedule pause <name> [--reason ..]` | stop the rounds |
| `rwfw schedule resume <name>` | start again from now |
| `rwfw schedule forget <name>` | delete the row of a schedule no worker saw in the last 2 hours |

## Alarms, logs and health

The watcher of the queue (`docs/JOBS.md`) runs in every process with jobs, of any role, and checks the
schedules its binary declares that are neither paused nor disabled:

- **late (`error`):** the time the binary expects, from its own definition and the mark, fell due more than 5
  minutes ago. The message says why: no process runs the scheduler (only `web` processes, or
  `schedule.enabled: false`), the rounds fail (with the error), or nobody handled the row since a time;
- **stopped (`warn`):** the schedule enqueued no new job for 3 intervals, and at least an hour. It catches what
  the mark cannot show: the overlap held by a job that does not move, a dead job that holds the key, a retry
  that keeps failing. The message says the last outcome and the job that holds it.

Each repeats every 5 minutes, and only once the process has been awake for 5 minutes; a desktop back from sleep
counts as waking.

The logs have the target `rwfw::schedule` and the field `schedule.name`; a round's events also carry
`schedule.at`, `schedule.outcome`, `schedule.late_ms` and `schedule.missed`. A run logs at `debug`; missed
times, the first skip of a run of skips and its end, a new definition, a pause and a run by hand at `info`; a
failing round (the first of a run, then every 5 minutes) and the clock going back at `warn`. A failing round
rolls back and is tried again after 1, 2, 4… up to 60 s.

`/health` says `"scheduler": "running" | "failing" | "off"` inside `"jobs"`.

## Testing

The scheduler never runs by itself in a test: the test moves the clock and runs the due times with
`app.schedule()`, by the same code as the worker's loop.

```rust
#[rwfw_macros::test]
async fn reconcile_runs_every_fifteen_minutes(app: TestApp) {
    app.freeze();
    let schedule = app.schedule();
    schedule.run_due().await.assert_nothing_fired();       // registers: counts from now
    schedule.travel_to_next("accounts.reconcile").await;   // the clock to its next time
    schedule.run_due().await.assert_fired("accounts.reconcile");
    app.jobs().drain().await.assert_all_completed();
}

#[rwfw_macros::test]
async fn purge_runs_at_three_in_sao_paulo(app: TestApp) {
    app.travel_to(Utc.with_ymd_and_hms(2026, 12, 12, 12, 0, 0).unwrap());
    let next = app.schedule().upcoming("accounts.purge_tokens", 1);
    assert_eq!(next[0], Utc.with_ymd_and_hms(2026, 12, 13, 6, 0, 0).unwrap()); // 03:00 in São Paulo
}
```

`run_due()`, `travel_to_next(name)`, `fire(name)`, `upcoming(name, n)` and the asserts of what fired:
`docs/TESTING.md`. Test the job itself with `app.jobs().perform(job)`, without the scheduler.

## Configuration

```yaml
schedule:
  timezone: America/Sao_Paulo   # the zone of the crons without .tz(..); none by default
  enabled: true                 # false: this process's worker does not run the scheduler
  disabled: []                  # names this environment registers but never runs
```

The section is optional; one that does not read is an error naming the key. `disabled` takes a list or a
comma-separated string, for `RWFW__SCHEDULE__DISABLED`.

## What not to do

- **A loop in `tokio::spawn` in `build_app`.** It runs on every replica, in the `web` role and in every test,
  and stops with nobody told. Declare a schedule.
- **A job that enqueues its own next run, for a fixed interval.** It breaks when the job dies and comes back
  only at the next boot. Keep it for intervals that depend on the data, such as the next send of a report whose
  time a user picked.
- **`every(1.days())`, or a cron with an hour and no zone.** The boot refuses both: give the zone.
- **Work for a tenant in the scheduled job itself.** It runs without one: fan out.
