# Cache

Values with a time to live, shared by every instance of the app: the price a provider quotes, a document an
identity provider publishes, the result of a slow query. The cache lives in `state.cache` and needs nothing but
the app's database: on Postgres the entries go in the table `rwfw_cache`, which every replica reads; on SQLite,
in the memory of the process.

- One load per key in each instance: a hundred requests that miss at once run the load once.
- `.stale(d)` keeps serving the old value while one task reloads it, and while the source is down.
- `forget` after a change is safe against the load that started before it.
- The app never gets an error from the cache, only from its own load: a database that fails is a miss.

```rust
use rwfw_core::schedule::Units;

let price: Price = state
    .cache
    .remember("stripe:price:pro", 1.hours(), || async { stripe.price("pro").await })
    .await?;

let jwks: Jwks = state
    .cache
    .local()
    .remember("idp:jwks", 5.minutes(), || fetch_jwks(&http))
    .stale(1.hours())
    .await?;
```

## The API

`Cache` is in `state.cache`; `state.cache.local()` is the same type, kept in this instance's memory.

| method | does |
|---|---|
| `get::<T>(key)` | `Option<T>`: expired, absent, unreadable as `T`, or the database down is `None` |
| `put(key, &value, ttl)` | stores the value for `ttl` |
| `remember(key, ttl, \|\| async { .. })` | reads, or loads, stores and returns; `.stale(d)` and `.load_timeout(d)` before the `.await` |
| `forget(key)` | invalidates the key |
| `forget_prefix(prefix)` | deletes the keys that start with `prefix` |
| `for_tenant(&scope)` | a `Cache` whose keys are the tenant's of the `Scope` |
| `local()` | the cache in this instance's memory, with the same methods |

**The ttl is required** and goes up to `cache.max_ttl_secs` (30 days by default); a longer one is cut, with a
`debug` log. No entry lives forever: every row expires and is cleaned up.

## `remember`

`remember` takes a load that returns `Result<T, E>`, with `E: Into<anyhow::Error>`, and gives
`anyhow::Result<T>`, so `?` works in a handler and in a job.

**One load per key in each instance.** The tasks that ask for a key while it loads wait for that load and get
its value, or its error:

- the task that ran the load gets its own error; the ones that waited get a `cache::LoadFailed` with the
  message;
- it is one attempt per wave of requests, not one per task in a row;
- the load has a deadline, `.load_timeout(d)`, 30 s by default; past it, every waiting task gets an error;
- an `Err` stores nothing.

Across instances, each one may load once per expiry. The ttl a `remember` stores is the one given minus up to
10%, at random, so the instances that loaded together do not expire together (under a test's controlled clock
there is no randomness). Data that must be fetched once across every replica, because each call costs money,
belongs in a table of the app, not in the cache.

### `.stale(d)`

With `.stale(d)` the entry lives `ttl + d`. Without it, expired is absent.

- After the ttl, the first task of the instance reloads and waits for the load. The others get the old value
  at once.
- If the reload fails, the old value stays, the task that reloaded gets it too, with a `warn`, and nobody
  reloads for `min(ttl/10, 30 s)`. With the identity provider down, that is one attempt per interval, not one
  per request.

### `Option<T>`

`None` is a value like any other: `remember` stores it for the ttl, which makes a negative cache. For a shorter
ttl on `None`, use `get` and `put` by hand.

## Values

The values go as JSON (`serde_json`).

- A rolling deploy reads the value the previous version wrote: a new field comes from `#[serde(default)]`, a
  field that went away is ignored.
- A value that no longer reads as `T` is a miss (a `debug` log with the type, never the key), and `remember`
  writes over it. During a rolling deploy with incompatible types, the two versions overwrite each other until
  the deploy ends.
- A renamed field with `#[serde(default)]` reads as its default, without an error: a price of 0. **When a
  field changes its type or its meaning, change the key** (`"stripe:price:v2:pro"`).
- A value above `cache.max_value_kb` (1 MB by default) is not stored, with a `debug` log; `remember` returns it
  all the same.

## Keys

- From 1 to 200 bytes, a key is stored as it is. A longer one, or one that starts with `#`, is stored as `#`
  and the SHA-256 of the whole key. An empty key panics.
- `forget_prefix` finds only the keys stored as they are.
- A key belongs to the whole app by default. `for_tenant(&scope)` gives a cache whose keys are the tenant's
  (`docs/TENANCY.md`): two tenants never read each other's keys. Anything that depends on the tenant goes
  through `for_tenant`.
- `for_tenant` with a `Scope` without a tenant (a job without one, an admin context) panics, so the value
  does not fall into the app's space.

```rust
let cache = state.cache.for_tenant(&scope);
let plan: Plan = cache.remember("plan", 10.minutes(), || load_plan(&state.db, &scope)).await?;
```

## Invalidation

**`forget` after the commit.** In a handler that changes data in the request's transaction (`ScopedDb`), the
request commits in the layer, after the handler. A `forget` before that commit lets another request load the
old value again and keep it for the ttl. Commit first, then forget:

```rust
async fn update_plan(State(state): State<AppState>, db: ScopedDb, ..) -> Result<Redirect, AppError> {
    plans::update(&db, ..).await?;
    db.commit().await?;
    state.cache.for_tenant(db.scope()).forget("plan").await;
    ..
}
```

The load reads through `state.db`, never through the request's transaction, which may still roll back.

- **`forget` leaves a tombstone,** a short entry without a value, instead of deleting. The `put` of a
  `remember` writes only when its load started after the key's last write. A slow load that began before the
  `forget` does not write the old value back, which is the classic failure of cache-aside.
- In `memory` and in `local()`, `forget` marks the loads running for that key: they return their value to who
  asked, without storing it.
- **`forget_prefix` deletes without a tombstone:** a load running in another instance may write the old value
  back. A `put` by hand always writes.
- **Never in the caller's transaction.** The cache has its own pool ([below](#when-the-database-fails)). A
  `put` before a rollback stays: store after the commit.

## Drivers and `local()`

`cache.driver`:

- `database`: the table `rwfw_cache`, shared by the instances;
- `memory`: per instance, up to `cache.memory_mb` (64 MB by default);
- `auto`, the default: `database` on Postgres and `memory` on SQLite.

`local()` is always this instance's memory, up to `cache.local_mb` (64 MB). It suits what each instance may
hold on its own and must not wait for the database: the keys of an identity provider, a parsed config. With
`memory` and `local()`, `forget` reaches only this instance: what all of them must see invalidated at once
goes in the `database` driver.

## When the database fails

- **A pool of its own.** The cache, the rate limits and the budgets share a pool of their own on Postgres,
  `database.service_connections`, 4 by default, opened on first use. App code never gets it: a `BEGIN` left
  on an app connection does not reach the cache, and a hot key exhausts this pool, not the app's. That is up to
  4 more connections per instance.
- **A deadline per operation:** 1 s (5 s while the pool opens its first connection). Past it, the operation
  counts as a failure of the database.
- **A local breaker.** After a failure, the cache does not try the database for 5 s: reads are misses and
  writes are dropped. `/health` shows it (`"cache": {"driver": "database", "failing": true}`).
- **A miss, never an error.** `get` gives `None`; `put` and `forget` do nothing, with a `warn` at most once a
  minute. A `forget` that fails leaves the old value until its ttl, and the `warn` says so. While the database
  is down, `remember` keeps what it loaded in this instance's memory for the ttl (within `cache.memory_mb`),
  so a database outage does not turn every request into a load.
- **A missing table** (`migrate` did not run) is a miss, with `the table rwfw_cache is missing: run
  migrate`.
- **SQLite.** The cache uses the app's single connection. With `driver: database`, a call made inside a
  transaction that already wrote waits 1 s and fails: on SQLite, never call it inside a write transaction. The
  `auto` driver is `memory` there.

## Cleanup

An expired row is never read; the cleanup only gives the space back.

- On writes: one write in 50, on average, sweeps a batch of 500 keys in key order and deletes the expired
  ones.
- In the worker's maintenance, a batch per round. An app without a worker cleans as it writes.
- `rwfw cache prune` sweeps the whole table at once.

## Configuration

```yaml
cache:
  driver: auto          # auto, database or memory
  memory_mb: 64         # the memory driver
  local_mb: 64          # cache.local()
  max_ttl_secs: 2592000 # 30 days
  max_value_kb: 1024
database:
  service_connections: 4  # the pool of the cache, the limits and the budgets (Postgres)
```

Every key has a default; the section is optional.

## Commands

| command | does |
|---|---|
| `rwfw cache clear [--prefix P] [--tenant T]` | deletes the entries of the `database` driver: all, a tenant's, or those under a prefix |
| `rwfw cache prune` | deletes the expired entries |

They work on the table. With the `memory` driver they say so: each process keeps its own cache, which a
command does not reach.

## Tests

`app.cache()` looks at the app's cache (`docs/TESTING.md`):

```rust
app.get("/shop/price").await.assert_see("100");
app.cache().assert_cached("price:pro").await;
assert_eq!(app.cache().get_raw("price:pro").await, Some(json!({"cents": 100})));
app.travel(chrono::Duration::minutes(61));
app.cache().assert_not_cached("price:pro").await;
app.cache().clear().await; // the table, the memory and local()
```

Each test has its own database, so entries do not leak between tests. Under a controlled clock the ttl has no
random part, and the sweeps on writes do not run: `app.jobs().maintain()` runs one round of the cleanup.

## What does not go in the cache

- Paid data, or data that cannot be computed again: it goes in a table of the app.
- Sessions.
- What every instance must see invalidated at once, with the `memory` driver or `local()`.
