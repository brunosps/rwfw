# Bus

The instances of an app tell each other that something changed on a channel, so a page
refreshes, a worker wakes or a cache forgets. `state.bus` carries a channel and an id, and the one
who receives reads the database again:

```rust
use rwfw_core::bus::{Delivery, Message};

// In the request's transaction: it goes out at the commit, and not at all on a rollback.
state.bus.publish_in(&db, Message::new("orders.42", order.id)).await?;
```

```rust
let mut sub = state.bus.subscribe(["orders.42"]).await?;
// Read the order now. From here on, a change reaches `sub`, or a gap does.
while let Some(delivery) = sub.recv().await {
    match delivery {
        Delivery::Message(message) => { /* message.id(): read the order again */ }
        Delivery::Gap(_) => { /* messages may have been lost: read the order again */ }
        _ => {}
    }
}
```

A message is a hint, and the database is the truth. The bus delivers a message at most once,
says when one may have been lost, and keeps no history. On Postgres it uses LISTEN/NOTIFY and
reaches every instance of the app; on SQLite it stays in the process.

## The two drivers

`bus.driver` is `auto` by default, and `auto` takes the driver of the database:

| Database | Driver | A message reaches |
|---|---|---|
| Postgres | `postgres`: LISTEN/NOTIFY | every instance on the database, after the commit |
| SQLite | `memory` | the subscriptions of this process, at once |

The boot refuses the two other pairs:

- `memory` with Postgres: "bus.driver is `memory`, but the database is Postgres; the memory bus
  cannot see when a transaction commits, so subscribers would hear of changes before they are
  visible. Use `auto` or `postgres`";
- `postgres` with SQLite: "bus.driver is `postgres`, but the database is SQLite; use `auto` or
  `memory`".

The memory driver delivers while `publish` or `publish_in` runs, in the same process. It does not
fold identical messages ([What the bus promises](#what-the-bus-promises)), and it gives a gap
only when a subscription is full or a test sends one.

On SQLite a request's `ScopedDb` has no transaction: each statement commits on its own (`rwfw docs
tenancy`), so a message published after the write comes after the data, and it goes out even if
the handler then fails. A raw transaction is different. In a `Scope::begin` or a `db.begin()`, the
message goes out before the commit, and also when the transaction rolls back. Code that reads
through `state.db`, or a `ScopedDb` in another task, waits for that commit, because SQLite's pool
has one connection. Code that reads through another pool does not wait: in tests, `app.db()` is
another pool, and with WAL it reads the last commit at once.

## Publishing

### In the transaction: `publish_in`

```rust
sql!("UPDATE orders SET status = 'paid' WHERE id = {id}").execute(&db).await?;
state.bus.publish_in(&db, Message::new(format!("orders.{id}"), id)).await?;
```

`publish_in(&conn, message)` takes any connection to the app's database: the request's
`ScopedDb`, a `Scope::begin` transaction, a raw transaction, or `state.db`. On Postgres it runs
`SELECT pg_notify($1, $2)` on that connection, with the values bound, so the message belongs to
the transaction:

- it goes out when the transaction commits;
- it goes nowhere when the transaction rolls back. For a request, that is when the handler returns
  `Err`, the answer is a 5xx, or the handler panics;
- in a savepoint (`db.begin()` on a `ScopedDb`), a rollback drops the savepoint's messages, and a
  commit hands them to the outer transaction;
- identical messages of one transaction go out once.

A connection to another database would publish there, where nobody listens.

### On its own: `publish`

`state.bus.publish(message)` is `publish_in(&state.db, message)`: a statement of its own, which
goes out at once. Use it where nothing else is in a transaction, as the blog does after it writes
through `state.db` ([The blog's stream](#the-blogs-stream)).

Inside a request that writes through `ScopedDb`, use `publish_in(&db, ..)`. `publish` would reach
the other instances before the request commits, and they would read the old state.

### When it fails

`BusError` is `#[non_exhaustive]`. In a handler, `?` turns it into an `AppError`: a database error
goes the way of sea-orm's `DbErr` (`rwfw docs sql`), and the rest is a 500.

| Error | When |
|---|---|
| `InvalidChannel`, `ReservedChannel`, `InvalidMessage` | The message breaks a [limit](#limits-of-a-message). |
| `Permission` | The app's role may not run `pg_notify`. |
| `QueueFull` | Postgres's notification queue is full, on a statement that commits on its own. |
| `Database` | Any other error of the database. |
| `NoChannels`, `Closed` | `subscribe` with no channel, or after [`close`](#ending-the-bus-close). |

A message that breaks a limit is refused before any SQL, so the transaction stays whole and goes
on to commit. A database error is different: inside a transaction, Postgres has already aborted
it, as with any failed statement. Propagate it with `?`. Logging the error and going on works only
for `publish`: in an aborted transaction the next statements fail, and the commit at the end of
the request becomes a rollback that says nothing.

Every role may call `pg_notify` unless an admin revoked it from `PUBLIC`. When it was revoked, the
error says what to run:

```text
the app's role cannot call pg_notify; run as a database admin: `GRANT EXECUTE ON FUNCTION pg_notify(text, text) TO coffrebox_runtime`
```

### A full notification queue

Postgres keeps the notifications of the whole server in one queue of 8 GB. A session that ran
LISTEN and then sits in a transaction, or stops reading its socket, keeps the queue from being
cleaned for everyone. When the queue is full, `pg_notify` still works, and the COMMIT of every
transaction that ran it fails with "too many notifications in the NOTIFY queue" (SQLSTATE 54000).
Where that shows depends on who commits:

- `publish`, and `publish_in(&state.db, ..)`, commit on their own and return
  `BusError::QueueFull`, whose message says where to look.
- A request's `ScopedDb` commits after the handler. The commit fails, the answer becomes a 500,
  and the scope layer writes an `error` at target `rwfw::bus`:

  ```text
  the Postgres notification queue is full; a session that ran LISTEN is stuck in a transaction or not reading (pg_stat_activity: state 'idle in transaction', or wait_event ClientWrite; the bus's own listener is application_name rwfw_bus)
  ```

- A `Scope::begin` or raw transaction gets Postgres's error from `commit()`, and nothing else is
  logged. Its writes are lost with the commit.

`SELECT pg_notification_queue_usage()` gives the share of the queue in use, and the app's role may
run it. The heartbeat reads it and warns past 50% ([Logs](#logs)). The session that holds the
queue shows in `pg_stat_activity` with `state = 'idle in transaction'` or
`wait_event = 'ClientWrite'`, and `pg_terminate_backend(pid)` ends it.

## Subscribing

```rust
let mut sub = state.bus.subscribe(["orders.42", "orders.43"]).await?;
```

- A subscription has one or more channels, by exact name, fixed when it is made. A repeated
  channel counts once, an empty list is `BusError::NoChannels`, and each name is checked as in a
  publish.
- Subscribing runs no SQL. The bus keeps a map of channels to subscriptions in the process, and
  Postgres sees one LISTEN per app. On Postgres, the first subscription opens that LISTEN ([How
  the Postgres driver listens](#how-the-postgres-driver-listens)).
- `sub.recv().await` gives the next `Delivery`, and the subscription is also a `Stream` of them. It
  leaves the map when it is dropped: when the SSE connection that holds it closes, for instance.
- `Delivery` is `#[non_exhaustive]`, `Delivery::Message(message)` or `Delivery::Gap(gap)`, so a
  `match` needs a `_` arm. `gap.reason()` is a `GapReason`, also `#[non_exhaustive]`: `Resumed`,
  `Overflow` or `Injected`.
- Each subscription holds up to `bus.buffer` messages it has not read (256 by default). Past that,
  the bus drops the next ones and queues a gap instead (`Overflow`), because it never waits for a
  slow subscriber. Once the subscription reads, it takes messages again.
- `Bus` is `Clone`, and the clones share the bus: a task that holds the `AppState` subscribes as a
  handler does.

### The rule: subscribe, read, apply

The bus keeps no history. What committed before the subscription, or while the bus was not
listening, is gone. So the order is:

1. subscribe;
2. read the state;
3. apply the messages as they come;
4. on a gap, read the state again.

A message may name a change that the read of step 2 already saw. Applying it twice must do no
harm: read the row again, render the card again, refresh.

### Gaps

`Delivery::Gap` means "messages may have been lost since the last delivery". It comes when:

- the bus listens again after it lost its connection (`Resumed`);
- the subscription was made while the bus was not listening (`Resumed`, below);
- the subscription was full (`Overflow`);
- a test sent one (`Injected`).

On Postgres, when the bus is not listening (at the start, or during an outage), `subscribe` waits
up to 5 s. If the bus listens in that time, `subscribe` returns with no gap, and the caller reads
the state after it. If not, it returns anyway, and the subscription gets a gap when the bus listens
again. The warning about it goes out once per outage, not once per subscription. The memory driver
always listens.

### Ending the bus: `close`

`state.bus.close()` ends the bus:

- every subscription gives what it holds, then `None`;
- the listener stops, and its connection closes;
- `subscribe` gives `BusError::Closed`;
- publishing still works.

It may be called more than once. Whoever holds the `AppState` (a handler of SSE, a task) keeps the
bus alive, so dropping the app does not end it. The test app calls `close` when it ends. On
Postgres, a database that no longer exists (SQLSTATE 3D000, as at the end of a test) closes the bus
the same way.

## Live pages over SSE

A page that shows changes as they happen holds an SSE stream: a `<turbo-stream-source>` in the
page, and a route that subscribes and sends `<turbo-stream>` elements. The bus carries the channel
and the id, never HTML. The HTML depends on who looks at the page, and it would not fit in a
notification anyway. Each stream renders it, on its own instance, for its own viewer.

`<turbo-stream-source>` is an `EventSource`. Two windows lose messages without a gap: the browser
reconnects on its own, without reloading the page, and nothing replays what was published while it
was away; and the page reads its state before its stream subscribes. The stream covers both:

1. It subscribes before it returns the `Sse`, so the headers go out once the subscription is in the
   map.
2. It sends first an event with a name, an id and data (`event: rwfw-open`, `id: 0`, `data: 0`),
   and repeats the same id on every event after it. Turbo ignores a named event, and every browser
   keeps its id. An event with only `id:` does not do: Firefox and Safari do not keep the id of an
   event without data. So every reconnection comes with a `Last-Event-ID` header.
3. A request with `Last-Event-ID` is a reconnection: after it subscribes, the stream sends
   `<turbo-stream action="refresh">`.
4. On the first connection, the page puts what it showed in the stream's URL, and the stream
   checks it after it subscribes. If it changed, the stream sends the refresh.
5. A gap sends the refresh too.

The refresh of a gap and of a reconnection first waits a random time of up to
`bus.refresh_jitter_ms` (5000 by default), which `state.bus.refresh_delay()` draws. A gap reaches
every connection at once, right when the database comes back, and Turbo's debounce is per tab. The
refresh of step 4 goes at once.

`rwfw_core::view::turbo::refresh()` gives the refresh element. Turbo reloads the page, by morph
when the layout asks for it, as the generated one does
(`<meta name="turbo-refresh-method" content="morph">`).

On Postgres, the first subscription of an app opens the listener and waits until it hears itself,
up to 5 s, so the first stream after a boot may take a moment to answer.

### The blog's stream

The blog of the RWFW repository does this for its list of posts. `POST /blog/posts` writes through
`state.db`, outside a transaction, and then publishes the post's id
(`crates/modules/blog/src/routes/posts/index.rs`):

```rust
async fn post(
    State(state): State<AppState>,
    user: CurrentUser,
    input: CreatePostInput,
) -> Result<Response, AppError> {
    let repo = PostRepository::new(state.db.clone());
    let output = CreatePostUseCase.execute(&repo, user.id, input).await?;
    let post_id = output.post.id;

    // Tell every instance that there is a new post: the bus carries its id, and each stream
    // renders the card for whoever watches (`posts/stream.rs`). The post was written through
    // `state.db`, outside a transaction, so `publish` goes out now, after it. It is saved
    // already: a failure to publish goes to the log and does not fail the request.
    if let Err(error) = state
        .bus
        .publish(Message::new(crate::POSTS_CHANNEL, post_id))
        .await
    {
        tracing::error!(%error, post_id, "could not publish the new post on the bus");
    }

    Ok(Redirect::to(&route!("/blog/posts/{id}", id = post_id)).into_response())
}
```

`POSTS_CHANNEL` is `"blog.posts"`. The list puts its total in the stream's URL
(`web/templates/posts/index.html.j2`):

```jinja
<turbo-stream-source src="{{ route('/blog/posts/stream') }}?total={{ pagination.total }}"></turbo-stream-source>
```

The stream (`routes/posts/stream.rs`) subscribes first, then decides whether it starts with a
refresh, then turns each step into an event:

```rust
async fn get(
    State(state): State<AppState>,
    v: View,
    headers: HeaderMap,
    Query(query): Query<StreamQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, AppError> {
    let subscription = state.bus.subscribe([crate::POSTS_CHANNEL]).await?;

    let refresh = if headers.contains_key("last-event-id") {
        Some(state.bus.refresh_delay())
    } else {
        match query.total {
            Some(total) if PostRepository::new(state.db.clone()).count().await? != total => {
                Some(Duration::ZERO)
            }
            _ => None,
        }
    };

    let head = tokio_stream::iter(
        [Some(Step::Open), refresh.map(Step::Refresh)]
            .into_iter()
            .flatten(),
    );
    let stream = head
        .chain(subscription.map(Step::Delivery))
        .then(move |step| {
            let state = state.clone();
            let v = v.clone();
            async move { event(step, &state, &v).await }
        })
        .filter_map(|event| event.map(Ok));
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
```

`StreamQuery` has `total: Option<u64>`, and a `Step` is `Open`, `Refresh(Duration)` or
`Delivery(Delivery)`. The total, and not the largest id, catches a post that committed out of the
order of the ids, and a deletion too. Each step becomes one event, all with the same id
(`EVENT_ID` is `"0"`):

```rust
async fn event(step: Step, state: &AppState, v: &View) -> Option<Event> {
    match step {
        Step::Open => Some(Event::default().event("rwfw-open").id(EVENT_ID).data("0")),
        Step::Refresh(delay) => {
            tokio::time::sleep(delay).await;
            Some(refresh_event())
        }
        Step::Delivery(Delivery::Message(message)) => card(&message, state, v).await,
        Step::Delivery(Delivery::Gap(_)) => {
            tokio::time::sleep(state.bus.refresh_delay()).await;
            Some(refresh_event())
        }
        Step::Delivery(_) => None,
    }
}

fn refresh_event() -> Event {
    Event::default().id(EVENT_ID).data(turbo::refresh())
}
```

A message becomes the post's card, rendered with the viewer's `View`. Anyone on the database can
publish on `blog.posts`, so an id that does not parse, or that is not a post's, is skipped:

```rust
async fn card(message: &Message, state: &AppState, v: &View) -> Option<Event> {
    let id: i32 = message.id().parse().ok()?;
    let post = PostRepository::new(state.db.clone())
        .find_by_id(id)
        .await
        .ok()??;
    let card = v.render_fragment("blog/posts/_card", serde_json::json!({ "post": post }));
    let html = TurboStream::new(TurboAction::Prepend, "posts", card).render();
    Some(Event::default().id(EVENT_ID).data(html))
}
```

## What the bus promises

- A message is a hint, and the database is the truth. Delivery is at most once, and a gap says
  when something may have been lost. Whoever receives reads its source again: the table, the
  page, the cache.
- Do not count messages. Postgres folds identical messages of one transaction (the same channel,
  id and origin) into one, and the memory driver does not. A trigger and the app that publish the
  same channel and id in one transaction still deliver twice ([The payload on
  Postgres](#the-payload-on-postgres)).
- On Postgres, across instances, messages come in the order of the commits, since the server's
  queue is one. Within a transaction they come in the order they were sent, a folded one at the
  place of its first. Within a subscription, the order is the one in which the bus received them.
- An instance hears its own messages through Postgres, like the other instances: after the commit,
  in the order of the commits. Nothing is delivered locally at the publish, which would come before
  the commit and also on a rollback.

## Limits of a message

`Message::new(channel, id)` takes the id as anything `Display`, and `.with_origin(origin)` adds the
origin. `channel()`, `id()` and `origin()` read them. The values are checked when the message is
published:

| Part | Rule |
|---|---|
| Channel | ASCII letters, digits, `.`, `_`, `:` and `-`, 1 to 200 bytes. |
| Id | Up to 200 bytes, with no control character. It may be empty. |
| Origin | Optional. ASCII letters, digits, `_` and `-`, 1 to 64 bytes. |

- Channels that start with `rwfw.bus.` are the bus's own, and `publish` and `subscribe` refuse
  them. The other names that start with `rwfw.` belong to the framework, by convention. An app
  puts its module's name first: `blog.posts`.
- The id is opaque text: the bus does not read it.
- The origin is the request that made the change, in the format of Turbo's request id, so the tab
  that made the change can skip its own refresh. The bus only carries it; nothing in RWFW uses it
  yet. It ends up in an attribute of other people's pages, hence the short list of characters.
- A message at all the limits stays under 700 bytes of payload, far from the 7999 Postgres takes.

A value out of the rules is refused before any SQL, with one of:

- "bus channel `orders 42` is not valid: use ASCII letters, digits, `.`, `_`, `:` and `-`, 1 to 200
  bytes";
- "bus channel `rwfw.bus.ping` is reserved for the bus itself";
- "bus message id is longer than 200 bytes" and "bus message id has a control character";
- "bus message origin is not valid: use ASCII letters, digits, `_` and `-`, 1 to 64 bytes".

## What publishing costs on Postgres

At its commit, every transaction that ran NOTIFY takes a lock that is one for the whole server,
and holds it while the commit is flushed to disk and while a synchronous replica answers. So those
transactions commit one at a time, across every database on the server, even when nobody listens.
The lock is taken once per transaction, not once per message. On a local Postgres 16, 732
transactions a second committed when each one published, against 2636 without the publish. A
transaction that only publishes, such as a `publish`, has nothing to flush, so it does not wait
for the disk while it holds the lock.

So:

- publish from the transactions that write the change, not from new ones;
- put several messages in one transaction, rather than calling `publish` several times;
- never publish from a path that only reads: its transaction would get a transaction id and take
  the lock.

## The payload on Postgres

The app has one Postgres channel, `bus.channel` (`rwfw_bus` by default). The message's channel goes
inside the payload, so Postgres's limit of 63 bytes applies to that one name, and subscribing runs
no LISTEN. Two apps, or two environments, on one database need a `bus.channel` each; on separate
databases the default does.

The payload is a JSON object, in a stable format, so a trigger or another service can publish:

```json
{"c":"orders.42","i":"42","o":"req-1_A"}
```

`c` is the channel, `i` the id, and `o` the origin, when there is one. The bus writes it without
spaces, with UTF-8 as it is. Nothing in it changes from one send to the next, so identical messages
of a transaction fold.

A trigger that tells the app about each order it writes:

```sql
CREATE FUNCTION orders_notify() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('rwfw_bus', json_build_object('c', 'orders.' || NEW.id, 'i', NEW.id::text)::text);
  RETURN NEW;
END $$;
CREATE TRIGGER orders_notify AFTER INSERT OR UPDATE ON orders
    FOR EACH ROW EXECUTE FUNCTION orders_notify();
```

Use the app's `bus.channel` in place of `'rwfw_bus'`. The trigger runs in the transaction of the
write, so its message goes out at that commit too.

What arrives on the channel:

- The bus's own channels (`rwfw.bus.*`) come first. The bus consumes its own ping and its own test
  marker, and drops those of other instances without a word.
- On the other channels, only `c` is checked, with the rules of a publish.
- `i` is taken as it comes, up to Postgres's own limit, so that a later RWFW with a larger limit
  does not lose messages while both versions run. A missing `i` is an empty id, and a JSON number
  is taken as its text.
- An `o` out of format is dropped, and the message arrives without an origin.
- Other keys are ignored.
- A payload that is not a JSON object, or has no valid `c`, is dropped with a warning, at most one
  a minute, so a trigger with a mistake shows in the log.
- A payload whose bytes are not UTF-8, which a `SQL_ASCII` database lets a trigger send, is
  dropped with a warning.

Only payloads identical byte for byte fold. `json_build_object` writes spaces
(`{"c" : "orders.42", "i" : "42"}`), so a trigger and the app that publish the same channel and id
in one transaction deliver twice, which a hint may do.

## How the Postgres driver listens

The listener is one connection, in a pool of its own:

- It is made with the connection options of the app's pool, so it acts as the runtime role (`rwfw
  docs tenancy`) and takes no place from the requests. With `bus.listen_url`, it connects there
  ([PgBouncer and read replicas](#pgbouncer-and-read-replicas)).
- It shows in `pg_stat_activity` as `application_name = 'rwfw_bus'`.
- It opens on the first subscription. An app that never subscribes never opens it.
- Before its LISTEN, and on each reconnection, it sets its session: TCP keepalive (after 30 s idle,
  every 10 s, 3 probes), `tcp_user_timeout` of 60 s on Postgres 12 or later, and no
  `idle_session_timeout` on Postgres 14 or later. It sends nothing after its LISTEN, so the server
  must not end it as idle; and a half-open connection ends in about a minute, rather than in the
  15 minutes or so of TCP's defaults, so it does not hold the server's queue.

The bus is starting, listening or out. Listening means that the LISTEN holds and that a ping the
app published through its own pool came back: the whole way works, from what the app publishes to
the listener. `state.bus.is_listening()` says whether it is; the memory driver always is, until it
is closed.

- Every `bus.heartbeat_secs` (30 by default), the bus publishes a ping on `rwfw.bus.ping`
  through the app's pool, with the instance's id and a number, and reads
  `pg_notification_queue_usage()` in the same statement. While starting, it pings every second
  until one comes back. Other instances drop the ping, and it reaches no subscription.
- A ping that does not come back within `heartbeat_secs` rebuilds the listener. This catches a
  half-open connection, which sqlx does not notice.
- The ping waits for a connection of the app's pool for up to half of `heartbeat_secs`. When it
  gets none, or its statement fails, the round is skipped and nothing is rebuilt: the trouble is
  the pool's, not the listener's. Three skipped rounds in a row give a warning.
- When sqlx reconnects on its own, it runs the LISTEN again. The bus goes back to starting, pings,
  and listens when the ping comes back.
- An error of the listener, or a ping that did not come back, puts the bus out. It throws the
  listener and its pool away and builds new ones, waiting 1 s between attempts, then twice as
  long each time, up to 30 s.
- A new listener whose first ping does not come back within `heartbeat_secs` has never heard the
  app. That is what happens behind a transaction-mode PgBouncer without `bus.listen_url`, where
  each new LISTEN makes things worse. So the bus stops: it stays out, logs an `error`, and tries
  again every 10 minutes.

Each entry into listening sends one gap to every subscription whose `subscribe` has returned, those
made during the outage too. A `subscribe` still waiting gets none: it returns now, and its caller
reads the state after. The entry into listening and the gap happen under the same lock, so no
message slips between them.
A failed attempt sends nothing, so an outage gives one gap, when the bus hears again. A gap at the
moment of the drop would be read too early: what commits before the LISTEN is back would be lost
with no second gap.

## PgBouncer and read replicas

`pg_notify` is a plain statement, and it goes through any pooler. LISTEN needs a session of its
own on the primary: a read replica refuses it, and a PgBouncer in transaction mode does not keep
it.

Behind a transaction-mode PgBouncer, `bus.listen_url` is required. RWFW cannot tell that a
PgBouncer is there before the first LISTEN. Without it, the LISTEN stays on a server connection
that PgBouncer then lends to other clients. That connection sends notifications to whoever holds
it, and the sqlx of those clients fails with "unexpected message" in the middle of a request.

The bus stops at the first ping that does not come back ([How the Postgres driver
listens](#how-the-postgres-driver-listens)), but the LISTEN it left goes only when PgBouncer
recycles that server connection. To clean it at once, either:

- connect to PgBouncer's admin console (the `pgbouncer` database) and run `RECONNECT;`, or
  `RECONNECT app;` for one database. PgBouncer closes each server connection once it is released,
  and the new ones come without the LISTEN;
- or set `server_reset_query_always = 1` in `pgbouncer.ini`. PgBouncer then runs
  `server_reset_query` (by default `DISCARD ALL`, which includes `UNLISTEN *`) in transaction mode
  too, each time it takes a server connection back.

### `bus.listen_url`

```yaml
database:
  url: "postgres://app:secret@pgbouncer:6432/app"
  runtime_role: app_runtime
bus:
  listen_url: "postgres://app:secret@db-primary:5432/app"
```

The listener alone connects there, and acts as the app's `runtime_role`, if the app has one.
Everything else, the heartbeat's ping included, goes through `database.url`. In production the
URL can come from the environment, as any key: `RWFW__BUS__LISTEN_URL`.

When `listen_url` is set, the boot proves it from end to end:

1. it opens a connection through `listen_url` and runs LISTEN on a channel of its own;
2. it publishes a random value through the app's pool;
3. it waits up to 5 s for the value.

A read replica refuses the LISTEN, and another server or another database does not hear the
value. The boot stops in both cases:

- "bus.listen_url cannot LISTEN: <the error of Postgres>; point it at the primary, not a read
  replica";
- "bus.listen_url does not hear what the app publishes: a probe sent through database.url (server
  10.0.0.5, database `app`) did not reach bus.listen_url (server 10.0.0.9, database `app`) in 5s;
  point both at the same primary".

A URL that does not parse, or a server that does not answer, stops it too ("bus.listen_url is not
valid: ..", "bus.listen_url cannot connect: .."). The probe is the only connection the bus opens at
the boot. On SQLite, `listen_url` stops the boot with "bus.listen_url needs the Postgres driver".

## Security

Any role of the database may LISTEN and call `pg_notify`, with no grant. The runtime role, and
every other role on the same database, reads every message and may forge any. A notification does
not pass through row-level security. Separate databases do not see each other's.

- Ids, of a tenant, a user or a record, may go in the channel and in the id. Every role of the
  database sees them, but they are not secrets. Content, personal data and secrets never go.
- When ids repeat across tenants, put the tenant in the channel: `t:9.orders.42`. Without it, a
  page of another tenant refreshes for nothing. It sees nothing more, because it reads again with
  its own scope (`rwfw docs tenancy`).
- A received id and origin are text from outside. Escape them when they go into HTML, or parse
  them, as the blog's stream parses the id as a number and skips one that is not a post's. A
  received id is not held to the limits of a publish: it may be longer than 200 bytes and hold any
  character. A received origin is always ASCII letters, digits, `_` and `-`.
- `TurboStream::render` escapes its `target` and its `method`. The HTML inside goes as it is.
- The bus carries no tenant and no user, and it does not check who subscribes. A handler subscribes
  only to the channels its user may see.

## Configuration

The section is optional, and each key has a default:

```yaml
bus:
  driver: auto             # auto | postgres | memory
  channel: rwfw_bus        # the Postgres channel: [a-z0-9_], up to 63 bytes
  listen_url: ~            # the primary, for the LISTEN alone, behind a PgBouncer
  heartbeat_secs: 30
  buffer: 256              # messages a subscription holds before a gap
  refresh_jitter_ms: 5000  # the most a page waits before the refresh of a gap
```

| Key | Default | What it is |
|---|---|---|
| `driver` | `auto` | `auto` takes the database's driver: `postgres` on Postgres, `memory` on SQLite. |
| `channel` | `rwfw_bus` | The one Postgres channel the app's messages go on: lower-case letters, digits and `_`, up to 63 bytes. |
| `listen_url` | none | A URL for the listener alone, straight to the primary. |
| `heartbeat_secs` | `30` | How often the bus checks that it hears itself, and how long a ping may take to come back. At least 1. |
| `buffer` | `256` | The messages a subscription holds unread before the next one becomes a gap. At least 1. |
| `refresh_jitter_ms` | `5000` | The most `state.bus.refresh_delay()` returns. `0` is no wait, and the test app uses `0`. |

`AppConfig::bus()` reads the section and returns a `Result`. An absent section is the defaults. A
section that does not read, such as a number that is not one or a key with a typo, is an error
that names the key; it does not fall back to the defaults. The boot stops on:

- a section that does not read: "config `bus` is invalid: `buffer`: invalid type: string "abc",
  ..";
- `memory` with Postgres, or `postgres` with SQLite ([The two drivers](#the-two-drivers));
- an invalid channel: "bus.channel `Orders` is not a valid Postgres channel: use lower-case
  letters, digits and `_`, up to 63 bytes";
- a zero: "bus.heartbeat_secs must be at least 1", and "bus.buffer must be at least 1";
- a `listen_url` without Postgres, or one that fails the probe ([`bus.listen_url`](#buslisten_url)).

## Logs

Everything the bus logs has the target `rwfw::bus`. `logging.level: "info,rwfw::bus=debug"` shows
its `debug` lines too.

- `warn`, once per outage: "the bus listener lost its connection; subscribers get a gap when it
  listens again".
- `warn`, once per outage, when connecting is what failed first: "the bus listener could not
  connect: <error>".
- `warn`, each time a ping is late: "the bus heartbeat did not come back in 30s; rebuilding the
  listener".
- `error`, when a new listener does not hear its first ping: "the bus listener did not hear its own
  ping: it may sit behind a transaction-mode pooler, where LISTEN breaks other clients'
  connections; set bus.listen_url to the primary (docs/BUS.md). Retrying in 10 minutes".
- `warn`, after three skipped rounds in a row: "the bus heartbeat could not get a connection from
  the app's pool 3 times in a row".
- `warn`, once per outage, when a `subscribe` waited in vain: "the bus is not listening after 5s;
  subscriptions get a gap when it is".
- `warn`, at each heartbeat while the queue is more than half full: "the Postgres notification
  queue is 62% full; a session that ran LISTEN may be stuck in a long transaction or not reading".
- `warn`, at most one a minute for both: "ignored a message on `rwfw_bus` with an invalid channel
  `x`", and "ignored a message on `rwfw_bus` that is not a bus payload (a JSON object with `c`)".
- `warn`: "a bus message could not be decoded and was dropped: <panic>".
- `warn`, when the task that reads the listener ends on its own: "the bus listener stopped;
  rebuilding it".
- `error`, when a request's commit fails on a full queue: the text in [A full notification
  queue](#a-full-notification-queue).
- `debug`, the detail behind a warning: "the bus listener failed: <error>", and "the bus heartbeat
  could not publish: <error>".

## Tests

`app.bus()` gives the app's bus in a test: a `TestBus` that records what the bus delivers from that
moment on.

```rust
use mod_blog::POSTS_CHANNEL;
use rwfw_core::testing::TestApp;

const BODY: &str = "A body long enough to pass validation.";

#[rwfw_macros::test]
async fn a_new_post_goes_on_the_bus(app: TestApp) {
    let bus = app.bus().await; // records from here on
    app.sign_in_admin().await;
    app.post("/blog/posts")
        .form(&[("title", "Live Post"), ("body", BODY)])
        .await
        .assert_status(303);

    let message = bus.wait_for(POSTS_CHANNEL).await; // up to 5 s
    let id: i32 = message.id().parse().unwrap();
    app.assert_database_has("blog_posts", serde_json::json!({ "id": id })).await;

    bus.settle().await; // everything committed so far has arrived
    bus.assert_delivered(POSTS_CHANNEL)
        .assert_not_delivered("blog.comments");
}
```

- `bus.wait_for(channel).await` waits up to 5 s for a message on the channel and returns the first
  one. It fails the test with what did arrive: "no bus message on `orders.42` in 5s; delivered:
  `blog.posts` ("1")".
- `bus.assert_delivered(channel)` fails unless a message on the channel was recorded. A message
  that comes through Postgres may still be on its way when the request returns: `wait_for` or
  `settle` first.
- `bus.settle().await` waits until everything committed so far has reached the recorder and the
  subscriptions. It publishes a marker through the app's pool, on the reserved channel
  `rwfw.bus.settle`, and waits for it; since the order is the commits', what committed before has
  arrived. It does not cover what a consumer, such as a handler of SSE, does after it receives. It
  fails the test, with the state of the bus, when the bus does not listen within 5 s or the marker
  does not come back within 5 s more. The marker reaches no subscription and is not recorded.
- `bus.assert_not_delivered(channel)` fails if a message on the channel was recorded. Call
  `settle` first, or a message on its way passes it.
- `bus.gap().await` sends a gap (`GapReason::Injected`) to every subscription of the app, as when
  the bus loses its connection.
- `bus.delivered()` is every message recorded so far, in the order delivered.
- `bus.app_bus()` is the app's `Bus` itself, to subscribe or publish from the test.

The asserts return `&TestBus`, so they chain. Besides:

- `app.bus()` records everything, with no limit, on the bus's own way to the subscriptions. On
  Postgres it opens the listener, in the tests that call it only: one connection more, besides the
  4 + 4 + 2 of the test app (the app's pool, the requests' pool and `app.db()`). It fails the test
  unless the bus listens within 5 s.
- It needs an app built by `RwfwApp::build`; otherwise it fails with "the app has no bus: its
  router did not come from RwfwApp::build".
- The test app sets `bus.refresh_jitter_ms` to 0, so a stream's refresh does not wait.
  `.config("bus.refresh_jitter_ms", ..)` on the builder changes it.
- When the test app ends, it closes the bus before it drops the database.

### Which tests stay on Postgres

A test uses the driver of its database: LISTEN/NOTIFY on Postgres, memory on SQLite. They do not
record the same things:

- On Postgres, `app.bus()` records what was delivered, after the commit; a rollback does not show.
- On SQLite it records at the publish, also a raw transaction's that rolls back afterwards, and a
  request's `ScopedDb` commits each statement on its own. `app.db()` may read before a raw
  transaction commits.
- The number of deliveries changes from one driver to the other, so the asserts do not count.

So a test that a rollback publishes nothing, a test that reads right after a `wait_for` on a
message from a raw transaction, and a test of two instances run on Postgres only. On SQLite they
return early:

```rust
#[rwfw_macros::test]
async fn a_refused_payment_tells_nobody(app: TestApp) {
    if app.db().get_database_backend() != sea_orm::DatabaseBackend::Postgres {
        return;
    }
    let bus = app.bus().await;
    // ...
}
```

`RWFW_TEST_DATABASE_URL` or `database.url` in `config/test.yaml` picks the server (`rwfw docs
testing`).

### Two instances

`app.another_instance(build_router).await` starts another instance of the same app on the same
database:

```rust
#[rwfw_macros::test]
async fn a_post_on_one_instance_reaches_the_other(app: TestApp) {
    if app.db().get_database_backend() != sea_orm::DatabaseBackend::Postgres {
        return;
    }
    let other = app.another_instance(myapp::build_router).await;
    let bus = app.bus().await;
    other.sign_in_admin().await;
    other
        .post("/blog/posts")
        .form(&[("title", "From the other one"), ("body", BODY)])
        .await
        .assert_status(303);
    bus.wait_for("blog.posts").await;
}
```

- It shares the clock and the factories' sequences with the first instance, so it does not make
  `user1@example.test` again. It has its own bus, its own cookies and its own pools, so
  `other.bus()` records what reaches it.
- `build_router` is any `async fn(AppConfig) -> anyhow::Result<Router>`, given the first
  instance's config. A closure can change a key, such as `bus.channel` for an app that must not
  hear the first:

  ```rust
  let other = app
      .another_instance(async |config: AppConfig| {
          myapp::build_router(config.with_override("bus.channel", "rwfw_bus_two")?).await
      })
      .await;
  ```

- The database goes when the last instance ends.
- On SQLite each instance has a memory bus of its own, and a message does not cross from one to
  the other. The tests of what crosses run on Postgres.

## The job queue's notices

The job queue (`docs/JOBS.md`) wakes its workers through the bus: an enqueue publishes `rwfw.jobs`, with
the queue as the id, in the enqueuing transaction, so a worker wakes at the commit. A worker that misses
a notice finds the job at its next poll. The channel is the framework's; an app does not subscribe to it.

A job that reports progress publishes like a handler: `ctx.state().bus.publish(..)`, or
`publish_in(ctx.db(), ..)` to send it with the job's completion. The `demo.export` job of the dogfood app
publishes `demo.export` with `<job id>-<percent>` as it goes.

## From `state.broadcaster`

`AppState.broadcaster` was removed in 0.1.0-alpha.20 (UPGRADING). Move to the bus with the pattern of
[Live pages over SSE](#live-pages-over-sse): publish the channel and the id, and render on the viewer's
connection.

## What it does not cover

- No replay. What was published while a subscriber was away is gone, and the gap or the refresh
  stands in for it.
- Subscriptions by exact name only: no prefix and no wildcard.
- No tenant or user in the bus ([Security](#security)).
- No Redis or other broker.
