# Jobs

Work that runs after the request: a receipt to send, an export to build, a sync with another system. A job
is a row in the app's own database, enqueued in the same transaction as the data it is about, and run by a
worker in the app's process (or in a process of its own). There is no Redis and no second service.

- A rollback leaves no job. A commit leaves a job that a worker runs at least once.
- The worker runs the job with the tenant and the user that enqueued it.
- Retries, timeouts, uniqueness, debounce, throttle, expiry and retention come with it.
- The same code runs on Postgres and on SQLite (desktop apps).

```rust
use rwfw_core::jobs::{job, Job, JobContext, JobError};
use rwfw_core::sql::sql;
use serde::{Deserialize, Serialize};

/// Send the receipt of a paid invoice.
#[derive(Serialize, Deserialize)]
pub struct SendReceipt {
    pub invoice_id: i64,
}

#[job(name = "billing.send_receipt", queue = "mail", unique = "active", key = "{invoice_id}")]
impl Job for SendReceipt {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let id = self.invoice_id;
        let mailer = ctx.get::<Mailer>()?;                    // a service the app provides
        mailer.send_receipt(id, ctx.idempotency_key()).await?;  // any error: retry with backoff
        sql!("UPDATE invoices SET receipt_sent_at = now() WHERE id = {id}")
            .execute(ctx.db())
            .await?;                                         // commits with the job's completion
        Ok(())
    }
}
```

```rust
// In a handler: the job goes in with the request's transaction.
async fn pay(State(state): State<AppState>, db: ScopedDb, Path(id): Path<i64>) -> Result<Redirect, AppError> {
    sql!("UPDATE invoices SET paid_at = now() WHERE id = {id}").execute(&db).await?;
    state.jobs.enqueue_in(&db, SendReceipt { invoice_id: id }).await?;
    Ok(Redirect::to(&route!("/billing/invoices/{id}", id = id)))
}
```

## Declaring a job

`#[job(..)]` goes on an `impl Job for T` block. `T` is the job's arguments: `Serialize + Deserialize`, stored
as JSON in the row. The macro writes the trait's `NAME`, `options()` and, with `key`, `key()`, checks every
key at compile time, and registers the type so the worker of the binary runs it.

| Key | Default | What it is |
|---|---|---|
| `name` | required | the stable name stored in each row: `[a-z0-9_.:-]`, 1 to 100 bytes, `<module>.<job>` by convention. Moving the type does not change it. `rwfw.` belongs to the framework, and `mail:` to the Mailables ([MAIL.md](MAIL.md)) |
| `queue` | `"default"` | `[a-z0-9_.-]`, 1 to 64 bytes |
| `priority` | `0` | an `i16`; **higher runs first**, within the queue |
| `attempts` | `10` | runs in all, at least 1. There is no "forever" |
| `backoff` / `backoff_max` | `"15s"` / `"1h"` | exponential, with jitter |
| `timeout` | `"5m"` | for each attempt, up to `24h` |
| `unique` | none | `"pending"` or `"active"` ([dedupe](#dedupe)) |
| `debounce` / `max_wait` | none / 10 × `debounce` | needs a `key` |
| `throttle` (+ `throttle_drop`) | none | needs a `key` |
| `after_dead` | none | with `unique` or `debounce`: after a dead job, hold its key this long |
| `key` | the whole args | a format string over the fields, `"{account_id}:{kind}"`, up to 200 bytes. Or write `fn key(&self)` |
| `expire_after` | none | a job still waiting `expire_after` past its `run_at` dies with `expired` |
| `sensitive` | `false` | the args never show in logs nor in `rwfw jobs`, and leave the row when the job ends |
| `unscoped` | none | `unscoped = "billing: the accounts to charge"`: the job runs with `Scope::unscoped(reason)` |
| `max_snoozes` | `100` | snoozes before a snooze counts as a failure |
| `when` | none | the path to a `fn(&AppConfig) -> bool`: the type exists in an app only when it returns `true` ([On by the config](#on-by-the-config-when)) |

Durations are `"500ms"`, `"15s"`, `"5m"`, `"1h"` or `"7d"`. One dedupe rule per type, and an enqueue may
change the key, never the rule.

**Evolving the args.** A new field takes `#[serde(default)]`; a renamed one, `#[serde(alias = "old")]`. An
unknown field is ignored, so an old worker reads new args. A change neither can read takes a new name
(`billing.send_receipt.v2`) over two deploys: the first ships the new type and enqueues it, the second drops
the old one once its queue is empty (`rwfw jobs list --name billing.send_receipt`).

With `unique`, give an explicit `key`: without one the key is the hash of the args, and a new field with
`#[serde(default)]` changes the hash, so a duplicate gets in during the deploy.

**The trait by hand.** `rwfw_core::jobs::register!(SendReceipt)` registers a type whose `impl Job` is
written without the macro. Its `HAS_ON_DEAD` is `true` unless it says otherwise, so a dead job of it enqueues
the hook even with the default `on_dead`. Its `WHEN` is `None`, always on, unless it sets
`const WHEN: Option<fn(&AppConfig) -> bool> = Some(path::to::fn);`.

### On by the config: `when`

A module's job that only some apps want names a function of the config (0.1.0-alpha.24). mod-auth's
`auth.link_request` exists only in an app that turns on the password reset, the sign-in link, the confirmation
of the email or its change:

```rust
use rwfw_core::config::AppConfig;

/// `billing.reminders: true` turns the reminders on.
pub fn reminders_on(config: &AppConfig) -> bool {
    config.module_config::<bool>("billing.reminders").unwrap_or(false)
}

#[job(name = "billing.remind", queue = "mail", when = crate::config::reminders_on)]
impl Job for Remind { .. }
```

`when` takes a path, not a closure. The boot calls the function with the app's config, and the answer belongs
to that app: two `TestApp`s with different configs in one test process each see their own. When it returns
`false`, the app does not have the type:

- its worker does not run it, and an app whose every job type (Mailables included) is off starts no worker;
- `enqueue_in`, `enqueue` and `enqueue_many_in` refuse it with `QueueError::Off { name }`, before any SQL,
  so the caller's transaction is still good. Keep the code that enqueues it
  behind the same switch; the error catches the code that is not;
- a schedule that names it stays registered and never fires: `rwfw schedule list` says `off`, and the
  scheduler's start line counts it ([SCHEDULE.md](SCHEDULE.md));
- `rwfw_tauri::desktop::attach` does not count it;
- the boot still checks its name against every other job and Mailable, on or off: a change of config never
  changes what the boot refuses.

**What was already in the queue.** A job of the type that waits (`available` or `scheduled`) when the app
boots with the type off dies at the next round of the worker's maintenance: `dead` with the reason `off`,
without `on_dead`, and without its args when it is `sensitive`. It does not wait `jobs.unknown_dead_hours`,
since the name is known. A running job finishes. The maintenance runs in the worker, so in an app with no
type on, the rows wait until `rwfw jobs cancel --name <name>` or a version that turns the type on.

The boot calls a module's `check` before any `when` ([MODULES.md](MODULES.md)), so the function may trust a
section the `check` validated. `rwfw jobs` and `rwfw schedule` call it without the `check`: return `false`,
never panic, on a section that does not read.

## Enqueueing

`state.jobs` (and `ctx.state().jobs` in a job) is the app's `Jobs`:

| Call | What it does |
|---|---|
| `enqueue_in(&conn, job)` | in `conn`'s transaction: a `ScopedDb`, a `ScopedTransaction`, a sea-orm transaction or connection |
| `enqueue(job)` | in a transaction of its own, on the app's pool |
| `enqueue_many_in(&conn, jobs)` | many of one type, one notice per queue, keys in order |
| `status_in(&conn, id)` / `cancel_in(&conn, id)` | what a job is, and cancel it; a caller sees only its own tenant's jobs |
| `stats()`, `pause(queue, reason)`, `resume(queue)` | the queues |

`Enqueue::new(job)` sets what one call changes: `.delay(Duration)`, `.run_at(time)`, `.priority(n)`,
`.queue("q")`, `.key("..")`, `.attempts(n)`, `.timeout(d)`, `.expire_after(d)` and `.scope(Scope)`. A plain job is
`impl Into<Enqueue<J>>`.

**Use `enqueue_in` with the request's `ScopedDb`.** The job then commits with the data: a handler that fails
leaves neither. `enqueue` commits on its own, before the request does, so a job may run against data that
then rolls back. On SQLite the request's connection commits each command, so the job stays, as the data
does.

**The scope.** The job keeps the tenant, the user and the values of the connection that enqueued it, and runs
with them: `ctx.db()` is a `ScopedDb` of that tenant, and the policies of `docs/TENANCY.md` hold in the job
as in the request. `.scope(..)` gives another. An unscoped connection does not pass its scope on: the enqueue
needs `.scope(..)` or a job declared `unscoped`. A raw transaction that acts as a tenant cannot enqueue a job
without one ("this transaction has tenant 7, and job .. would run without one").

The result is `Enqueued`: `New(id)`, `Duplicate(id)`, `Merged(id)`, `Throttled { until }` or
`HeldByDead { dead, until }`.

## Dedupe

The key is `(name, tenant, key)`: the tenant always takes part. A second enqueue of a key, by the state of
the first job:

| Rule | first waits | first runs | first ended | first is dead |
|---|---|---|---|---|
| none | `New` | `New` | `New` | `New` |
| `unique = "pending"` | `Duplicate` | `New` | `New` | `New`, or `HeldByDead` within `after_dead` |
| `unique = "active"` | `Duplicate` | `Duplicate` | `New` | `New` or `HeldByDead` |
| `debounce = d` | `Merged`: new args, `run_at = min(now + d, first + max_wait)` | `New`, at `now + d` | `New` | `New` or `HeldByDead` |
| `throttle = p` | `Merged`: new args, same slot | `New` at the next slot | the same | the same |
| `throttle = p, throttle_drop` | `Throttled { until }` within the window; past it, `Duplicate` | `Throttled` if one was accepted less than `p` ago | the same | the same |

- **`"pending"`**: at most one waiting; one may run meanwhile, so a change that arrives during a run is not
  lost. **`"active"`**: never two at once, and none waits while one runs; a change during a run is dropped.
- **Debounce** runs `d` after the last call of a burst, and at most `max_wait` after the first. A call during
  the run makes a new job, so the last change always runs. During a backoff or a snooze a call swaps the args
  and keeps the time.
- **Throttle** spaces the `run_at`s, not the runs: a retry with a shorter backoff, the stager's delay and a
  full queue do not keep to the period. The default merges: a call within the window updates the pending
  job of the next slot, and the last change runs. `throttle_drop` lets one call per window in and refuses the
  rest without a lock, which is cheaper on a hot key.
- **`after_dead = "1h"`.** For an hour after a job of the key died, the enqueue returns `HeldByDead`. A
  permanent fault becomes one cycle per window (the attempts, the dead job, an `error`, the wait) instead of a
  loop. **Give it to every job a poller enqueues from the state of the domain**: a poller that enqueues
  "sync account 7" every minute would otherwise retry a broken account forever.
- A job that goes back to waiting (a retry, a release, a rescue) while a newer job of its key waits becomes
  `cancelled`, "superseded by job N": the newer one has the newer args.

## Running

`run` returns `Ok(())` or a `JobError`:

| Result | What happens |
|---|---|
| `Ok(())` | `completed`, in the same transaction as what the job wrote through `ctx.db()` |
| `Err(any error)` (`?`) | a retry after the backoff, or `dead(exhausted)` on the last attempt |
| `JobError::retry_in(d, e)` | a retry after `d` |
| `JobError::fatal(e)` | `dead(fatal)` now |
| `JobError::snooze(d)` | runs again after `d`, without spending an attempt (up to `max_snoozes`) |
| a refusal of a budget or a rate limit (`?`) | runs again when the refusal says, without spending an attempt ([below](#waiting-for-a-budget-or-a-rate-limit)) |
| `JobError::wait_until(t)` | the same, at `t` |
| `JobError::cancel(reason)` | `cancelled` |
| a panic | an error, retried |
| past `timeout` | an error, retried; the future is dropped |

**`ctx.db()`** is a `ScopedDb` with the job's scope. What the job writes through it commits with the job's
completion, so a job that fails leaves nothing behind, but for the [steps](#steps) it recorded. A call to another system is not part of that
transaction: it may happen twice. Pass `ctx.idempotency_key()` (`{name}:{id}`, the same in every attempt)
to a provider that takes one. A job that does several things in order records each with `ctx.step(..)`
([Steps](#steps)).

**`ctx`** also has `state()`, `get::<T>()`, `id()`, `name()`, `queue()`, `attempt()`, `max_attempts()`,
`is_last_attempt()`, `enqueued_at()`, `scope()`, `cancelled()`, `is_cancelled()` and `cancel_reason()`.

**The trace.** The lines of the log of an attempt are inside `job{trace=…}`, with the number of the request that
enqueued the job ([TRACING.md](TRACING.md)).

**`on_dead`.** A job that dies (attempts done, `fatal`, expired, lost too often) enqueues a hook,
`rwfw.dead_hook`, in its queue; the hook runs the type's `on_dead(self, ctx, failure)` with the dead job's
scope. `failure.reason()`, `error()` and `attempt()` say why. A hook that fails retries; one that dies only
logs. A sensitive job's args leave the dead row after its hook ran.

**Services.** `RwfwApp::provide(value)` gives the app a service, by exact type; a job gets it with
`ctx.get::<T>()` and a handler with `state.get::<T>()`. A missing service is an error the job retries.
Provide a trait object (`provide::<Arc<dyn MailBackend>>(..)`) so a test can swap it.

**Timeouts and blocking code.** The timeout drops the job's future, which stops it at its next `.await`. CPU
work or a blocking library goes in `ctx.spawn_blocking(|flag| ..)`: it holds the job's slot and lease while
it runs, and the closure checks `flag.is_cancelled()` to stop. A plain `tokio::task::spawn_blocking` holds
neither, so the worker may take another job, and the lease may lapse under it.

**Cancelling.** `cancel_in(&conn, id)` cancels a waiting job in `conn`'s transaction, and asks a running one
to stop: its `ctx.cancelled()` resolves at the next heartbeat, and any result but `Ok` then becomes
`cancelled`. On SQLite the request goes in the caller's transaction, and rolls back with it.

### Waiting for a budget or a rate limit

A job that calls a provider through an outbound budget, or counts in a rate limit, lets the refusal go up
with `?` ([LIMITS.md](LIMITS.md)):

```rust
use rwfw_core::budget::Outcome;

#[job(name = "billing.charge")]
impl Job for Charge {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let http = ctx.get::<reqwest::Client>()?;
        let permit = ctx.state().budgets.get("asaas").acquire().await?;   // refused: the job waits
        let answer = http.post(CHARGES_URL).json(&self).send().await;
        let outcome = match &answer {
            Ok(response) => Outcome::from_parts(response.status(), response.headers()),
            Err(_) => Outcome::Failed,
        };
        permit.finish(outcome).await;                                     // before any `?` on the answer
        answer?.error_for_status()?;
        Ok(())
    }
}
```

The worker looks for a budget's `Refused` or a rate limit's `Limited` in the error's chain, so the refusal
is found through a function that returns `anyhow::Result` and through `.context(..)`. By what refused:

| Refusal | What the job does |
|---|---|
| a budget's pause, circuit, rate, concurrency or spend limit; a `Limited` with a `retry_after` | goes back to the queue at the time the refusal gives, without spending an attempt and without counting in `max_snoozes` |
| the database fails, for a budget or for a limit with `Fail::Closed` | an error: an attempt and the backoff |
| a call that never passes (a weight above the burst, a cost above the spend limit) | `dead(fatal)`, with the reason |

- A wait is not a failure, so its time is never stretched by the backoff. Jobs refused by a budget's
  rate come back spread over the rate, not all at once.
- `JobError::wait_until(t)` does the same by hand, for a limit the app keeps itself.
- `last_error` says why the job waits: ``waiting for budget `asaas` until 2026-12-14T10:00:01Z (rate)``.
- Each wait adds one to the job's `waits` column. A job that already waited `jobs.max_waits` times
  (10,000) dies at the next refusal, `dead(exhausted)` with ``waited 10000 times for budget `asaas`
  (jobs.max_waits)``: a wait that never passes neither loops for ever nor goes without an alarm.
- `throttle` is not this: it spaces the `run_at`s of one job type. A budget or a rate limit counts the
  calls themselves, from jobs and requests alike, across every instance.
- The column comes with the core migration `202612140001_create_rwfw_cache_and_limits`. A binary that runs
  before it fails only when a job waits: the error says the `rwfw_jobs` table is older than this rwfw and
  to run `migrate`, and the job retries as after an error.

## Chains

A chain is a few jobs one after the other: the next is born when the one before ends well. Provisioning is the
usual case, where each step needs the one before.

```rust
use rwfw_core::jobs::{Batch, Chain, Enqueue};

// One after the other: the next is born when the one before ends well.
state.jobs.chain_in(&db, Chain::new()
    .then(ProvisionDomain { account })
    .then(Enqueue::new(CreateMailboxes { account }).queue("provision"))
    .then(SendWelcome { account })
    .catch(ProvisionFailed { account })).await?;
```

**How it works.** The first step is a job as any other. It keeps the rest of the chain in a column of its row
(`rwfw_jobs.chain`), and when it completes, the framework enqueues the next step in the transaction of the
completion: both happen, or neither, so a retry of the step never duplicates the next one. There is no new job
state. A step that writes through `ctx.db()` commits that with its completion and with the next step's birth.

**The API.**
- `Chain::new()`, then `.then(job)` for each step, a `Job` or an `Enqueue<J>` with its queue, priority, attempts,
  timeout, `expire_after`, `delay` and the rest. From 1 to 100 steps.
- `.catch(job)`, optional, and `.scope(scope)`, for the whole chain.
- `state.jobs.chain_in(&conn, chain)` returns the `Enqueued` of the first step.
- `ctx.chain()` returns `Option<ChainInfo { id, step, remaining }>`, for the log.

Every step and the `catch` are checked and decided when the chain is made: the name must be registered, the queue
known, the sizes inside `jobs.max_args_bytes`. The chain itself, which rides in the row, is under that limit too:
past it, `QueueError::ChainTooLarge` says to keep the data in a table and pass its id. **There is no data between
steps.** Each step writes to the app's table and the next reads it by id.

**What does not apply inside a chain** (nor in a batch). One error, `QueueError::NotInGroup { job, option }`:
- `.scope(..)` on a step, because the scope is the chain's; a job type declared `unscoped` changes only itself;
- `debounce` and `throttle` on any job of the group, the `catch` included;
- `unique = "pending"` on the first step: a retry would `supersede` it. Only `unique = "active"` holds;
- `key` and `run_at` on the steps after the first, and `key` on a callback, which would mean nothing later.

A `Duplicate` or `HeldByDead` on the first step leaves no chain. The next steps and the `catch` are enqueued
with no key, so the type's `unique` rule, `"pending"` included, does not apply to them.

Other refusals when the chain is made: `QueueError::ChainSteps` for no step or more than 100, and
`QueueError::TooFar` for a `delay` or an `expire_after` of more than 100 years on any job of a chain or a batch.

**Failure, cancellation and retry.**
- A step that dies, for any `dead_reason` (expired, `off` and `unknown_kind` too), stops the chain. The `catch`
  is enqueued in the transaction of the death, and the type's `on_dead` runs as always. The `catch` goes out once
  per chain, even after a retry and a second death.
- A cancelled step stops the chain **without** the `catch`. So does a `supersede`, a step that answers `Ok` after
  a cancel was asked of it, and a step of a cancelled batch.
- `rwfw jobs retry` of a dead step keeps the chain: if the step ends well, the chain goes on from there. A
  chain that has a `sensitive` step does not survive its row's death (see below), so the retried step runs by
  itself, and the CLI cannot tell it from a job that never had a chain.
- A step that completes but cannot get the lock of its batch's row in 5 s (or meets a deadlock) goes back with its
  attempt given back, up to `jobs.max_releases`, and runs again: its `ctx.db()` work was undone with it.

**`sensitive`.** The args of a sensitive step ride in the chain until the step is born. A job that is sensitive
(a mail's is, by default) clears its args when it ends, and the chain goes where its args go: when a step, or
the `catch`, that still waits is sensitive, the column is cleared with the row that dies or completes.
`rwfw jobs show` prints only the names of the steps, never their args.

**The scope.** The chain takes the scope of the connection that makes it, or the one of `.scope(..)`, and every
step and the `catch` run with it, as in [Enqueueing](#enqueueing).

**The CLI.** `rwfw jobs show <id>` has a `chain` line: the chain's id, the step, the names of the steps to come
and of the `catch`.

**In tests,** `drain()` runs a whole chain when the steps have no `delay`. A step with a `delay` waits for its
time: `app.travel(..)` first. `drain()` stops at 1000 attempts, so a very long chain of loops fails there.

## Batches

A batch is many jobs at once, with a count and callbacks: an import of rows, a mail to each of a list.

```rust
// In parallel, with a count and callbacks.
let batch = state.jobs.batch_in(&db, Batch::new("import")
    .add_many(rows.iter().map(|row| ImportRow { import, row: row.id }))
    .then(ImportDone { import })        // every member that went in completed
    .catch(ImportHadErrors { import })  // the first one died for good
    .finally(ImportClosed { import })).await?;  // every one ended, however
```

**How it works.** A batch is a row of `rwfw_job_batches` with counters (`total`, `pending`, `completed`,
`failed`, `cancelled`), and its members are jobs that know their `batch_id`. Each member that ends counts
once, in the transaction of its own transition, and the same transaction enqueues the callback the count
calls for. The callbacks are jobs of the app; they go in once.

**The API.**
- `Batch::new(name)` (1 to 100 of `a-z`, `0-9`, `_`, `.`, `:` and `-`; else `QueueError::BatchName`) with
  `.add(job)`, `.add_many(iter)` and `.add_chain(chain)`, which counts the chain as one member. The chain takes
  the batch's scope and has no `.scope(..)` of its own.
- `.then(job)`, `.catch(job)` and `.finally(job)`, all optional, and `.scope(scope)`.
- `state.jobs.batch_in(&conn, batch)` returns `BatchEnqueued { id, added, duplicates }`. The batch's row and
  its members go in one transaction; the inserts go 1000 at a time. A member that a `unique = "active"` job
  already holds is not added and is not counted (`duplicates`).
- `state.jobs.cancel_batch_in(&conn, id)` returns whether the caller's scope has such a batch.
- `ctx.batch_id()` is the id of the batch a member still owes a count to, for the log.

**The callbacks.**
- `catch` goes out when `failed` goes from 0 to 1.
- `then` goes out when every member has ended and all of them completed, and the batch was not cancelled.
- `finally` goes out when every member has ended, whatever happened.

There is **no order between `catch` and `finally`** when the last death calls for both. A member that answers
`JobError::cancel(..)` counts as `cancelled`, not as a failure: the `then` does not run. A batch with no member
(empty, or every member a duplicate) runs `then` and `finally` at once, in the transaction of `batch_in`.

**A chain inside a batch.** `.add_chain(chain)` counts as one member. A step that hands over to the next does
not touch the count; the last step, or the one that stops the chain, counts. A batch cancelled before a step
completes stops the chain, which counts as `cancelled`. A batch inside a chain is not supported: the `then` of
the batch goes on with the work.

**What does not apply inside a batch.** The same as in a chain ([above](#chains)): `.scope(..)` on a member,
`debounce` and `throttle` anywhere, `unique = "pending"` on a member, `key` on a callback. The callbacks have no
key, so the type's `unique` rule does not apply to them.

**Failure, cancellation and retry.**
- A member that dies counts as `failed`, once. The other members keep running: `cancel_batch_in` is what
  stops them.
- `cancel_batch_in(&conn, id)` writes `cancelled_at`, asks the running members to stop, and cancels the waiting
  ones and counts them. `then` does not run; `finally` runs when the last member ends. A caller sees only its
  tenant's batches. On Postgres the cancel runs on the framework's connection, as `cancel_in` does, not in the
  caller's transaction: a rollback of the caller does not undo it, and the batch must be committed already.
- `rwfw jobs retry` of a member runs it by itself when the batch counted it already, and also when it ended
  without a count yet (cancelled while waiting, before the maintenance saw it): the retry counts it first. The
  batch's counters do not change after that, and the CLI says so. A finished batch is not reopened.

**`sensitive` and the scope.** The members, the callbacks and the batch row take the batch's scope (the
connection's, or `.scope(..)`). A sensitive member clears its args as always. The
callbacks wait in the batch row: the `catch` and the `then` leave it at the first death, the `then` at a cancel,
and the rest when the batch finishes. Together they fit in `jobs.max_args_bytes` (`QueueError::BatchTooLarge`).
`rwfw jobs batch` prints names only.

**A fan-out across tenants** is one batch per tenant, since a batch has one scope:

```rust
for tenant in tenants {
    let scope = Scope::new().tenant(&tenant);
    let tx = scope.begin(&state.db).await?;
    state.jobs.batch_in(&tx, Batch::new("month-close")
        .add_many(accounts_of(&tx).await?.into_iter().map(|account| CloseAccount { account }))
        .finally(MonthClosed { tenant: tenant.clone() })).await?;
    tx.commit().await?;
}
```

**SQLite.** A batch holds the one connection while its members go in, so a big batch stalls the app's writes for
that time: a few thousand members at most, and more in several batches. A `batch_in` made from inside a
running job commits by itself there, so a retry of that job makes the batch twice.

**Retention.** The maintenance deletes a finished batch's row after `jobs.batch_days` (7; with 0, on the next
round), 1000 at a time. The members follow the retention of jobs ([Operating](#operating)). A member never
counted is not purged. A worker older than alpha.30 that completes a chain's step stops that chain: the
maintenance counts the step as `failed` and logs it, and closes a batch whose members it finds gone.

**The CLI.**

| Command | What it does |
|---|---|
| `rwfw jobs batches [--open] [--name n]` | ID, NAME, TOTAL, PENDING, FAILED, CANCELLED, CREATED and FINISHED; the newest first |
| `rwfw jobs batch <id>` | the counters and times, the callbacks (names only) and the first 20 members that did not complete, with their `dead_reason` |
| `rwfw jobs cancel --batch <id>` | `cancel_batch_in`: says how many waiting members were cancelled and how many running ones were asked to stop; no `--yes`, as `cancel` has none |
| `rwfw jobs show <id>` | has a `batch` line: the batch's id and name, and whether the row was already counted |

**In tests,** `app.jobs().batch(id)` returns the counters, `assert_batch_finished(id)` and
`assert_batch_open(id)` check it, and `drain()` stops at 1000 attempts, so for more members check the rows
([TESTING.md](TESTING.md#jobs)). A step of a chain with a `delay` needs `app.travel(..)`.

The dogfood's `/demo/batch` (`crates/modules/demo/src/batch.rs`) runs a chain of three steps and a batch of 50
jobs with `then`, `catch` and `finally`, and shows the counters live on the page, as
[Progress on a live page](#progress-on-a-live-page) does.

## Steps

A long job that does several things in order may record each one. If the server stops or something fails, the next
attempt goes on from the first step that is not recorded. The same job may also wait until a date, for weeks if it has
to, without a slot, a connection or an attempt.

```rust
#[derive(Serialize, Deserialize)]
pub struct StartTrial { pub account: i64, pub ends_at: DateTime<Utc> }

#[job(name = "accounts.start_trial", queue = "provision")]
impl Job for StartTrial {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let site: String = ctx.step("provision", async {
            let site = ctx.get::<Hosting>()?.create(self.account, &ctx.idempotency_key()).await?;
            keep_site(ctx.db(), self.account, &site).await?;    // on_dead reads it from there
            Ok(site)
        }).await?;

        ctx.step("welcome", async {
            ctx.state().jobs.enqueue_in(ctx.db(), SendWelcome { account: self.account, site }).await?;
            Ok(())
        }).await?;

        ctx.sleep_until("trial-end", self.ends_at).await?;      // the slot is free until then

        ctx.step("close", async { close_trial(ctx.db(), self.account).await }).await
    }
}
```

**Every attempt starts `run` from the top.** A step that is recorded does not run again: `step` returns the value it
gave. What is outside a step runs in every attempt, the ones after a sleep included, so keep there only what may be
repeated. A job without steps works as it always did.

Three jobs that need nothing from each other's code make a [chain](#chains); many at once, a [batch](#batches). Steps are
for one piece of work that has to pass values along, or to wait.

### What a step guarantees

- **On Postgres what the step writes through `ctx.db()` commits with its record.** Both stay, or neither does. A job
  enqueued in a step goes in once. What the job wrote before a step commits when that step runs; before a step that is
  only skipped, it stays open. That commit also lets go of a `SELECT .. FOR UPDATE` or an advisory lock taken before
  the step: take it inside the step it protects.
- **On SQLite each statement commits by itself.** What the step wrote stays even when the step fails, and the same writes
  may come again in the next attempt.
- **A call to another system may go out twice**: when the server stops, the timeout ends or the step fails between the
  call and the record. Pass `ctx.idempotency_key()` to a provider that takes one. Inside a step it is
  `{name}:{id}:{step}`: ask for it in the step's `async` block. Asked for before the step, it is the key of the whole job,
  and two calls would look like one.
- **An `Err` of the step leaves nothing of it** (on Postgres) and comes back as it is: with `?` the attempt fails, and
  code that handles it may go on to the next step, or try the same one again. The error may also be a request to stop or
  a record that did not go through, so what makes up for a failed step (a refund) is a step too: it does not begin when
  the attempt already ended.
- **`attempts` counts by step.** A recorded step makes the attempt that runs the first one again, and the counts of
  crashes, releases, snoozes and waits start from zero. When the answer to a record is lost (the connection falls, the
  timeout ends on the way), the last attempt is worth one more. **`timeout` is of the whole attempt.**
- **With `attempts = 1` there is no other attempt**, a recorded step or a lost answer included: the first failure or
  crash ends the job. `rwfw jobs retry` runs it again from the first step that is not recorded.
- **Asked to stop, no step begins.** A cancelled job ends there. A server that shuts down gives the job back without
  spending an attempt. The record of each step also looks for a cancel.

The value of a step goes in the row as JSON, so it is `Serialize + DeserializeOwned`. Keep it small: an id, and the data
in a table of the app. The name is `[a-z0-9_.:-]`, 1 to 100 bytes, and shows in the log and the panel. In a short loop
the item goes in the name: `ctx.step(format!("mail:{id}"), ..)`.

### Sleeping

`ctx.sleep_until(name, at)` ends the attempt, and the job runs again at `at`, on any worker.

- **The first time given stays.** `clock::now() + 3 days` does not move when `run` starts again. A time in the past does
  not wait, and a time when no worker was up is served by the next one.
- **The date does not change afterwards.** When it may (a deadline somebody may move), let the last step enqueue a job of its own
  for that date, and cancel and enqueue that one.
- **A sleep is not a failure.** It spends no attempt, clears the last error, and the job is not in the list of the ones
  that fail.
- **`expire_after` holds until the first record**, and no longer after it, also for a retry.
- **With `unique = "active"` the job keeps its key** while it sleeps: the same job enqueued again is a `Duplicate`.
- A schedule does not touch a job with a recorded step: the times that come meanwhile are skipped, as while it runs.

### What ends the job

A sleep, a request to stop and a mistake below end the attempt whatever `run` returns. Code that ignores the error of a
`sleep_until` still sleeps, and no step after it begins.

A step dropped halfway (a `tokio::time::timeout` or a `select!` around it) is a failure of the attempt: on Postgres what
it wrote is taken back, and the job tries again.

These mistakes kill the job at once, with the reason:

- a name out of the rule, or the same name twice in one attempt;
- a step or a sleep inside another, or two at the same time;
- `ctx.db().commit()` or `rollback()` inside a step;
- on Postgres, a `ctx.db().begin()` still open around a step or a sleep. On SQLite it holds the only connection, so the
  whole app waits some seconds, and then the attempt fails;
- a value that does not read back from its JSON as the same type, or that the database does not keep: `jsonb` takes no
  `\0` in a text;
- `unique = "pending"`, `debounce` or `throttle` on a job with steps: a newer job would change its args or cancel it
  halfway;
- steps over `jobs.max_args_bytes` (64 KiB) in all, names and times included. That is a few hundred steps: a long list
  is a batch. It depends on the data, so a test may not see it.

### When it dies

`on_dead` undoes what has to be undone, as in any job. It does not see the steps and takes none, so a step writes in a
table of the app what the undoing needs. A cancelled job has no `on_dead`.

`rwfw jobs retry` and the button of the panel go on after the recorded steps, also when `on_dead` already undid them. A
job that undoes checks it at the top of `run`, and stops with `JobError::cancel`.

### Changing the code while jobs wait

A job that sleeps for a month crosses versions of the app.

- The name of a step counts, not its order. A new step runs; one that left the code is ignored; one with another name runs
  again.
- A value the new code does not read is an error as any other, retried. The step does not run again for it, and the error
  names the step without the value.
- A new field of the job takes `#[serde(default)]` ([Declaring a job](#declaring-a-job)).
- A job that already existed and gains steps takes a new name, and the old type stays in the code until its last one ends.
  A type that leaves the code, or whose `when` turns false, kills the ones that wait.
- Enqueue the first job with steps once every worker runs the new version.

### Seeing them

`rwfw jobs show <id>` has a `steps` line and the page of a job in the panel a list: the names, when each step was recorded and,
of a sleep, the time it waits for. The values never show. They are in the column `rwfw_jobs.steps` until the retention takes the row,
and leave a `sensitive` job with its args.

In tests, `app.jobs().steps(id)` gives the names ([TESTING.md](TESTING.md#jobs)). The third button of `/demo/batch`
(`crates/modules/demo/src/batch.rs`) runs a job of three steps with a sleep.

## Roles, the process and the shutdown

`main.rs` hands the process to `rwfw_core::process::run`:

```rust
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rwfw_core::process::run(
        rwfw_core::process::Entry::new(my_app::build_app)
            .migrations(my_app::run_migrations)
            .modules(my_app::registered_modules),
    )
    .await
}
```

| Argument | What it does |
|---|---|
| none | the `role` of the config (`RWFW__ROLE`), `all` by default |
| `web` | HTTP only; enqueues work |
| `worker` | the worker only, with no HTTP listener |
| `all` | both |
| `__rwfw <command>` | `rwfw migrate`, `rwfw jobs ..` and the others |
| anything else | `Entry::commands(my_app::run_command)`, or "unknown command" |

`process::run` and `process::serve` end the process with `std::process::exit(0)` after the shutdown: code
after them does not run, nor do destructors. A `main` of its own calls `process::serve(app, role)` after
`build_app`, or takes `app.into_parts()` and keeps the `WorkerHandle` of `jobs::Worker::start(state)` to the
end: dropping it stops the worker.

`RwfwApp::on_worker(|state| async move { .. })` runs once when the worker starts, in the `worker` and `all`
roles, never in a test unless the test starts a worker.

**The boot refuses** an app with registered jobs that are on, a role other than `web`, and a `main.rs` that
drops the state (`RwfwApp::build()` or `App::into_router()`): nothing would run the jobs. Set `role: web`
where another process runs them.

**SIGTERM** (or Ctrl-C):

1. no more accepts nor claims;
2. the bus closes, so SSE streams end and reconnect elsewhere;
3. every running job's `ctx.cancelled()` resolves with `Shutdown`;
4. requests and jobs get `jobs.shutdown_secs` (8 s, under Docker's 10 s);
5. what is left is aborted and given back: `available` now, without spending an attempt (up to
   `max_releases`), and the notice wakes another instance;
6. the pools close and the process exits. A second signal skips the wait.

A job inside `ctx.spawn_blocking` cannot be stopped: it goes back as `scheduled` after its lease. A process
killed outright (SIGKILL, OOM, `panic = "abort"`) leaves its jobs `running` until the lease lapses; the
reaper takes them between `lease_secs` and `lease_secs + heartbeat_secs` later, and counts a loss. Three
losses make `dead(lost_too_often)`, so a job that crashes the process does not crash one process per
attempt.

**At least once.** A job may run twice: after a crash, a lost lease or a release, the effects outside
`ctx.db()` of an attempt may already have happened. Make the effects idempotent: a provider's idempotency
key, a column that says it was done, an upsert.

**Deploy.** One service in the `all` role is fine for dev and small apps. To split them:

```yaml
services:
  app:
    environment: { RWFW__ROLE: web }
  worker:
    image: my-app
    command: ["worker"]
    environment: { RWFW_RUN_MIGRATIONS: "0" }
    stop_grace_period: 12s      # above jobs.shutdown_secs + 2; 17s with trace.endpoint
    healthcheck: { disable: true }
```

The `worker` role opens no HTTP port, so it has no HTTP health check. A rolling deploy is safe: a released
job wakes the new instance, an old worker never takes a name it does not know, and args it cannot decode
wait 60 s, up to 10 times. One app and one environment per database: a worker refuses to start when another
app served its queues in the last 2 minutes.

`/health` says the role and the worker: `{"role": "all", "jobs": {"worker": "running", "running": 2}}`.

## Periodic work

A job on a timer is a schedule: `s.job(Reconcile::default()).every(15.minutes())` in the module's
`schedule.rs`, or `.cron("0 3 * * *").tz("America/Sao_Paulo")`. The worker enqueues it once per time across
every instance: `docs/SCHEDULE.md`. The schedule of a job whose `when` is false stays registered and does not
fire.

A job that enqueues its own next run is for an interval that depends on the data, such as the next send of a
report whose time a user picked:

```rust
#[job(name = "reports.send", unique = "pending", key = "{report_id}")]
impl Job for SendReport {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let next = send_and_compute_next(ctx.db(), self.report_id).await?;
        let again = SendReport { report_id: self.report_id };
        ctx.state().jobs.enqueue_in(ctx.db(), Enqueue::new(again).run_at(next)).await?; // commits with this run
        Ok(())
    }
}
```

Not a `tokio::spawn` loop in `build_app`: it would run in the `web` role and in every test, on every replica.

## Operating

`rwfw jobs ..` runs inside the app's binary, as the login, so it sees every tenant:

| Command | What it does |
|---|---|
| `rwfw jobs status` | per queue: the counts, the wait of the job at the head, the pause, the last worker, `drained` |
| `rwfw jobs list [--state dead] [--queue q] [--name n] [--limit 50]` | the newest jobs, args cut and hidden when sensitive |
| `rwfw jobs show <id>` | the whole row, with the names of its [steps](#steps) |
| `rwfw jobs retry <id>.. [--no-expire]` | a dead or cancelled job back to `available` now, attempts at 0 |
| `rwfw jobs retry --dead [--name n] [--since 2h] --limit N [--yes]` | in bulk: the count first, `--yes` to do it |
| `rwfw jobs cancel <id>..` or `--name n [--state available]` | cancel the waiting ones, ask the running ones to stop; also how orphan names go |
| `rwfw jobs pause <queue> \| --all [--reason ..]`, `rwfw jobs resume ..` | drain without stopping: a queue drained when `status` shows `drained` |
| `rwfw jobs purge --state dead [--name n] --before 7d [--yes]` | delete in batches |
| `rwfw jobs batches`, `rwfw jobs batch <id>`, `rwfw jobs cancel --batch <id>` | the batches ([Batches](#batches)) |

A retry is refused while another job holds the key, when a sensitive job's args are gone, and while the
dead job's `on_dead` waits. It warns, and still retries, a member that a batch counted already
(`counted by batch <id>; it runs on its own`).

**Retention.** The maintenance (every `maintenance_secs`) deletes completed and cancelled jobs after
`retention.completed_hours` and `cancelled_hours` (24 h), and dead ones after `retention.dead_days` (14). It
expires waiting jobs past `expire_after`, and makes `dead(unknown_kind)` the waiting jobs whose name no binary
knew for `unknown_dead_hours` (a warning after `unknown_warn_mins`). The waiting jobs of a type whose `when` is
false in this app become `dead(off)` at once, with a `warn` ([On by the config](#on-by-the-config-when)).

### The panel

With `jobs.panel: true`, `/admin/queues` shows the numbers of each queue, the jobs that died and the ones that
failed and will run again, 50 a page, with a filter by queue and by name. The page of a job has the whole error,
its data, the steps it recorded and, when it is dead or cancelled, the button that puts it back: one job at a time, as
`rwfw jobs retry <id>` does. The page changes only when it is loaded again. It has no script; its style is in
the page, so a Content-Security-Policy without `'unsafe-inline'` in `style-src` leaves it plain, and it still works.

- **Who gets in.** An account with the permission `jobs.view`; the button takes `jobs.retry` too. `migrate`
  creates both. The role `admin` may do everything already; another role gets them as any permission of a module.
- **What it shows.** Every tenant, so give `jobs.view` only to who runs the app. The error and the data of a job
  may carry someone's personal data. The list has no data, and a job marked `sensitive` never shows its own. No
  page of the panel stays in the browser's cache.
- **It needs mod-auth**: the boot stops without its tables. It also stops when the app has a route `/admin/queues`
  of its own, or a module that declares a permission `jobs.view` or `jobs.retry` for something else.
- **The look.** The templates bring their own style and use no class of the app. To put them inside the app's
  page, write `web/templates/rwfw/queues/layout.html.j2`, which extends the app's layout and has the block
  `content`. The texts are the keys `rwfw.queues.*`, in English and Portuguese.

An app that makes its own page leaves the panel off and uses the same functions, which ask for no permission:

```rust
use rwfw_core::jobs::Failures;

let dead = state.jobs.failures(Failures::dead().queue("mail").limit(20)).await?;
let failing = state.jobs.failures(Failures::retrying()).await?;
let job = state.jobs.details(id).await?;    // with the args, except of a `sensitive` job
state.jobs.retry(id).await?;                // RetryError says why not
```

### Runaway

A queue that grows without end is the failure a job queue makes worst. Every process with jobs samples
each queue once a minute and:

- refuses an enqueue past `jobs.max_backlog` (1,000,000 per queue; 0 turns it off): the error goes to the
  caller, who sees it at once, instead of a database that fills;
- warns past `jobs.backlog_warn` (10,000);
- warns when a queue grew in each of the last five samples and its head waited more than 5 minutes;
- logs an error when a queue has jobs waiting for 2 minutes and no worker served it: a `main.rs` without
  `process::run`, a role split that left the queue out, or `jobs.queues.<q>: 0` everywhere.

### Vacuum

Every job is an insert, a few updates and a delete. Postgres reclaims the dead rows with autovacuum, which a
long transaction anywhere in the database holds back. The watcher warns when `rwfw_jobs` has far more dead
tuples than live ones and no recent autovacuum: look for an idle-in-transaction session or a long report.

### The cost of NOTIFY

The enqueue's notice is a `pg_notify` in the enqueuing transaction, so a worker wakes at the commit. Postgres
serializes the commits that notify, across the whole server. Above half of the server's notification queue
the enqueues stop notifying until it is below a quarter, and the workers poll every `poll_secs`.
`jobs.notify: false` turns the notice off for an app that measured it. Behind PgBouncer in transaction mode,
give the bus `bus.listen_url` (a direct connection); without it the workers poll.

### Connections

A process that runs the worker opens, on Postgres, its control pool (2, or 3 when the app declares schedules,
so a round does not delay a claim), the heartbeat's connection (1) and a pool for the jobs (the sum of the
queues' concurrency), besides the app's pool, the scope pool, the bus's listener and the pool of the cache,
the rate limits and the budgets (`database.service_connections`, 4, opened at its first use). Count them
for every replica against the server's `max_connections`.

## SQLite and desktop

The same code runs on SQLite: one writer at a time, so the worker's claims, the jobs' writes and the app's
writes take turns. A job that writes through `ctx.db()` holds the write lock until it ends: keep such jobs
short there. A desktop app calls
`rwfw_tauri::desktop::attach_app(app, config, build_app)`, which starts the worker; closing the window gives
the running jobs 2 s and puts the rest back for the next start. A binary with a Mailable that is on in the
config it gets is refused there: mail is not supported on desktop yet. `rwfw_tauri::desktop::attach`, which
starts no worker, refuses a job that is on. A Mailable or job whose `when` is false does not count: the
`main.rs` of `rwfw new app --tauri` turns mod-auth's mail features off with `config.with_override(..)`
before it builds the app, since the desktop reads the server's `config/*.yaml`.

## Progress on a live page

A job that reports its progress writes, then publishes on a channel the page listens to
([STREAMS.md](STREAMS.md), `rwfw docs streams`). The dogfood's `demo.export`
(`crates/modules/demo/src/export.rs`) does it in four steps:

```rust
let channel = rwfw_core::channel!("demo.exports.{id}", id)?;
// each step: write the percent through `state.db`, which commits at once, then publish
sql!("UPDATE demo_exports SET percent = {percent}, updated_at = {now} WHERE id = {id}")
    .execute(&ctx.state().db)
    .await?;
ctx.state().bus.publish(Message::new(channel.clone(), percent)).await?;
// the end, a fact: an event in the job's transaction, whose listeners mark the export finished
// and queue the mail, and whose `broadcast` goes out with the job's completion
ctx.state().dispatch(ctx.db(), ExportFinished { id, rows: self.rows, notify: self.notify }).await?;
```

`POST /demo/export` writes the export's row and enqueues the job in the request's transaction, and
answers 303 to `/demo/exports/{id}`, a live page that refreshes at each step.

## Listeners

A queued listener of an event ([EVENTS.md](EVENTS.md), `rwfw docs events`) is a job named
`listener:<name>`, with the listener's options and the args `{"event": .., "depth": n}`; the
dispatch enqueues it in its transaction, with its connection's scope. `rwfw jobs list --name
listener:shop.email_customer` shows one listener's queue. The prefix `listener:` is the
framework's, as `mail:` is: `#[job(name = "listener:..")]` does not compile, and the registry
refuses it. The first queued listener of an app registers a job, so its `main.rs` then needs
`rwfw_core::process::run` ([Roles, the process and the shutdown](#roles-the-process-and-the-shutdown)).

## Mail

Each Mailable is a job named `mail:<name>`, in the queue `mail` by default, with the Mailable's attempts,
timeout, `expire` and `sensitive` ([MAIL.md](MAIL.md)). `rwfw jobs list --name mail:billing.receipt` shows one
mail's queue, and `rwfw jobs cancel` cancels a queued mail (the ledger follows). Give the queue its own
slots, `jobs.queues: { mail: 2 }`, so a burst of mail does not take the `default` queue's. `rwfw mail retry`
retries a mail by its ledger id; a `rwfw jobs retry` of a `mail:` job also puts its ledger row back in the
queue.

The Mailable's `expire` is its job's `expire_after`; `Delivery::new(mail).expire_after(d)` sets another for
one mail, as `Enqueue::expire_after` does for a job. A Mailable's `when` is its job's: an off Mailable has no
job `mail:<name>` in the app, and `send_in` refuses it with `MailSendError::Off`.

## Testing

`app.jobs()` runs the real table and the real runner, on the test's clock; no worker starts by itself in a
test:

```rust
#[rwfw_macros::test]
async fn paying_sends_the_receipt(app: TestApp) {
    let jobs = app.jobs();
    app.post("/billing/invoices/42/pay").send().await.assert_redirect();
    jobs.assert_enqueued_where::<SendReceipt>(|job, _| job.invoice_id == 42).await;
    jobs.run_due().await.assert_all_completed();
}
```

`run_due()`, `drain()`, `perform(job).attempt(n)`, `maintain()`, `watch_once()`, `start_worker()` and
`wait_idle()`, the asserts, and `TestApp::builder().provide(..)` for fakes: `docs/TESTING.md`. On Postgres the
passes run each job in its transaction, as the worker does. A type whose
`when` is false in the test's config is refused with `QueueError::Off`: the test's factory turns its feature
on with `TestApp::builder().config(..)`.

## Configuration

```yaml
role: all                  # web | worker | all; the command-line argument wins
jobs:
  app_name: ~              # the app's name in worked_by; the executable's name without it
  concurrency: 5           # jobs at once, per queue, for the queues not listed below
  queues: {}               # per queue in this process, e.g. { mail: 2, bulk: 0 }; 0 = not here
  poll_secs: 5
  notify: true
  lease_secs: 60
  heartbeat_secs: 15
  shutdown_secs: 8
  max_releases: 10
  max_losses: 3
  max_args_bytes: 65536
  max_backlog: 1000000     # per queue, sampled; 0 turns it off
  backlog_warn: 10000
  panel: false             # the page /admin/queues
  maintenance_secs: 30
  unknown_warn_mins: 10
  unknown_dead_hours: 24
  max_waits: 10000         # waits for a budget or a rate limit before the job dies
  defaults: { attempts: 10, backoff_secs: 15, backoff_max_secs: 3600 }   # for names the binary does not know
  retention: { completed_hours: 24, cancelled_hours: 24, dead_days: 14 }
```

The table is `public.rwfw_jobs` (with `rwfw_job_queues` and `rwfw_job_throttles`), made by the core
migration `202612110001_create_rwfw_jobs`; its `waits` column comes with
`202612140001_create_rwfw_cache_and_limits`, and `steps` with `202612310001_add_steps_to_rwfw_jobs`. It has no row-level security: the worker claims across tenants,
and each row carries the scope it runs with.
