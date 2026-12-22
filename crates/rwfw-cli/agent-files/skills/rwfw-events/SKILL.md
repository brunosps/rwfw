---
name: rwfw-events
description: "React to something that happened in an RWFW app (an order shipped, a post created) without copying the reaction into every handler that writes: an event in `src/events.rs`, dispatched once with `state.dispatch(&db, ..)`, listeners in `src/listeners.rs` that run in the same transaction or queued in the worker, and the event's `broadcast` that refreshes the live pages. Covers `#[derive(Event)]`, `#[listener]`, `#[listener(queued)]`, the guarantees of each connection, and `app.events()` in tests. Use before calling the same follow-up (an audit row, a mail, a sync, a `publish`) from a second handler."
---
<!-- rwfw:generated -->

1. Run `rwfw docs events` and read the whole guide; it is the version of RWFW this app uses.
2. Use it when a write has consequences that other code owns: a row in another table, a mail, a call
   to another system, the live pages that show it. A follow-up that only one handler ever needs can
   stay in that handler.
3. The steps:
   - the event in the module's `src/events.rs`: `#[derive(Event)]` on a struct of ids, with
     `#[event(broadcast = "shop.orders.{order_id}", id = order_id)]` for each channel whose pages show
     it (declared in `channels.rs`; the `rwfw-streams` skill). Add `Serialize, Deserialize` when it has
     a queued listener;
   - the handler writes and then dispatches, on the same connection:
     `state.dispatch(&db, OrderShipped { order_id, .. }).await?` with the request's `ScopedDb` (all or
     nothing on Postgres). A write through the pool or a repository is outside the listeners'
     transaction: put the write and the dispatch in one `db.scope().begin(&state.db)` when they must
     commit together;
   - a listener of the transaction in `src/listeners.rs`:
     `#[listener(name = "shop.record_shipment")] async fn f(event: &OrderShipped, ctx: &EventContext<'_>)
     -> Result<(), AppError>`, writing only through `ctx.db()`;
   - a queued listener for anything slow or outside the database (mail, HTTP):
     `#[listener(queued, name = "shop.email_customer", queue = "mail")] async fn f(event: OrderShipped,
     ctx: JobContext) -> Result<(), JobError>`; it is a job named `listener:<name>`;
   - declare both files in `lib.rs` (`pub mod events; pub mod listeners;`); `rwfw new module` does it;
   - tests: `app.events().assert_dispatched_where::<OrderShipped>(|e| e.order_id == 42)`,
     `assert_listener_queued("shop.email_customer").await`, then `app.jobs().drain().await` runs the
     queued ones (the `rwfw-testing` skill; `rwfw docs testing`, "Events").
4. Pitfalls:
   - a listener of the transaction does no HTTP and sends no mail: it holds the transaction; queue it;
   - on SQLite, inside a transaction, a listener that touches `state.db` waits forever: use `ctx.db()`;
   - on Postgres, a listener that catches an SQL error and returns `Ok` leaves the transaction aborted,
     and the dispatch fails with `EventError::Aborted`: use `ON CONFLICT` or a savepoint;
   - a queued listener runs at least once, sometimes twice: `ctx.idempotency_key()`, and `Ok` when the
     record is gone;
   - the event only gains fields, each with `#[serde(default)]`; renaming a queued listener renames its
     job, and the rows already queued end as `unknown_kind`;
   - the event carries ids, not personal data: a queued listener's event stays in the jobs table
     (`sensitive` when it must carry an address);
   - a notice to a user is a notification (the `rwfw-notifications` skill), sent with
     `ctx.state().notify.send_in(ctx.db(), ..)` from a listener of the transaction; never a mail sent by
     hand from a queued listener;
   - a GET never dispatches an event with `broadcast`: the page would refresh in a loop;
   - the first queued listener of an app needs a worker: a `main.rs` that does not start through
     `rwfw_core::process::run` refuses to start once a job is registered.
5. Verify: `cargo test --workspace`; the boot checks that every `broadcast` names a declared channel and
   that no two listeners share a name.
