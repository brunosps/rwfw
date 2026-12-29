# Limits

Two tools that keep traffic within bounds, both counted in the app's database and shared by every instance:

- **Rate limits** hold back what comes in: sign-in attempts per address, exports per user, webhooks per
  address. A refused request answers 429 with `Retry-After`.
- **Outbound budgets** hold back what goes out to a provider: its rate, how many calls run at once, a pause
  when it asks for one, a circuit breaker, and a daily or monthly spend cap. A refused call waits, or answers
  503, or, in a job, runs again later without spending an attempt.

Both count by a key, often the client's address, which comes first.

## The client's address

`ClientIp` is an extractor:

```rust
use rwfw_core::client_ip::ClientIp;

async fn handler(ip: ClientIp) -> String {
    match ip.key() {
        Some(key) => format!("{} (key {key})", ip.addr()),
        None => format!("unknown client ({})", ip.source().as_str()),
    }
}
```

It starts from the socket's address, which the server must pass: serve with `rwfw_core::process::run` (the
generated `main.rs` does). Every address goes through `IpAddr::to_canonical()`, so `::ffff:10.0.0.1` is
`10.0.0.1`.

- **A socket that is not a trusted proxy** is the client (`Source::Socket`); `X-Forwarded-For` is ignored, with
  a `warn` once per process when a request carries it. That `warn` is the sign of a proxy with a public address
  (Cloudflare, a load balancer) that belongs in `server.trusted_proxies`.
- **A trusted socket:** every `X-Forwarded-For` line of the request is read, in order (HAProxy adds a line
  instead of appending), from right to left. Trusted items are skipped; the first one that is not trusted is
  the client (`Source::Forwarded`). An item may be `ip`, `ip:port`, `[ipv6]` or `[ipv6]:port`.
- **An unknown client** (`Source::Unknown`, `ip.key()` is `None`): no socket; a trusted socket without the
  header; every item trusted; or the item where the client would be is not an address. `ip.addr()` is then the
  last known hop. An invalid item never turns the proxy's address into the client's.

Only `X-Forwarded-For` is read, not `X-Real-IP` nor `Forwarded`. Behind nginx, add
`proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`.

**Trusted proxies.** By default `127.0.0.0/8`, `::1`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`,
`169.254.0.0/16`, `fc00::/7` and `fe80::/10`: behind Traefik or nginx on a Docker network it works without
configuration. Where the default is wrong:

- a client that talks to the app directly over a private network can forge the header;
- a NAT that looks like a proxy (rootless Docker, `docker-proxy` reached over IPv6, Kubernetes with
  `externalTrafficPolicy: Cluster`) adds no header. Every client is then unknown, and a `warn` once per
  process asks for an explicit `server.trusted_proxies`.

`server.trusted_proxies` replaces the whole list. It takes a list or a comma-separated text
(`RWFW__SERVER__TRUSTED_PROXIES=10.0.0.0/8,172.16.0.0/12`); `[]` or an empty text trusts no one. An item that
is not an address or a CIDR range stops the boot.

**The key.** `ip.key()` is an IPv4 address as it is, and an IPv6 address grouped by `limits.ipv6_prefix` bits
(32 to 128, **56** by default): a client often gets a /56 or a /48, not a single /64.

**`/health`** counts the clients since the boot: `"client_ip": {"socket": n, "forwarded": n, "unknown": n}`.
An `unknown` that grows means the proxy setup needs a look. The requests to `/health` itself (a
`HEALTHCHECK`, a load balancer's probe) are not counted and never warn.

## Declaring

Rate limits and budgets are declared in code, like schedules. Each has a unique name, and the boot checks them
all.

```rust
// crates/modules/billing/src/limits.rs
use rwfw_core::limits::Limits;
use rwfw_core::schedule::Units;

pub fn declare(l: &mut Limits) {
    l.rate("billing.webhook.ip", 600, 1.minutes());       // 600 a minute per address
    l.rate("billing.export.user", 5, 1.hours()).burst(2); // 2 at once, then 1 every 12 minutes
    l.budget("billing.asaas")
        .rate(1000, 1.hours())                            // 1000 an hour across every instance
        .burst(20)
        .concurrency(4)                                   // up to 4 calls at once
        .circuit(5, 1.minutes(), 30.seconds())            // 5 failures in a row within 1 min: pause 30 s
        .spend_per_day(50_000_000)                        // a daily cap, in the app's units
        .tz("America/Sao_Paulo");
}
```

```rust
// crates/modules/billing/src/lib.rs
impl Module for BillingModule {
    fn limits(&self, l: &mut rwfw_core::limits::Limits) {
        limits::declare(l)
    }
    // ..
}
```

- `rwfw new module` writes an empty `src/limits.rs` and that call. `RwfwApp::limits(|l| ..)` declares in the
  app, for what depends on the config.
- **The name:** 1 to 100 bytes of `[a-z0-9_]` segments separated by `.` (`auth.login.ip`). No segment may be a
  config field name (`limit`, `burst`, `rate`, `enabled`.. [the list](#configuration)), and there is no `-`,
  so the name fits an environment variable. It is unique across rate limits and budgets; `rwfw.` is the
  framework's (each mail transport has the budget `rwfw.mail.<name>`, [MAIL.md](MAIL.md)), `auth.` is
  mod-auth's. A name declared twice stops the boot, with both modules in the message.
- **The numbers:** a limit of 1 to 1,000,000 per period of 1 s to 30 days, at most 1,000,000 a second. The
  burst goes from 1 to the limit; it defaults to the limit for a rate limit, and to 1 for a budget, which
  spaces the calls.
- `state.limits.rate("x")` and `state.budgets.get("x")` with a name nobody declared panic, with the message:
  the first test that runs the code finds it.

## Rate limits

```rust
async fn export(State(state): State<AppState>, user: CurrentUser) -> Result<Response, AppError> {
    state.limits.rate("billing.export.user").hit(&user.id.to_string()).await?; // 429 past the limit
    // ..
}
```

`Rate`, from `state.limits.rate(name)`:

| method | does |
|---|---|
| `hit(key)` | takes one slot: `Ok(Hit)` or `Err(Limited)` |
| `hit_n(key, n)` | takes `n` (a weight); more than the burst is refused without going to the database |
| `hit_ip(&ip)` | `hit` by `ip.key()`; an unknown client counts in a shared key (below) |
| `hit_with_ip(key, &ip)` | `hit` by the key and the address together: the attempts on one account from one client |
| `check(key)` | only looks: `Err(Limited)` if a `hit` now would be refused, without taking anything |
| `reset(key)`, `reset_with_ip(key, &ip)` | forgets the key, the refusal this instance remembers included |
| `Hit::undo()` | gives this hit back, only the part still ahead of the clock |

**`Limited`** has `name()`, `retry_after()` and `is_unavailable()`.

- With `?` in a handler it is a 429 with `Retry-After` in seconds, rounded up: in JSON,
  `{"error": "Too many requests. Try again in 20 s.", "code": "rate_limited"}`; in a browser, the error page
  ([I18N.md](I18N.md)). It works when the `Limited` comes inside an `anyhow::Error` too.
- `retry_after()` of `None` means the request never passes (a weight above the burst): a `warn`, and the 429
  has no `Retry-After`.
- In a job, the worker finds the `Limited` in the error and the job waits ([below](#in-a-job)).

**Take first, give back on success.** A limit that counts attempts takes its slot before the attempt, and a
success gives it back with `reset` or `undo`. "Check first, count after the failure" lets N attempts through in
parallel, because none of them has failed yet when the N check. An infrastructure error, which is not an
attempt, gives the slot back with `undo`:

```rust
let attempt = state.limits.rate("billing.pin.user").hit(&user.id.to_string()).await?;
match verify_pin(&state.db, &user, &input.pin).await {
    Ok(true) => attempt.undo().await,                    // the right PIN does not count
    Ok(false) => return Err(AppError::BadRequest("Wrong PIN".into())),
    Err(error) => {
        attempt.undo().await;                            // not an attempt
        return Err(error.into());
    }
}
```

`undo` gives back at most what this hit took and is still ahead of the clock: a late `undo`, after another hit
took a slot, never frees that one.

**An unknown client** counts in the limit's key `?`, with the limit and the burst times 30 (20 a minute becomes
600), and a `warn` once per process with the cause. A forgotten proxy setting then neither turns into one bucket
of 20 a minute for the whole world nor lets everyone through.

**Several dimensions** (address and email): one call per limit, each with its own name. Two limits never share
a key, because the name is part of it.

**Sensitive keys.** `.sensitive()` stores the key as an HMAC-SHA256 with a key derived from the app's
`secret_key` (`RWFW_SECRET_KEY`), so the table holds no address or email. Without a `secret_key` the stored key
is a plain SHA-256, which a list of emails reverses: the boot warns in production. Changing the secret starts
the sensitive counters over; during a rolling deploy with two secrets, a count splits in two.

**Long keys.** An empty key panics. A key above 200 bytes, or one that starts with `#`, is stored as `#` and
its SHA-256.

**A whole route:** `limits::layer(name, By::Ip)` or `By::User` (the `CurrentUser`'s id, or the API
token's when the layer comes before `.tokens()`; an anonymous request counts by its address), for
`route_layer`. It counts every request that reaches the route but the live
validation (Precognition) and answers the 429 before the handler. It works in a module's `route_layer`.

```rust
use rwfw_core::limits::{self, By};

Router::new()
    .route("/api/search", get(search))
    .route_layer(limits::layer("api.search.ip", By::Ip))
```

**How it counts.** "N per period P, burst B" is GCRA: one slot every `T = P/N`, up to B at once. Each key keeps
one instant, the theoretical time of its next slot, so a key costs one row whatever its rate. A key whose time
passed is the same as an absent one.

**Drivers** (`limits.driver`):

- `database`: the table `rwfw_rate_limits`, shared by every instance;
- `memory`: per instance, up to `limits.memory_keys` keys per limit (100,000). When the map is full, only keys
  whose time passed leave; when all are live, a `Fail::Closed` limit refuses the new key and a `Fail::Open`
  one lets it through without storing it. A live key is never evicted;
- `auto`, the default: `database` on Postgres, `memory` on SQLite.

**After a refusal** from the database, the instance remembers it for `min(retry_after, 5 s)` and refuses without
a write: a flood on a barred key costs at most one write every 5 s per instance. `reset` clears this
instance's memory; the other instances let the key go within 5 s.

**When the database fails** (a 1 s deadline, 5 s while the pool opens its first connection; then a breaker of
5 s):

- `.on_error(Fail::Open)`, the default, counts in this instance's memory while the database does not answer:
  each instance counts from zero, up to N times the limit, with a `warn` at most once a minute;
- `.on_error(Fail::Closed)` refuses: 503 with `Retry-After: 1`.

A missing table (no `migrate` yet) follows the same rule, with `the table rwfw_rate_limits is missing: run
migrate`.

## mod-auth's limits

For sign-in, sign-up and SSO, mod-auth declares eight limits, on by default and all sensitive:

| name | counts | default | database down |
|---|---|---|---|
| `auth.login.ip` | every `POST /auth/login` whose form validates, by address | 20 a minute | open |
| `auth.login.email_ip` | each sign-in attempt, by email (lowercase) and address together | 5 per 15 min | closed |
| `auth.login.email` | each sign-in attempt, by email | 100 an hour | closed |
| `auth.register.ip` | every `POST /auth/register`, the form that does not validate included | 10 per 15 min | open |
| `auth.register.check.ip` | the live check of the sign-up email | 60 a minute | open |
| `auth.sso.ip` | the start of an SSO sign-in, and a callback with an invalid `state` | 30 a minute | open |
| `auth.org_sso.ip` | the form of `/auth/sso` (`auth.org_sso`), and a callback of an organization's provider with an invalid `state`, by address | 120 a minute | open |
| `auth.org_sso.connect` | each `org_sso::connect`, by the organization | 10 per 10 min | open |

- The sign-in takes its slots **before** the password is checked, so 50 attempts at once on one email check the
  password 5 times at most. The right password resets `email_ip` and gives `email`'s slot back.
- From one address, an attacker has 5 attempts per account every 15 minutes, and 20 a minute in all. The
  account's owner, from another address, is not held back by what that address did. Locking the owner out
  everywhere takes `auth.login.email`'s 100 attempts within the hour: 5 from each of 20 addresses at once,
  or fewer addresses spread over the hour.
- A refused sign-in goes back to the page with "Too many sign-in attempts. Try again in 3 minutes." on the
  email field (a JSON 429 for other clients). With the database down, the closed limits answer "Sign-in is
  temporarily unavailable. Try again in a moment."
- Change one in the config, or turn it off:

```yaml
limits:
  rates:
    "auth.login.ip": { limit: 50 }
    auth:
      register:
        ip: { enabled: false }
```

Behind a proxy with a public address and no `server.trusted_proxies`, every client shares the proxy's address:
check `/health` after the deploy. The reasoning (enumeration, sign-up, school NAT and CGNAT) is in
`docs/AUTH.md`.

**Guests** (`auth.guests`, [AUTH.md](AUTH.md#guests)) add four:

| name | counts | default |
|---|---|---|
| `auth.guest.open` | every `POST /auth/guest/{token}`, by address | 30 a minute |
| `auth.guest.again.ip` | every request of a new link, by address | 20 per 15 min |
| `auth.guest.again.hour` | every request of a new link, by grant | 3 an hour |
| `auth.guest.again.day` | every request of a new link, by grant | 10 per 24 hours |

**Two-step sign-in** ([SECOND_FACTOR.md](SECOND_FACTOR.md#the-code)) adds two, both closed when the database
fails, and the right code gives its slot back:

| name | counts | default |
|---|---|---|
| `auth.second_factor.ip` | each code typed, by account and address together | 5 per 15 min |
| `auth.second_factor.day` | each code of an authenticator typed, by account | 30 per 24 hours |

How many links an address or an inviter gets in 24 hours is not a rate limit: it is
`auth.guest_links_per_email` (10) and `auth.guest_links_per_inviter` (200).

## API tokens' limits

With `api_tokens.enabled` ([API_TOKENS.md](API_TOKENS.md)) the framework declares two:

| name | counts | default |
|---|---|---|
| `rwfw.api_tokens.calls` | the calls of one token on the routes with `.tokens()`, by its id | `api_tokens.per_token`, 120 a minute; `0` declares none |
| `rwfw.api_tokens.issued` | what one person creates and rotates | 20 an hour; a refused one gives its slot back |

Change one in `limits.rates`, by its name.

## Outbound budgets

```rust
use rwfw_core::budget::Outcome;

async fn charge(state: &AppState, http: &reqwest::Client, order: &Order) -> anyhow::Result<Charge> {
    let permit = state
        .budgets
        .get("billing.asaas")
        .acquire()
        .cost(estimate(order)) // required: this budget has a spend cap
        .await?;               // Err(Refused): pause, circuit, rate, slots, cap or database
    let answer = http.post(URL).json(order).send().await;
    let outcome = match &answer {
        Ok(response) => Outcome::from_parts(response.status(), response.headers()),
        Err(_) => Outcome::Failed, // a timeout, a refused connection
    };
    permit.spent(real_cost(&answer)).finish(outcome).await; // before any `?` on the answer
    Ok(answer?.error_for_status()?.json().await?)
}
```

### The controls

Each control is optional; a budget with none stops the boot.

| control | does |
|---|---|
| `.rate(n, period)`, `.burst(b)` | GCRA across every instance, burst 1 by default (the calls are spaced) |
| `.default_pause(d)`, `.max_pause(d)` | a `Retry-After` pauses the budget for every instance, up to `max_pause` (15 min); a 429 without the header pauses for `default_pause` (60 s) |
| `.circuit(n, within, open_for)` | `n` failures in a row within `within` pause for `open_for`; then one probe |
| `.concurrency(n)`, `.lease(d)` | up to `n` permits at once across instances, each with a lease (2 min by default) renewed while the permit lives |
| `.spend_per_day(x)` or `.spend_per_month(x)`, `.tz(..)`, `.reserve_for(d)` | a cap on the day or the month of the zone; a reservation lives `reserve_for` (1 h) |

- A spend cap speaks of days or months, so it needs `.tz(..)` or `schedule.timezone`; `.tz("UTC")` picks UTC.
- **The probe.** When the circuit's pause ends, the first `acquire` is the probe: it alone goes until its
  answer, or its lease, comes. `Ok` closes the circuit; `Failed` opens it again. Without it, everyone who
  waited would hit a provider that may not be back yet.
- **`.lease(d)` must be longer than the HTTP client's timeout:** a permit whose lease expired gives its slot to
  someone else, and its `finish` only warns.

### The permit

`acquire()` gives a builder: `.cost(x)` (the estimate to reserve, required with a spend cap, else a panic),
`.weight(n)` (rate slots, 1 by default), `.partition(key)` and `.max_wait(d)`. It checks, in order:

1. without the database: a weight above the burst or a cost above the cap never passes (`Impossible`);
2. the pause, the probe and the rate, read without writing;
3. a concurrency slot;
4. the reservation of the cost: it goes in when `spent + reserved + estimate ≤ cap`;
5. the rate and the pause, written last.

A refusal gives back exactly what the steps before took. **`acquire` is safe to cancel:** a future dropped
before it becomes a `Permit` (a `timeout` around it, a client that hung up) gives everything back in the
background.

The `Permit` ends with `finish(outcome)`:

- `Outcome::Ok`: the failures in a row go back to zero, and a probe closes the circuit;
- `Outcome::Failed`: one failure; the `n`-th within the window opens the circuit;
- `Outcome::RetryAfter(d)`: the budget pauses for every instance until `now + min(d, max_pause)`, never
  shortening a longer pause;
- `Outcome::Throttled`: a 429 without `Retry-After`, a pause of `default_pause`;
- `.spent(x)` before `finish` settles the real cost. Without it, the estimate is charged. A settlement may go
  past the cap by (real − estimate), and the next `acquire` is refused.

`Outcome::from_parts(status, headers)` decides by the answer: a 429 pauses (by `Retry-After`, or
`Throttled`); a 503 with `Retry-After` pauses and without it is a failure (a balancer with one bad backend);
500, 502 and 504 are failures; the rest is `Ok`. A provider that signals otherwise (a 403 with its own header)
gets `Outcome::RetryAfter(d)` by hand; `rwfw_core::budget::retry_after(&headers)` reads the header, in seconds or
as an HTTP date.

The other ends:

- `permit.cancel()`: the call did not happen. The slot and the reservation go back; of the rate, only the part
  still ahead of the clock.
- **A `Permit` dropped without `finish`** charges the estimate and frees the slot in the background, and leaves
  the circuit alone: a network error that leaves through `?` must not reset the failures. Call `finish` before
  any `?` on the answer.
- A process that dies with permits open loses their slots until the lease ends, and its reservations are
  charged at their estimate when they expire: the cap fails closed.

### Refusals

`Refused` has `reason()` and `retry_at()`:

| reason | `retry_at` |
|---|---|
| `Paused`, `Circuit` | the end of the pause, or of the probe |
| `Rate` | the next slot |
| `Concurrency` | an estimate from how long the permits last here, 1 s to 60 s |
| `Spend` | the start of the next day or month in the zone, plus 0 to 5 minutes at random |
| `Unavailable` | none: the database failed, and a budget fails closed |
| `Impossible` | none: a weight above the burst, a cost above the cap |

**In a request.** `.max_wait(d)` waits within the process: for the rate, it takes the future slot when it falls
within `d` and sleeps until it; for a pause, the circuit and the concurrency, it sleeps until `retry_at` and
tries again, up to `d`. The cap, the database and the impossible never wait. Without `max_wait`, or past it, `?`
answers 503 with `Retry-After`; `Impossible` answers 500. Under a test's controlled clock, `acquire` never
sleeps.

### In a job

A job that returns a `Refused` or a `Limited` (through `?`, inside an `anyhow::Error`, with `.context(..)`)
waits: the worker finds it in the error's chain and puts the job back at `retry_at`, **without spending an
attempt nor a snooze**.

- `Paused`, `Circuit`, `Rate`, `Concurrency`, `Spend`, and a `Limited` with `retry_after`: the job waits. A
  `Rate` refusal gets a random spread on top, so 500 jobs refused together come back spread over the rate.
- `Unavailable`: an ordinary error, which spends an attempt and backs off.
- `Impossible`, and a `Limited` without `retry_after`: the job dies, with the reason.

Each wait counts in the job's `waits`; past `jobs.max_waits` (10,000) the job dies with `waited N times for
budget ..`. `JobError::wait_until(at)` does the same by hand. See `docs/JOBS.md`.

### Partitions and several budgets

- `.partition(key)` gives each key (a tenant, a customer) its own row of every control.
- For a cap per tenant and a global one, declare two budgets and take both with
  `state.budgets.acquire_all([..])`: it takes them in the order of their names, gives back the ones taken when
  one refuses, and, with a `max_wait`, gives everything back before it waits, so two `acquire_all` in
  different orders never hold a slot each.
- `Permits` has `spent`, `finish` and `cancel` for all of them; `permits.into_vec()` gives each `Permit` when the
  answer of one does not apply to the other (a 429 of the per-tenant limit must not pause the global one).

### The mail transports

Each named mail transport has the budget `rwfw.mail.<name>`, declared by the framework:
`.concurrency(4)`, a lease of 5 minutes and `.circuit(5, 1 min, 30 s)`, without a rate. A provider that limits
says so, and its pause comes from the answer; set a rate when the provider has a known one:
`limits.budgets: { rwfw.mail.ses: { rate: 14, period_secs: 1 } }`. A 4xx about one message does not count for
the circuit; a connection, TLS, deadline or credential failure does. `rwfw budgets show rwfw.mail.relay` shows a
transport's pause and circuit, and `rwfw budgets resume rwfw.mail.relay` lifts them. See [MAIL.md](MAIL.md),
"Budgets".

### Durability

The rate and the slots commit asynchronously: a crash may lose a few slots taken, which lets a few more calls
through. The reservation, the settlement, `cancel`, the pause and the circuit commit synchronously, even on a
database with `synchronous_commit = off`.

## When the database fails

The rate limits, the budgets and the cache share a pool of their own on Postgres (`database.service_connections`,
4 by default, opened on first use), so a hot key never exhausts the app's pool and the app's transactions never
hold it. Each operation has a deadline: 1 s for the rate limits, 5 s for the budgets (5 s for both while the
pool opens its first connection). A failure opens a breaker for 5 s: the rate limits follow their `Fail`, and
the budgets refuse with `Unavailable`. `/health` shows it:

```json
"limits": {"driver": "database", "failing": false},
"budgets": {"failing": false}
```

**SQLite** has one connection: never call a budget, or a rate limit with `driver: database`, inside a
transaction that already wrote. It waits 1 s and fails.

## Cleanup

A key whose time passed is the same as an absent one; the cleanup only gives the space back. Each write of the
`database` driver sweeps a batch now and then, and the worker's maintenance sweeps a batch of each table per
round: the rate limits, the expired reservations (charged at their estimate), the periods older than 400 days,
the slots free for a week, and the partitions idle for a week (no pause and no failure on record).
Opening the circuit zeroes the failures, so a partition whose circuit pause ended a week ago, without a call
since, is idle too: its next `acquire` starts from a clean row, without a probe. `rwfw limits prune` does it
all at once.

## Configuration

```yaml
server:
  trusted_proxies: ["10.0.0.0/8", "172.16.0.0/12"] # replaces the default list; [] or "" trusts no one

database:
  service_connections: 4

limits:
  driver: auto        # auto, database or memory (the rate limits; the budgets are always in the database)
  memory_keys: 100000 # per limit
  ipv6_prefix: 56
  rates:
    "auth.login.ip": { limit: 50 }        # changes only what it says
    auth:
      register:
        ip: { enabled: false }            # the same as "auth.register.ip": { enabled: false }
  budgets:
    billing.asaas: { rate: 2000, period_secs: 3600, concurrency: 2, spend_per_day: 80000000 }

jobs:
  max_waits: 10000
```

- `limits.rates.<name>` and `limits.budgets.<name>` change the numbers of a declared one, or turn it off
  (`enabled: false`). A disabled limit lets everything through; a disabled budget too, without writing.
- The environment splits every key at each `.`, so a nested form and a dotted name mean the same:
  `RWFW__LIMITS__RATES__AUTH__LOGIN__IP__ENABLED=false`. A node that mixes field names and limit names stops
  the boot, and so does a name no code declares (a typo).
- The fields of a rate limit: `enabled`, `limit`, `period_secs`, `burst`. Of a budget: `enabled`, `rate`,
  `period_secs`, `burst`, `concurrency`, `lease_secs`, `circuit_failures`, `circuit_within_secs`,
  `circuit_open_secs`, `spend_per_day`, `spend_per_month`, `tz`, `reserve_for_secs`, `default_pause_secs`,
  `max_pause_secs`. No segment of a name may be one of them.
- The concurrency counts by each instance's config: during a rolling deploy, one may use 2 slots and the other 4.

## Commands

They read the tables, not the declarations (they run without building the app):

| command | does |
|---|---|
| `rwfw limits show [<name>]` | each limit with keys in the table: how many, how many count now, how many the last hit refused |
| `rwfw limits reset <name> [<key>]` | deletes a key, in every form it may be stored in, or every key of the limit |
| `rwfw limits prune` | sweeps `rwfw_rate_limits` and the budgets' tables |
| `rwfw budgets show <name> [--partition P]` | the pause, the failures, the probe, the slots held, and the spend of the last two periods with the cap |
| `rwfw budgets resume <name> [--partition P]` | lifts the pause and zeroes the failures |

With the `memory` driver, the commands say so: each process keeps its own counts.

## Tests

Each test has its own database, so counters never leak between tests. In `rwfw_core::testing`
(`docs/TESTING.md`):

```rust
// A request comes from 192.0.2.10 unless it says otherwise.
app.post("/auth/login").from_ip("198.51.100.7").form(&input).await;

app.limits().assert_limited("auth.login.ip", "198.51.100.7").await;
app.limits().assert_not_limited("auth.login.ip", "192.0.2.10").await;
app.limits().reset_all().await;

let state = app.budgets().show("billing.asaas").await; // pause, failures, slots, spend
app.budgets().pause("billing.asaas", Duration::from_secs(30)).await;
app.budgets().assert_paused("billing.asaas").await;

// Turn a limit off for one test.
TestApp::builder().config("limits.rates.auth.login.ip.enabled", false)
```

A suite that signs in more than 20 times a minute, or gets one email's password wrong 5 times in 15 minutes,
meets mod-auth's limits: turn them off in that test's config, or vary `from_ip`. `another_instance(..)` shows a
limit or a budget holding across instances (Postgres only).

## The old `security.rate_limit`

`security.rate_limit`, `RateLimiter` and `rate_limit_middleware` left in 0.1.0-alpha.23. A config that still
has `security.rate_limit.enabled: true` stops the boot, since `/auth/*` would lose its limit without a word;
the section with `enabled: false` only warns. mod-auth's own limits cover sign-in; for other routes, declare a
limit and use `limits::layer`.

## Write-ahead log and replication

Every counted request writes a row: on Postgres that is WAL, which archiving, point-in-time recovery and a
replica carry. Leave the six tables out of a `FOR ALL TABLES` publication (CDC), which would otherwise get an
event per request: `rwfw_cache`, `rwfw_rate_limits`, `rwfw_budgets`, `rwfw_budget_slots`,
`rwfw_budget_spend`, `rwfw_budget_reservations` (`docs/DISTRIBUTION.md`).
