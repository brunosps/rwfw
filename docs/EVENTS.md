# Events

An event says that something happened: an order shipped, a post was created. The handler that
makes it happen dispatches it once, and the code that reacts lives in listeners, not in copies
spread over the handlers:

- a **listener of the transaction** runs inside the dispatch, in the same transaction as the
  write, so the two commit together or not at all;
- a **queued listener** becomes a job, enqueued in that transaction, and runs in the worker after
  the commit, with retries: a mail, a call to another system;
- the event's **`broadcast`** channels refresh the live pages that show what changed
  ([STREAMS.md](STREAMS.md)), after the commit.

```rust
// src/events.rs
use rwfw_core::events::Event;
use serde::{Deserialize, Serialize};

#[derive(Event, Serialize, Deserialize)]
#[event(broadcast = "shop.orders.{order_id}", broadcast = "shop.board", id = order_id)]
pub struct OrderShipped {
    pub order_id: i64,
    pub carrier: String,
}
```

```rust
// The handler: write, then dispatch, on the request's transaction.
async fn ship(State(state): State<AppState>, db: ScopedDb, Path(order_id): Path<i64>, form: ShipForm)
    -> Result<Redirect, AppError>
{
    sql!("UPDATE shop_orders SET shipped_at = now() WHERE id = {order_id}").execute(&db).await?;
    state.dispatch(&db, OrderShipped { order_id, carrier: form.carrier }).await?;
    Ok(Redirect::to(&route!("/shop/orders/{id}", id = order_id)))
}
```

```rust
// src/listeners.rs
use rwfw_core::events::EventContext;
use rwfw_core::jobs::{JobContext, JobError};
use rwfw_core::listener;

#[listener(name = "shop.record_shipment")]
async fn record_shipment(event: &OrderShipped, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let order_id = event.order_id;
    sql!("INSERT INTO shop_audit (order_id, action) VALUES ({order_id}, 'shipped')")
        .execute(ctx.db())
        .await?;
    Ok(())
}

#[listener(queued, name = "shop.email_customer", queue = "mail", attempts = 5)]
async fn email_customer(event: OrderShipped, ctx: JobContext) -> Result<(), JobError> {
    let order = Order::find(ctx.db(), event.order_id).await?;
    ctx.state().mail.send_in(ctx.db(), Shipped { to: order.email, order_id: order.id }).await?;
    Ok(())
}
```

Events have no table and no config. The event exists while the dispatch runs; what lasts is what
its listeners wrote, the jobs they enqueued and the messages on the bus.

## The event: `#[derive(Event)]`

The attributes of `#[event(..)]`:

- **`broadcast = "pattern"`**: a channel the event publishes on, the pattern of `channel!`. It
  repeats, up to 8, in one `#[event(..)]` or in several. Each `{param}` is a field of the struct,
  checked at compile time, and the field's value is encoded as `channel!` encodes it (it must be
  `Display`). An event without `broadcast` only runs listeners.
- **`id = field`**: the message's `id`. A page ignores it; a [data stream](STREAMS.md) hands it to
  its client. Without it the `id` is empty.
- **`name = "shop.order_shipped"`**: the name in the logs and in the failures of the tests. Without
  it, the type's path (`shop::events::OrderShipped`). It is not stored anywhere.

The derive applies to a struct with named fields and to a unit struct. An enum, a tuple struct or
a generic one is a compile error.

**The boot checks each `broadcast`.** A pattern that no `channels.rs` declares stops the boot:

```text
event shop::events::OrderShipped broadcasts on "shop.orders.{order_id}", which no channels.rs declares; did you mean "shop.order.{id}"?
```

`Serialize` and `Deserialize` are needed only when the event has a queued listener: the event goes
into the job's args.

The `Event` trait can be written by hand (`const NAME` and `fn broadcasts`); then the boot does not
check its channels. A module keeps its events in `src/events.rs`, declared in its `lib.rs`
(`rwfw new module` generates both).

## Dispatching: `state.dispatch(&db, event)`

`dispatch` is a method of `AppState`, and `db` is any connection `enqueue_in` takes: the request's
`ScopedDb`, a `ScopedTransaction`, a `DatabaseTransaction`, the pool (`&state.db`), or a listener's
`ctx.db()`. It goes in three steps:

1. **Prepare.** Name the `broadcast` channels and check each message; encode the event once for the
   queued listeners and check it against `jobs.max_args_bytes`. A queued listener whose job is off
   (`when`) is skipped. Any error here stops the dispatch before any effect.
2. **Listeners and queue**, when the event has listeners: open a savepoint in the connection's
   transaction (or a transaction of its own on the pool and on SQLite), run the listeners of the
   transaction one at a time in the order of their names, enqueue the queued listeners' jobs, and
   close it. A listener's error rolls back the savepoint and comes back from `dispatch`.
3. **Publish** the event's messages, and those of the events its listeners dispatched, with
   `publish_in` on the original connection.

### What each connection guarantees

- **Postgres, with the request's `ScopedDb` or a transaction:** all or nothing. The listeners run
  in a savepoint of the transaction, and the jobs and the NOTIFY go out with its commit. When the
  handler returns an error (an `AppError`, a 5xx), everything rolls back, the handler's write too.
  A handler that swallows the dispatch's error keeps its write without the listeners' effects: the
  savepoint already undid them.
- **Postgres with the pool, or SQLite:** the listeners and the queue are atomic with each other, in
  the dispatch's own transaction, and the messages go out after its commit. The handler's write,
  made before, is not in it. To put it in, write and dispatch in one
  `db.scope().begin(&state.db)`:

  ```rust
  let tx = db.scope().begin(&state.db).await?;
  sql!("UPDATE shop_orders SET shipped_at = {now} WHERE id = {order_id}").execute(&tx).await?;
  state.dispatch(&tx, OrderShipped { order_id, carrier }).await?;
  tx.commit().await?;
  ```

  On SQLite, inside that transaction, a listener uses only `ctx.db()`: the pool has one
  connection, and a `state.db` in there waits forever. The memory bus delivers at once, even
  inside a transaction ([BUS.md](BUS.md)).
- **A repository that keeps a `DatabaseConnection`** (the shape `rwfw new` generates) writes through
  the pool, outside the listener's transaction. In a listener, write through `ctx.db()`, with
  `sql!` or the entities.

A dispatch on the pool after the write is fine when the event has no listener of the transaction
and the write is done already: the dogfood's blog writes through its repository, then dispatches
`PostCreated`, which only publishes. Its error goes to the log, because the post is saved.

### A listener that swallows an SQL error

On Postgres an SQL error leaves the transaction aborted, and its `COMMIT` would turn into a
`ROLLBACK` without a word. When a listener catches an error and returns `Ok`, the dispatch finds
the transaction aborted, goes back to the point before the listeners and returns
`EventError::Aborted`:

```text
the listeners of OrderShipped (shop.audit, shop.stock) left the transaction aborted: one of them swallowed an SQL error
```

A listener that expects a conflict writes `ON CONFLICT DO NOTHING`, or opens its own savepoint with
`ctx.db().begin()`.

### From a listener

`ctx.dispatch(other)`, or `state.dispatch(ctx.db(), other)`, dispatches inside the outer dispatch:
its listeners run in a savepoint of the outer one, and its messages wait for the outer one to
publish. The depth goes up at each nested dispatch and travels in a queued listener's job, so a
cycle through the queue is caught too. Past 8, `EventError::Depth`:

```text
events dispatched from listeners went more than 8 deep (OrderShipped → StockLow → …): a listener dispatches an event that leads back to it
```

### Errors

`?` in a handler turns an `EventError` into an `AppError`:

| `EventError` | What | The `AppError` |
|---|---|---|
| `Channel` | a `broadcast`'s channel cannot be named | 500 |
| `Payload` | the event does not encode, or is over `jobs.max_args_bytes` | 500 |
| `Listener` | a listener of the transaction returned an error | the listener's, as it is: a `Forbidden` is a 403 |
| `Aborted` | a listener left the transaction aborted | 500 |
| `Queue` | the queue refused a queued listener's job | the queue's |
| `Bus` | the bus refused a message | the bus's |
| `Database` | the savepoint or the transaction did not open or commit | the database's |
| `Depth` | nested dispatches went past 8 | 500 |

Each listener runs in a span with its name. One that takes over 1 s logs a `warn`: a listener of
the transaction holds the locks and the connection while it runs. The logs carry the event's name,
never its content.

### A GET does not dispatch an event with `broadcast`

The rule of [STREAMS.md](STREAMS.md) for `publish`: each tab's refresh would GET again and dispatch
again. The breaker of `stream.js` stops the loop.

## Listeners of the transaction: `#[listener]`

```rust
#[listener(name = "shop.record_shipment")]
async fn record_shipment(event: &OrderShipped, ctx: &EventContext<'_>) -> Result<(), AppError>
```

- The function takes `&Event` and `&EventContext<'_>`, and returns `Result<(), E>` with
  `E: Into<AppError>` (`AppError`, `anyhow::Error`, `DbErr`, ..).
- **The name** is required, as in `#[job]`: `[a-z0-9_.:-]`, up to 91 bytes, by convention the
  module's prefix. Two listeners with one name stop the boot.
- **The order** of the listeners of one event is the order of their names. A listener that must
  run after another calls it.
- Listeners are found through `inventory`, in any linked crate, as jobs are. A module keeps them in
  `src/listeners.rs`, declared in its `lib.rs`.
- **`EventContext`:** `db()` is the `EventDb`, which `sql!`, the entities, `enqueue_in` and
  `mail.send_in` take; `state()`; `scope()`, the connection's scope (`None` on the pool and on a
  `DatabaseTransaction`); `dispatch(event)`.
- A listener of the transaction does no HTTP and sends no mail: it holds the transaction while it
  waits. That is the queued listener's work.

## Queued listeners: `#[listener(queued)]`

```rust
#[listener(queued, name = "shop.email_customer", queue = "mail", attempts = 5)]
async fn email_customer(event: OrderShipped, ctx: JobContext) -> Result<(), JobError>
```

- The function takes the event by value and a `JobContext`, and returns `Result<(), E>` with
  `E: Into<JobError>`.
- The dispatch enqueues a job named `listener:<name>`, with the args
  `{"event": .., "depth": n}`, in its transaction and with its connection's scope: a tenant
  ([TENANCY.md](TENANCY.md)) follows the job to the worker.
- **The options** are those of `#[job]`: `queue`, `attempts`, `backoff`, `timeout`, `unique`,
  `sensitive` and `when` ([JOBS.md](JOBS.md)).
- The prefix `listener:` is the framework's: `#[job(name = "listener:..")]` does not compile.
- The jobs panel and `rwfw jobs` show these jobs as any other.

What a queued listener has to keep in mind:

- **It runs at least once, sometimes twice.** `ctx.idempotency_key()` is the same in every attempt.
  A mail or a job enqueued through `ctx.db()` goes in the job's transaction, so on Postgres a retry
  does not send it twice.
- **The record may be gone** by the time it runs: then it returns `Ok`.
- **The event only gains fields**, each with `#[serde(default)]`. A row from before that no longer
  decodes ends as `undecodable`.
- **Renaming the listener renames its job.** The rows already in the queue end as `unknown_kind`.
- **The event carries ids, not personal data:** it stays in the jobs table and in the panel. When
  it must carry an address, mark the listener `sensitive`.
- There is no `on_dead` for a listener.

**The first queued listener needs a worker.** It registers a job, and an app whose `main.rs` does
not start through `rwfw_core::process::run` then refuses to start: "jobs are registered, but nothing
in this process can run them" ([JOBS.md](JOBS.md), "Roles, the process and the shutdown").

## Live pages and blocks

An event's `broadcast` is what refreshes the live pages. Since R24 the refresh names the channels
that changed, and a page can ask for just the block that shows them:

```jinja
{% block posts %}
<div id="posts">
  {% for post in posts %}{% include "blog/posts/_card.html.j2" %}{% endfor %}
</div>
{% endblock %}

<x-stream :channel="channel('blog.posts')" block="posts" />
```

The block is one element whose `id` is the block's name. The rules, what the server checks and
when the whole page comes instead: [STREAMS.md](STREAMS.md), "Blocks".

The tab that made the change reloads too, by the redirect of its form. Sparing it is not done
(ROADMAP, "Ainda não discutido").

## Testing

`app.events()` records each dispatch of the test's app, with the typed event and its outcome. The
listeners run for real: those of the transaction inside the dispatch, the queued ones with
`app.jobs().drain()`. There is no fake that cuts them off.

```rust
#[rwfw_macros::test]
async fn shipping_records_and_mails(app: TestApp) {
    app.sign_in_admin().await;
    app.post("/shop/orders/42/ship")
        .form(&[("carrier", "ups")])
        .await
        .assert_redirect("/shop/orders/42");

    app.events().assert_dispatched_where::<OrderShipped>(|event| event.order_id == 42);
    app.events().assert_listener_queued("shop.email_customer").await;
    app.jobs().drain().await.assert_all_completed();
    app.mail().last_to("ana@example.com");
}
```

- `assert_dispatched::<E>()`, `assert_dispatched_where::<E>(|e| ..)`,
  `assert_dispatched_times::<E>(n)`, `assert_not_dispatched::<E>()` and
  `assert_nothing_dispatched()` count the dispatches that held.
- A dispatch is **undone** when its listeners failed, when an outer dispatch rolled back, or when
  the request's transaction rolled back (Postgres; on SQLite a request has no transaction).
  `assert_dispatched_undone::<E>()` looks only at those, for the error path.
- `assert_listener_queued("shop.email_customer")` finds the listener's job, in any state.
- What reached the pages: `app.bus()`, which on Postgres sees only what committed.
- The refresh's channels: `StreamEvent::channels()` (`None` is "everything"); a block:
  `app.get(..).blocks(&["posts"])`, `.block("posts")` and `assert_full_page()`
  ([TESTING.md](TESTING.md)).
- An event with `broadcast` in a test binary makes that binary's app declare the channel, as
  `channel!` does: the boot checks every use that `inventory` collected.

## Limits

| What | Limit |
|---|---|
| `broadcast`s of one event | 8 |
| nested dispatches | 8 deep |
| a listener's name | `[a-z0-9_.:-]`, 91 bytes |
| an event with queued listeners | `jobs.max_args_bytes` once encoded (64 KB) |
| a listener of the transaction | a `warn` past 1 s |
| blocks of one refresh | 8; the channels of one refresh, 32 |

## In the dogfood

- **The blog** (`crates/modules/blog`): `PostCreated`, `PostUpdated` and `PostDeleted` in
  `src/events.rs`. The list is the block `posts`; a post's page listens to
  `blog.posts.{post_id}`.
- **The demo** (`crates/modules/demo`): `demo.export` ends with `ExportFinished` in the job's
  transaction. `demo.mark_finished` writes `finished_at` in it, and `demo.export_ready` sends the
  notification of the same name to the user who asked, in the same transaction
  (NOTIFICATIONS.md): a notice to a user is a notification, not a mail sent from a queued listener.
