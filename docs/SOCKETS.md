# Sockets for devices

A route of the app can open a WebSocket for a client outside the browser: a desktop, an agent, a
device. The route authenticates the client with its own extractor, as a
[`streams::Data`](STREAMS.md#outside-the-browser-streamsdata) route does, and three things pass
over the connection:

1. **Server to client:** a notice for each message on the socket's channels, plus `resync`, `tick`
   and `stop`. The bus still carries only a channel and an id; the client fetches the content with
   a call.
2. **Client to server:** named calls, which the route registers with `.on(..)`. Each has a `ref`
   and a reply, and runs as a request does: with a scope, a transaction and a fresh check of the
   credential. A call's error comes back as its reply, and the connection stays open.
3. **Presence:** with `.presence(channels)`, the connection's key (`device:7`) stays online in the
   `rwfw_presence` table while the connection lives, and the channels hear when the key comes and
   goes. A page that listens to them refreshes and reads `state.streams.online(&db, key)`.

```rust
use rwfw_core::{channel, streams};
use rwfw_core::streams::Call;

/// GET /api/wired/socket: the device's socket.
pub async fn socket(device: DeviceAuth, socket: streams::Socket) -> Result<Response, AppError> {
    let id = device.id;
    Ok(socket
        .channels([channel!("wired.devices.{id}", id)?])
        .key(format!("device:{id}"))
        .user(device.user_id)
        .presence([channel!("wired.workspaces.{ws}", ws = device.workspace_id)?])
        .with(device)
        .on("wired.hello", hello)
        .on("wired.pending", pending)
        .on("wired.done", done)
        .recheck(move |state| async move {
            DeviceRepository::new(state.db.clone()).is_active(id).await
        })
        .response())
}

async fn done(call: Call<DeviceAuth>, done: Done) -> Result<(), AppError> {
    // The call's ScopedDb: rwfw commits it when the handler returns Ok.
    TaskRepository::new(call.db()).finish(call.who().id, done.task_id).await
}
```

The pages stay on SSE (`<x-stream>`): nothing changes for them.

## When to use it

| The client | Use |
|---|---|
| A page of the app | `<x-stream>` ([STREAMS.md](STREAMS.md)) |
| A client that only hears "this changed" and fetches over HTTP | `streams::Data`, SSE behind the route's authentication |
| A client that also calls the server many times, wants one connection for both, or must show as online | `streams::Socket` |

The socket is for a fleet of clients the app trusts by a token: a desktop that runs tasks, an agent
on a machine. It is not a channel between browsers, and it has no rooms, no broadcast from the
client and no binary frames.

## The route

`streams::Socket` is an extractor. It reads the upgrade, `?since=`, the client's address, the
session's cookie when there is one, and the origin. Without an upgrade the request gets the
rejection of axum's `WebSocketUpgrade` (400 or 426). The route authenticates first, with its own
extractor, so its 401 is an HTTP answer before the upgrade.

```rust
socket
    .channels(names)                    // ChannelNames from channel!, of declared patterns
    .key("device:7")                    // required: the slots, the rate, the presence, recheck_key, the log
    .user(user_id)                      // optional: recheck_user, the calls' default scope, and the block of the account
    .scope(scope)                       // optional: the calls' scope
    .presence(channels)                 // optional: the key's presence
    .with(identity)                     // optional, before the first .on: call.who()
    .on("wired.hello", handler)         // the calls this connection may make
    .recheck(|state| async { .. })      // or .no_recheck(): required, as on Data
    .response()                         // 101, or 403 for the origin, or 500 for a mistake of the route
```

- The channels are `ChannelName`s from `channel!`, of declared patterns; `rules::nobody` will do,
  since the route's authentication decides. A socket of calls only needs no channel.
- **The check is not optional.** `.response()` exists only after `.recheck(f)` or `.no_recheck()`.
  `f` answers as on `Data`: `Ok(false)` or a 4xx stops the socket with `denied`, another error keeps
  it and asks again later.
- **`.with` comes before the first `.on`.** The type, `SocketStream<I, C, R>`, has `.with` only
  while no call is registered, because a later `.with` would change the identity of the handlers
  already kept.
- A handler is a function, `async fn x(call: Call<I>, data: T)`. A closure without annotations does
  not infer `T`.

**Refusals before the upgrade.** They take no slot.

| Case | Answer |
|---|---|
| `Sec-Fetch-Site` other than `same-origin`, or an `Origin` of another host | 403, with the log line of `Data` |
| A `Cookie` with neither `Origin` nor `Sec-Fetch-Site` | 403, "a cookie without Origin" in the log |
| No `.key`, or a key over 190 bytes or with a control character | 500 |
| No channel and no call; a channel no declared pattern matches | 500 |
| A call name registered twice, starting with `rwfw.`, or outside `[a-z0-9_.:-]{1,100}` | 500 |
| `.presence` while the `rwfw_presence` table is missing | 500, `the rwfw_presence table is missing: run the app's migrate command` |

A conformant browser always sends `Origin` in the handshake, and a native client with a Bearer
token sends no cookie: the cookie rule closes cross-site WebSocket hijacking even behind a proxy
that drops the `Origin`. A 500 is a mistake of the route: the log says which (`a socket …`), and
the client sees only the status. Over `streams.max_channels` the list is cut, as on `Data`.

**A session's socket.** When the request carries a session's cookie, the socket keeps the session,
as a page does: the checks confirm the session still belongs to the same user, and the sign-out
stops the socket with `signed_out`.

## The protocol

Each frame is text with one JSON object. A binary frame closes the socket with `invalid`.

**Server to client:**

| Frame | When |
|---|---|
| `{"t":"open","v":1,"at":1734700000000}` | First, once the socket listens on the bus. `at` is the instant in ms, as an SSE event's `id`, or `null` when the instance cannot say it is up to date |
| `{"t":"message","channel":"wired.devices.7","id":"981","at":…}` | Each message of the channels, at once. `id` is the message's text on the bus |
| `{"t":"resync","at":…}` | On an opening whose `since` is behind or unknown, and when a gap of the bus closes |
| `{"t":"tick","at":…}` | Every `streams.tick_secs` (15) |
| `{"t":"reply","ref":7,"data":…}` | A call's success: what the handler returned, `null` for `()` |
| `{"t":"reply","ref":7,"status":422,"error":"…",…}` | A call's error: the body of the error's HTTP answer, with `retry` in ms when there is one |
| `{"t":"stop","reason":"denied"}` | Before the Close, with `retry` in ms for `full` and `renew` |

`at: null` means "no guarantee": the instance is in a gap of the bus, and the `resync` comes when
it closes. The `stop` frame is what the client acts on; the Close code is a fallback, since a proxy
may rewrite the Close.

**Client to server:**

| Frame | What |
|---|---|
| `{"t":"ping"}` | The client's sign of life, at least every `tick_secs`. No answer |
| `{"call":"wired.hello","ref":7,"data":{…}}` | A call. `ref` is required, an integer from 1 to 2^53 − 1 the client picks. `data` is optional, `null` by default |

**The sign of life.** Only the client's text counts, a `ping` or a call. Without either for
`2 × tick_secs + min(5 s, tick_secs)` (35 s by default), the connection is taken as dead and ends
without a frame. The server sends a protocol Ping every `tick_secs`, on a timer of its own, to keep
NATs and proxies awake; the Pong does not count as a sign of life, because a proxy may answer the
Ping for the client.

**Limits.** A message is up to `streams.socket_max_message_bytes` (16 KiB); above it the socket
closes with 1009. Invalid UTF-8 closes with 1007. There is no `permessage-deflate` and no
subprotocol: the version is in the `open`.

A frame that is not JSON, a call without `ref`, or an unknown `t` is a bug of the client and
closes with `invalid`. A call the server refuses gets an error reply, and the connection stays.

## Stops and close codes

| `reason` | Code | When | `retry` | The client |
|---|---|---|---|---|
| `invalid` | 4000 | A malformed or binary frame, a call without `ref`, an unknown `t` | — | Does not reconnect: it is a bug; log it |
| `signed_out` | 4001 | The cookie's session signed out or changed user | — | Not without a new credential |
| `denied` | 4003 | The check said no | — | Not without a new credential |
| `slow` | 4008 | A frame waited more than `streams.socket_write_secs` (10) to go out | — | Reconnects with a wait |
| `full` | 4029 | The instance has no slot | 60 to 300 s | Reconnects after `retry` |
| `full` | 4029 | The key opened too often | 1 to 5 s | Reconnects after `retry` |
| `renew` | 4012 | The maximum lifetime, the shutdown, or a subscription that failed | 1 to 10 s | Reconnects after `retry` |
| (none) | 1009 / 1007 / 1006 | A message too large, invalid UTF-8, a dropped or dead connection | — | Reconnects with a wait |

After its Close the server waits up to 2 s for the client's before it lets the TCP connection go,
so an immediate reset does not lose the `stop`.

**The wait between reconnections** is the one of `stream.js`: 1 s, doubling up to 30 s, ±30%, and
back to 1 s after 60 s connected.

## Calls

```rust
async fn hello(call: Call<DeviceAuth>, hello: Hello) -> Result<HelloReply, AppError>
```

- **The signature**: `Fn(Call<I>, T) -> Future<Output = Result<O, AppError>>`, with
  `T: DeserializeOwned` and `O: Serialize`. `()` as `T` takes a missing or `null` `data`; `()` as
  `O` answers `null`.
- **`Call<I>`** goes by value (an `Arc` inside): `state()`, `who() -> &I`, `user()`, `key()`,
  `db() -> &ScopedDb`, `scope()` and `presence()`.
- **As a request.** `call.db()` is the call's `ScopedDb`, with the builder's scope (`.scope(..)`,
  else `Scope::new().user(id)` with `.user`, else `Scope::new()`). On Postgres the transaction opens
  at the first statement, and rwfw commits it when the handler returns `Ok` and rolls it back on an
  error or a panic, as a job's `ctx.db()`; `state.dispatch(call.db(), ..)`, `enqueue_in` and
  `publish_in` go with it. On SQLite, as in a request, each statement commits on its own
  ([TENANCY.md](TENANCY.md#sqlite)). A handler that needs another scope opens its own:
  `call.scope().clone().tenant(..).begin(&call.state().db)`.
- **One at a time.** The calls of a connection run one by one, in their order, on a task of their
  own; the reading, the notices and the ticks do not wait for them.
- **Authorization.** Only the calls the route registered for this connection run. The handler gets
  the authenticated identity in `call.who()` and checks what depends on the data: a task id from
  the client is the device's only if the query says so.

**What refuses a call**:

| Case | `status` | Body |
|---|---|---|
| A name the route did not register | 404 | `{"error":"unknown call"}` |
| `data` that does not deserialize | 422 | `{"error":"invalid data","field":"workspace.id","kind":"type"}`; `kind` is `type`, `missing`, `unknown` or `syntax`. Neither the value nor serde's message reaches the client or the log |
| The queue full (`streams.socket_queue`, 16 calls, or 128 KiB), the instance's calls in flight at `streams.socket_calls_in_flight` (32) | 503 | `{"error":"busy"}` |
| The connection closing | 503 | `{"error":"closing"}` |
| Over the key's rate, `streams.socket_calls_per_minute` (120) with bursts of 20 | 429 | `{"error":"too many calls","retry":ms}` |
| The check before the call said no | 403 | `{"error":"revoked"}`, then `stop` `denied` |
| The check before the call failed | 503 | `{"error":"recheck failed"}`; the handler does not run |
| The handler past `streams.socket_call_secs` (30) | 504 | `{"error":"timeout"}`: **the result is unknown** |
| A reply over `streams.socket_max_reply_bytes` (256 KiB) | 500 | `{"error":"reply too large"}`; the call's work is rolled back |
| The handler's `AppError` | its status | its HTTP body; a 5xx says `Internal server error` |
| A panic in the handler | 500 | `Internal server error`, the panic in the log once a minute per call |

The rate is the key's, on the instance: many connections of one key do not add up. The instance's
limit keeps a burst of calls from taking every connection of the database pool.

**The check before a call.** When the connection's last check is older than
`streams.socket_call_recheck_secs` (5; 0 checks every call), `.recheck` runs again before the
handler, with a 5 s deadline. A revoked device so gets at most 5 s of calls, even while the bus is
in a gap.

**The deadline does not cancel.** Past `socket_call_secs` the client gets the 504, and the handler
**runs on** to its end; rwfw commits or rolls back its `ScopedDb` then. The next call waits for it,
so the order holds.

**The end of a connection** (`renew`, `denied`, `slow`, the shutdown): the reading stops; the
queued calls get 503 `closing`; the call in flight has `streams.socket_drain_secs` (5) to finish,
and its reply goes out before the `stop`. Past that it runs on without a reply.

**A panic.** As in an HTTP route, `panic = "abort"` in the app's profile takes the process down.

### Idempotency and the unknown result

Every call gets a reply unless the connection drops. With no reply, or a 504, the client does not
know whether the call ran: it sends it again, with the same data, after it reconnects. So a call
that writes is idempotent by the id of its own data:

```rust
/// `wired.done`: the task is done. A second `done` of the same task answers the same.
async fn done(call: Call<DeviceAuth>, done: Done) -> Result<(), AppError> {
    let (device, task) = (call.who().id, done.task_id);
    let now = Sql::now();
    let changed = sql!(
        "UPDATE wired_tasks SET done_at = {now}
         WHERE id = {task} AND device_id = {device} AND done_at IS NULL"
    )
    .execute(call.db())
    .await?;
    if changed == 0 && !TaskRepository::new(call.db()).is_done(device, task).await? {
        return Err(AppError::NotFound("no such task".into()));
    }
    Ok(())
}
```

## Presence

`.presence(channels)` keeps the key online while the connection lives, and tells `channels`, with
a message whose id is empty, when it comes and goes. The page that listens refreshes and reads the
table again; the notice never carries the key, so the `NOTIFY` does not expose ids.

```rust
let online = state.streams.online(&db, "device:7").await?;              // counts the grace: for a page
let connected = state.streams.connected(&db, "device:7").await?;        // a connection not closing: for "delivered"
let keys = state.streams.online_keys(&db, ["device:7", "device:9"]).await?; // HashSet<String>, one query
```

They take the pool, a `ScopedDb` or a transaction. **None is an ack**: `connected` is still true
for a dead connection the sign of life has not caught yet, up to 35 s.

**How it works.** Each instance has a presence actor, the owner of its rows. A connection only
touches a set in memory: it enters with its `open` and leaves by a guard's `Drop`, however it
ends. The actor writes the set in rounds, every `presence_ttl_secs / 3` and 100 ms after an entry
or a departure:

1. the entries, with a notice on each channel (one per channel per round: a deploy of a thousand
   devices of one workspace is one notice);
2. the renewal of the rows still in the set; a row another instance swept during an outage comes
   back, with a notice;
3. the channels that changed, which tells the old channels and the new ones;
4. the departures: the row is `closing` and lives `presence_grace_secs` more, with no notice;
5. the sweep: the expired rows go, and each channel of a key left with no live row gets a notice.

Each step is a transaction with `publish_in`: the notice goes with the write, or neither does. The
"now" of each statement is the database's, so an instance with a wrong clock does not sweep the
others' rows. A round that fails tries again in 2 to 5 s; the connections stay open, and presence
never delays an `open`. A row lives at most 1.2 × `streams.max_lifetime_secs`, whatever the
renewals.

| Situation | Result |
|---|---|
| A reconnection within the grace (the maximum lifetime, a deploy, a network change) | Does not blink |
| A clean close | Offline within `grace + ttl/3` (35 s) |
| A dead connection that never closed | The sign of life catches it within 35 s, plus the grace: about 70 s |
| An instance that falls | Its rows expire with the TTL and another instance sweeps them: up to 80 s |
| The database out for longer than the TTL | The rows expire and are swept; when it comes back, the rounds write the live connections again, with notices |

The reads never count an expired row, so `online` is right even before a sweep. What may wait is
the notice: an instance sweeps only once its actor runs, which starts with its first connection
with presence; every web instance also sweeps once at boot. An app whose only instance falls with
no device coming back sweeps when it restarts, and until then a page learns "offline" on its next
read, not live.

**Changing the channels.** A device may say in a call which workspace it is in:

```rust
async fn hello(call: Call<DeviceAuth>, hello: Hello) -> Result<(), AppError> {
    let ws = WorkspaceRepository::new(call.db()).of_device(call.who().id, hello.workspace).await?;
    call.presence().channels([channel!("wired.workspaces.{ws}", ws)?]).await
}
```

The channel comes from the database, never from the call's `data`; rwfw checks only that a declared
pattern matches it. On a socket without `.presence` it is a 500.

**On `streams::Data`.** `.presence(channels)` works there too, with the key of `.key(..)`; without
a key it is a 500.

**The key** is global to the app, not to a tenant: use the device's UUID. Presence keeps no state
of the device (busy, version: that is the app's data), has no list of who is on a channel, and is
not for people on pages.

**The table.** `rwfw_presence` comes with `migrate`. An app that does not use presence keeps it
empty; `/health` shows `streams.presence` with the instance's connections, whether the table is
there, and whether the last round failed. While the table is missing, a route with `.presence`
answers 500 and looks for it again, every 5 s at most: a `migrate` that runs after the instance
started takes effect at the client's next attempt, with no restart.

## Sending to a device

Nothing new in the API: write the row and publish in the same transaction, then ask `connected`.

```rust
// in the transaction that creates the task
let task = repo.create_task(&db, ..).await?;
state.bus.publish_in(&db, Message::new(channel!("wired.devices.{id}", id = device_id)?, task.id)).await?;
let connected = state.streams.connected(&db, &format!("device:{device_id}")).await?;
// answer { task_id, connected } to whoever asked; the task is in the table either way
```

The device's socket, on any instance, gets `{"t":"message","channel":"wired.devices.7","id":"981"}`.
The row is what delivers; the message is a hint, as everywhere on the bus.

**What is pending, on every opening.** The socket listens on its channels before its `open`, so
from then on nothing is lost without a `resync`:

1. On the `open`, and on each `resync`, the client calls `wired.pending`.
2. On a `message`, the client calls `wired.pending` once, after 200 ms to gather a burst, not once
   per message, which would hit the rate.
3. A task created between the subscription and the read comes in the list and as a notice, and the
   order of `message` and `reply` is not guaranteed: the client dedupes by the task's id and its
   state in the list.
4. With `at: null`, the client may call `wired.pending` on each `tick` until the `resync`.

## Revocation

In the transaction that revokes, call `streams::recheck_key(&state.bus, &db, "device:7")`. Every
instance with a connection of that key checks again within 2 s; `.recheck` answers `false`, and the
connection gets `stop` `denied` and closes with 4003. `streams::recheck_user` does the same for the
sockets with that `.user`.

The real window: up to 2 s after the notice while the bus listens; in a gap of the bus the periodic
check (`streams.recheck_secs`), and the check before each call, which keeps a revoked device's calls
to `socket_call_recheck_secs` (5 s).

## Slots, rate and NAT

- **Per key**, on the instance: `streams.socket_max_per_key` (2) connections, so the old one and the
  new one coexist on a reconnection. A third of the same key evicts the oldest **of that key**, never
  another key's or a page's: the newest wins.
- **The rate of opens** is the key's: bursts of 20, then 60 a minute; above it, `stop` `full` with a
  short `retry`.
- **The per-address limit does not apply** to a socket: many devices behind one NAT share an
  address and must not bar each other. The key's limits take its place.
- **The instance's ceiling**, `streams.max_total`, counts the sockets with the pages and data
  streams ([STREAMS.md](STREAMS.md#slots-rate-and-proxies)).

## Shutdown

On SIGTERM, after the bus closes, `process::serve`:

1. waits for the sockets: each sends `stop` `renew` with 4012, lets its call in flight answer (up to
   `streams.socket_drain_secs`), and leaves the presence set; the wait is `socket_drain_secs` + 2 s;
2. closes the instance's presence rows in one statement: they are `closing` and live the grace more.

The devices reconnect to another instance within the grace, and the pages do not blink.

## Behind a proxy

The socket is an HTTP/1.1 upgrade: the proxy must pass `Upgrade` and `Connection`, and its read
timeout must be above the tick ([DISTRIBUTION.md](DISTRIBUTION.md#sockets-behind-a-proxy)). The
server's Ping and the client's `ping` keep the connection busy. There is no WebSocket over HTTP/2.

## What not to log

The socket's own log lines carry the key, the instance, the address and counts, never the data of a
call nor its reply. In the app's and the proxy's logs, keep out the `Authorization` header, the
`Cookie`, and any token in the query string: a device's Bearer token is a password. Prefer the
header to `?token=`, which access logs keep.

## Configuration

```yaml
streams:
  socket_max_message_bytes: 16384   # 1 KiB to 16 MiB: a frame from the client
  socket_max_reply_bytes: 262144    # 1 KiB to 16 MiB: a call's reply
  socket_queue: 16                  # 1 to 1024 calls waiting per connection (and 128 KiB)
  socket_calls_per_minute: 120      # 1 to 100000 per key, bursts of 20
  socket_calls_in_flight: 32        # 1 to 10000 on the instance
  socket_call_secs: 30              # 1 to 300: then 504, and the handler runs on
  socket_call_recheck_secs: 5       # 0 to 300: the check before a call; 0 checks each one
  socket_drain_secs: 5              # 0 to 60: the call in flight at a stop
  socket_write_secs: 10             # 1 to 300: a frame that waits longer stops with slow
  socket_max_per_key: 2             # 1 to 100 connections of a key on the instance
  presence_ttl_secs: 60             # 15 to 3600
  presence_grace_secs: 15           # 0 to 600, under the TTL
```

## Testing

`app.socket(path)` serves the app and opens a real WebSocket; each read waits up to 5 s.
`app.streams()` runs the presence actor's rounds, which never start by themselves in a test.

```rust
#[rwfw_macros::test]
async fn a_device_says_hello_and_is_online(app: TestApp) {
    let token = create_device(&app).await;
    let mut socket = app
        .socket("/api/wired/socket")
        .header("authorization", &format!("Bearer {token}"))
        .open()
        .await;
    socket.assert_open().await;
    let reply: HelloReply = socket.call("wired.hello", json!({ "machine": "m1" })).await.unwrap();
    let error = socket.call::<Value>("wired.nope", json!(null)).await.unwrap_err();
    assert_eq!((error.status, error.error()), (404, "unknown call"));

    app.streams().sweep().await;                       // one round of the actor, now
    app.streams().assert_online("device:7").await;
    socket.close().await;
    app.streams().sweep().await;                       // the departure: closing, in the grace
    app.travel(chrono::Duration::seconds(16));
    app.streams().sweep().await;
    app.streams().assert_offline("device:7").await;
}
```

- `app.socket(path)` takes `.header(..)`, `.since(ms)`, `.session()` (the jar's cookie, with the
  app's `Origin`), `.open()`, and `.refused()` for an answer before the upgrade (`Refused { status,
  body }`).
- `TestSocket`: `assert_open`, `assert_message(channel)`, `assert_resync`, `assert_stop(reason)`,
  `assert_closed(code)` (1006 for a dropped connection), `call::<T>(name, data)` with a
  `CallError { status, body }`, `send_call` and `reply(ref)` for calls in flight, `ping`,
  `send_raw`, `next_frame`, `close` and `drop_connection`. A `tick` is skipped by the asserts.
- `app.streams()`: `sweep()` (`try_sweep()` for a round that fails), `assert_online(key)`,
  `assert_connected(key)`, `assert_offline(key)`. `app.travel(..)` moves the presence's "now"; the
  timers of the connection (Ping, sign of life, ticks) run on tokio's time and the harness's low
  floors (`streams.tick_secs` down to 1).
- Two instances on one database (`app.another_instance(..)`) share the clock; on SQLite each has a
  bus of its own, so tests across instances run on Postgres.

## A client in Rust

A reference, not a library: `tokio-tungstenite` (with its default features, and a TLS feature for
`wss://`) with a Bearer header, the `ping`, `pending` on the `open`, on each `resync` and after a
burst of messages, and the wait between reconnections.

```rust
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

async fn run(url: &str, token: &str) {
    let mut wait = Duration::from_secs(1);
    loop {
        let started = tokio::time::Instant::now();
        let stop = connect_once(url, token).await;
        if started.elapsed() > Duration::from_secs(60) {
            wait = Duration::from_secs(1);
        }
        let pause = match stop {
            Some(Stop::Never) => return, // invalid, denied, signed_out: a person must act
            Some(Stop::After(retry)) => retry,
            None => jitter(wait),
        };
        tokio::time::sleep(pause).await;
        wait = (wait * 2).min(Duration::from_secs(30));
    }
}

enum Stop {
    Never,
    After(Duration),
}

async fn connect_once(url: &str, token: &str) -> Option<Stop> {
    let mut request = url.into_client_request().ok()?;
    request.headers_mut().insert("authorization", format!("Bearer {token}").parse().ok()?);
    let (socket, _) = tokio_tungstenite::connect_async(request).await.ok()?;
    let (mut tx, mut rx) = socket.split();
    let mut ping = tokio::time::interval(Duration::from_secs(15));
    let mut next_ref = 1u64;
    let mut pending_at: Option<tokio::time::Instant> = None;
    loop {
        let gather = async {
            match pending_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = ping.tick() => tx.send(Message::text(r#"{"t":"ping"}"#)).await.ok()?,
            () = gather => {
                pending_at = None;
                let call = json!({ "call": "wired.pending", "ref": next_ref, "data": null });
                next_ref += 1;
                tx.send(Message::text(call.to_string())).await.ok()?;
            }
            frame = rx.next() => {
                let Message::Text(text) = frame?.ok()? else { continue };
                let frame: Value = serde_json::from_str(&text).ok()?;
                match frame["t"].as_str()? {
                    // Fetch what is pending; a burst of messages makes one call.
                    "open" | "resync" => pending_at = Some(tokio::time::Instant::now()),
                    "message" => {
                        pending_at.get_or_insert(tokio::time::Instant::now() + Duration::from_millis(200));
                    }
                    "reply" => handle_reply(&frame),
                    "stop" => {
                        return Some(match (frame["reason"].as_str()?, frame["retry"].as_u64()) {
                            ("invalid" | "denied" | "signed_out", _) => Stop::Never,
                            (_, Some(ms)) => Stop::After(Duration::from_millis(ms)),
                            _ => return None,
                        });
                    }
                    _ => {} // tick
                }
            }
        }
    }
}
```

`handle_reply` runs the tasks of a `wired.pending` reply and answers each with `wired.done`, which
is idempotent; `jitter` spreads the wait by ±30%.
