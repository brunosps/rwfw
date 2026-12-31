# Distribution

RWFW ships on [crates.io](https://crates.io/crates/rwfw-core) and as Git tags `vX.Y.Z` on GitHub. Every
framework crate carries the same version, and the crates pin each other exactly (`=X.Y.Z`).

| Crate | What it is | On crates.io |
|---|---|---|
| `rwfw-core` | config, modules, views, sessions, auth helpers, migrations, security headers | yes |
| `rwfw-shared` | types shared by the crates and modules | yes |
| `rwfw-macros` | file-based routing (`rwfw_routes!`) and reactive components | yes |
| `mod-auth` | sign-in, registration and OIDC SSO module | yes |
| `rwfw-tauri` | in-process server for a Tauri desktop window | yes |
| `rwfw-cli` | the `rwfw` command | yes |
| `rwfw-app`, `mod-home`, `mod-blog`, `mod-demo` | dogfood app and example modules | no (`publish = false`) |

## Using a release

### crates.io (default)

Cargo skips pre-releases unless you name one:

```bash
cargo install rwfw-cli --version 0.1.0-alpha.41
rwfw new app demo --example blog
```

Outside a RWFW checkout, `rwfw new app` depends on the crates.io release of the CLI itself, pinned
exactly, because alphas break each other:

```toml
rwfw-core = { version = "=0.1.0-alpha.41", default-features = false, features = ["postgres"] }
rwfw-shared = "=0.1.0-alpha.41"
rwfw-macros = "=0.1.0-alpha.41"
mod-auth = { version = "=0.1.0-alpha.41", default-features = false, features = ["postgres", "oidc"] }
```

### Git tag

```bash
cargo install --git https://github.com/brunosps/rwfw --tag v0.1.0-alpha.41 rwfw-cli
rwfw new app demo --example blog \
  --rwfw-git https://github.com/brunosps/rwfw \
  --rwfw-tag v0.1.0-alpha.41
```

Release scripts can set `RWFW_FRAMEWORK_GIT` and `RWFW_FRAMEWORK_TAG` instead of the flags. The generated
dependencies then read `{ git = "https://github.com/brunosps/rwfw", tag = "v0.1.0-alpha.41", ... }`.

### Local checkout

For framework development, `--rwfw-path /path/to/rwfw` (or running `rwfw new app` inside the checkout)
points the app at the working tree:

```bash
cargo run --manifest-path /path/to/rwfw/Cargo.toml -p rwfw-cli -- \
  new app demo --example blog --rwfw-path /path/to/rwfw
```

### Moving an app from Git to crates.io

Replace `git = "https://github.com/brunosps/rwfw", tag = "vX.Y.Z"` with `version = "=X.Y.Z"` on **every**
RWFW crate, in the same change, in every `Cargo.toml` of the app. A Git `rwfw-core` and a crates.io
`rwfw-core` are two different crates to Cargo: the app compiles both, and their types and module
registrations do not meet.

## Cargo features

`rwfw-core`, `mod-auth` and `rwfw-tauri` compile each database driver behind a feature, so an app can
leave out the one it does not use (for SQLite that also drops the bundled `libsqlite3-sys`):

| Crate | Feature | What it adds | Default |
|---|---|---|---|
| `rwfw-core` | `postgres` | sea-orm `sqlx-postgres` driver | on |
| `rwfw-core` | `sqlite` | sea-orm `sqlx-sqlite` driver | on |
| `mod-auth` | `postgres` / `sqlite` | forwards to `rwfw-core` | on |
| `mod-auth` | `oidc` | SSO/OIDC login via `openidconnect` | on |
| `rwfw-tauri` | `postgres` / `sqlite` | forwards to `rwfw-core` | on |

The defaults keep every driver on, so existing `Cargo.toml` files build as before. `rwfw new app`
generates `default-features = false` with only the chosen database, and the generated workspace enables
only that sea-orm driver. Because Cargo unifies features, **every** dependency on these crates in the app
must turn default features off; one plain `rwfw-core = { ... }` line brings both drivers back.

Without `oidc`, the `/auth/sso/*` routes answer with an error redirect to the login page and logout ends
only the local session; the OIDC tables are still migrated. A database URL whose driver was left out
fails at connect with a message naming the missing feature.

## Templates in the binary

A module reads its templates from its crate's folder (`web_root()`), by the path where the crate was built.
For a crate from crates.io or git that path is in Cargo's cache on the build machine, and the generated
`Dockerfile.prod` copies only the app's own `crates/`. Since 0.1.0-alpha.26, mod-auth also compiles its pages
and mails into its crate (`Module::templates`, [MODULES.md](MODULES.md), "Templates"), so the image serves
them without a copy in the app:

- `rwfw new app` no longer copies `auth/login.html.j2` and `auth/register.html.j2` into
  `crates/app/web/templates/`.
- An app changes one of mod-auth's templates with a file of the same name under
  `crates/app/web/templates/auth/` (`auth/login.html.j2`, `auth/mail/password_reset.html.j2`): the app's
  templates come before the module's.
- An app with the copy an older `rwfw new app` wrote keeps using it, and misses what the module's pages have
  now, such as the "Forgot your password?" link on the login page. Delete the copy to take the module's, or
  bring the link into it (`rwfw docs upgrading`).
- The modules in the app's workspace (`crates/modules/*`) are in the image's `crates/` and are read from disk
  there, as before. A module made by `rwfw new module` compiles its templates in as well.
- Only templates go in: a module's components (`<x-..>` tags) and assets still come from its folder on disk.

## Deploying the roles

A generated app's binary (`rwfw-app` in its image) runs the role its first argument names (`web`,
`worker` or `all`), or the config's `role`, `all` by default ([JOBS.md](JOBS.md)). The generated compose
file runs one `app` service in the `all` role: dev and small apps run everything in one process. To split
HTTP from the job worker:

```yaml
services:
  app:
    image: my-app
    environment:
      RWFW__ROLE: web
  worker:
    image: my-app
    command: ["worker"]
    environment:
      RWFW_RUN_MIGRATIONS: "0"    # the app service migrates
    stop_grace_period: 12s        # above jobs.shutdown_secs (8) + 2; 17s with trace.endpoint
    healthcheck:
      disable: true               # the worker role opens no HTTP port
```

- The image's entrypoint runs `exec rwfw-app "$@"`, so the app is PID 1 and gets the SIGTERM, and the
  argument reaches it.
- **Migrate before a new version serves.** A version can write columns that only its own migrations add
  (alpha.21 does, on every enqueue), so the new binary fails on the old schema, while the old binary
  keeps working on the new one. The generated entrypoint migrates when the container starts; when every
  service has `RWFW_RUN_MIGRATIONS: "0"`, or migrations run in a separate step, that step goes first.
- The Dockerfile sets `RWFW__JOBS__APP_NAME` to the app's package: the worker records the app and the
  environment in the queues it serves, and refuses a database another app's worker uses.
- A `HEALTHCHECK` on the image would mark the worker unhealthy, and Coolify then fails the deploy: turn it
  off on the worker service.
- The scheduler runs in the `worker` and `all` roles, never in `web`. Any number of workers may run it; each
  time runs once across them ([SCHEDULE.md](SCHEDULE.md)). A `web`-only deploy runs no schedule, and the
  watcher's alarm says so.

## Mail in production

With a Mailable that is on, the app needs `app.url` (the links in a mail are absolute) and a transport
([MAIL.md](MAIL.md)):

```yaml
app:
  url: https://app.example.com
mail:
  from: "My App <noreply@example.com>"
  transports:
    relay: { driver: smtp, host: smtp.example.com, username: apikey, password_env: SMTP_PASSWORD }
```

- The password goes in the variable `password_env` names, set on the services that run the worker (`worker`
  and `all`); the `web` role boots without it. `rwfw mail send-test --to you@example.com` checks host, port,
  TLS and credentials from the server before the first real mail.
- **Staging** sends to real mailboxes only by saying so: outside `production`, a transport that delivers needs
  `mail.redirect_to`, `mail.allow_domains` or `mail.deliver: true`, or the boot stops. A staging with a copy of
  production's database sets `redirect_to`.
- **Deploy the workers before the web** when a release brings a Mailable: a worker takes only the mails of the
  Mailables it knows, so the new mail waits for a new worker.
- **Migrate before the version serves**, as always: without `rwfw_mails`, every send is refused.
- Development uses Mailpit, in the generated `compose.dev.yaml`; the production `compose.yaml` has none.

**mod-auth's mail.** `auth.password_reset`, `auth.invites`, `auth.login_link`, `auth.email_confirmation`
(`optional` or `required`) and `auth.email_change` send mail, and each turns its Mailables on (`when`,
[MAIL.md](MAIL.md)). Since 0.1.0-alpha.26 `rwfw new app` turns them on, but `login_link`, in
`config/development.yaml` and `config/production.yaml`, so a new app's production boot needs:

- `mail.transports`, or it stops with `mail has no transport: .. send mail; set mail.transports or turn them
  off`;
- `app.url`, the start of the links in the mails;
- `RWFW_SECRET_KEY`, which keys mod-auth's limits on the requests that send mail.

The requests of those features (the reset, the sign-in link, the sign-up with the confirmation on, the
change of email) go through the worker, as the job `auth.link_request` in the queue `mail`: a deploy with only the `web` role
needs a worker elsewhere. An app that sends no mail turns the five off in `config/production.yaml`, and
mod-auth then asks for none of the three.

**The desktop.** The `src-tauri` shell of `rwfw new app --tauri` reads the same `config/*.yaml` as the server,
and `rwfw_tauri::desktop::attach_app` refuses a Mailable that is on. Its `main.rs` turns the five off before it
builds the app:

```rust
let config = AppConfig::load()?
    .with_override("auth.password_reset", false)?
    .with_override("auth.invites", false)?
    .with_override("auth.login_link", false)?
    .with_override("auth.email_confirmation", "off")?
    .with_override("auth.email_change", false)?;
```

## Behind a proxy

The rate limits count by the client's address, and mod-auth limits sign-in by it from the start
([AUTH.md](AUTH.md)). The app has to see the address of the person, not the proxy's. How it reads it is in
[LIMITS.md](LIMITS.md) (`rwfw docs limits`); in short:

- It starts from the socket's address. A socket that is not a trusted proxy is the client, and its
  headers are ignored.
- Behind a trusted proxy it reads `X-Forwarded-For`, every line of it, from the right, and skips the
  trusted proxies; the first address that is not one is the client. `X-Real-IP` and `Forwarded` are not
  read.
- The trusted proxies are, by default, loopback and the private ranges: `127.0.0.0/8`, `::1`,
  `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`, `fc00::/7` and `fe80::/10`.
  Traefik in the app's Docker network (Coolify) needs nothing more; nginx on the same host needs the
  line below.

`server.trusted_proxies` replaces that list. It takes a list, or a text separated by commas, which is
the form an environment variable gives; `[]` or an empty text trusts no one, and the boot refuses an item
that is not an address or a CIDR range.

```yaml
server:
  trusted_proxies: ["10.0.0.0/8", "203.0.113.0/24"]
```

```bash
RWFW__SERVER__TRUSTED_PROXIES=10.0.0.0/8,203.0.113.0/24
```

- **A proxy with a public address** in front (a CDN, a cloud load balancer) goes in the list, with the
  private ranges that still stand in front of the app, since the list replaces the default. Without it
  the app takes that proxy for the client, every person shares its key, and the log says once
  `X-Forwarded-For from {peer} ignored: the peer is not a trusted proxy (server.trusted_proxies)`.
- **No proxy at all,** and clients that reach the app over a private network: set `[]`. A client in a
  trusted range could otherwise write the header itself.
- **The process passes the socket.** `rwfw_core::process::run` serves with the socket's address. A
  router served another way has none, and every client is unknown.

**nginx** sends the header only when told to:

```nginx
location / {
    proxy_pass http://127.0.0.1:3000;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
}
```

`Host $host` keeps the name the client used: nginx would send `127.0.0.1:3000`, the proxy's own target,
and the live pages' stream compares the `Origin` with it ([Live pages](#live-pages-behind-a-proxy)).
`$proxy_add_x_forwarded_for` appends the address nginx sees to what the client sent. The app reads from
the right, so what a client writes on the left is never taken. A proxy that sends only `X-Real-IP`
has to send `X-Forwarded-For` too.

**A NAT that looks like a proxy.** Rootless Docker, Docker's `docker-proxy` reached over IPv6, and
Kubernetes with `externalTrafficPolicy: Cluster` rewrite the source to a private address and add no
header. The app then sees a trusted proxy without `X-Forwarded-For`: every client is unknown and shares
one key with 30 times the limit, and the log says once `the peer {peer} is a trusted proxy but sent no
X-Forwarded-For; if it is a NAT, every client shares one key: set server.trusted_proxies`. The address
has to reach the app another way: Kubernetes keeps it with `externalTrafficPolicy: Local`, or a proxy
that adds the header where it still sees the client. Then list in `server.trusted_proxies` the proxies
the requests go through.

**Checking it.** `/health` counts where each request's address came from since the boot:

```json
"client_ip": {"socket": 3, "forwarded": 1520, "unknown": 0}
```

Behind a proxy, `forwarded` grows. `socket` growing there means the proxy is not trusted; `unknown`
growing, a proxy that sends no header or a NAT. The requests to `/health` itself (the container's
`HEALTHCHECK`, a load balancer's probe, the kubelet) are not counted and log nothing: they come from a
trusted address without the header, and are not people.

## Live pages behind a proxy

The stream of the live pages, `GET /__rwfw/stream`, is a response that never ends: it sends
`Cache-Control: no-cache, no-transform` and `X-Accel-Buffering: no`, opens with a 2 KB comment, and
ticks every 15 s (`streams.tick_secs`). A proxy that buffers it, or cuts it after a quiet minute,
makes the page's `<x-stream>` stall ([STREAMS.md](STREAMS.md), "Proxies").

**nginx**:

```nginx
server {
    listen 443 ssl;
    http2 on;
    large_client_header_buffers 4 16k;

    location /__rwfw/stream {
        proxy_pass http://127.0.0.1:3000;
        proxy_http_version 1.1;
        proxy_buffering off;
        proxy_read_timeout 75s;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }
}
```

- `proxy_buffering off`: the events go out as they come.
- `proxy_read_timeout` above the tick. The default, 60 s, passes it; a value under 15 s would cut the
  stream between two ticks.
- `proxy_set_header Host $host`: a request that has no `Sec-Fetch-Site` is checked by comparing its `Origin`
  with the `Host` (or `app.url`), and nginx sends its upstream's address, `127.0.0.1:3000`, by default.
- `large_client_header_buffers`: the stream's URL carries one token per channel, and the script keeps it
  under 6 KB. nginx answers 414 above its buffer, `4 8k` by default; set it in the `server` or the `http`
  block, as above.
- `http2 on` (nginx 1.25.1 and later): HTTP/1.1 allows six connections per server per browser, and each
  tab with a live page holds one for its stream. Over HTTP/2 that limit does not apply.

**Traefik and Cloudflare** pass the stream with the tick: nothing to set.

**Open files.** Each open stream is a socket, and so is each device's WebSocket. rwfw raises the soft
open-files limit (`RLIMIT_NOFILE`) to the hard one (Unix), at boot when the app declares a channel and else
at the first stream, and `streams.max_total: auto` is 80% of the result. Under systemd the hard limit is the unit's:

```ini
[Service]
LimitNOFILE=65536
```

In a container the runtime's `ulimit` is the hard limit (`--ulimit nofile=65536:65536`, or `ulimits` in
the compose file). When the ceiling is full, a new stream gets `full` and the page tries again later.

**The secret.** A channel that is not `nobody` signs its tokens with a key of its own, derived from
`RWFW_SECRET_KEY`. In production the boot stops without it, naming the module that declares the channel.
Every instance of the app needs the same secret, or a page rendered by one is refused by another
([STREAMS.md](STREAMS.md), "The key").

## Sockets behind a proxy

A device's socket ([SOCKETS.md](SOCKETS.md)) is an HTTP/1.1 upgrade on a route of the app, such as
`/api/wired/socket`. The proxy must pass the upgrade and keep a quiet connection open past the tick: the
server sends a WebSocket Ping and, by default, a `tick` frame every 15 s (`streams.tick_secs`), and the
client sends `{"t":"ping"}`.

**nginx**:

```nginx
location /api/wired/socket {
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_read_timeout 75s;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
}
```

- `proxy_http_version 1.1` with `Upgrade` and `Connection`: nginx does not pass the upgrade
  without them, and the client gets a plain answer (400 or 426 from the app).
- `proxy_read_timeout` above the tick, as for the live pages.
- `proxy_set_header Host $host`: a browser's socket is checked by its `Origin` against the `Host`.
- Keep the `Authorization` header and any token in the query out of the access log.
- There is no WebSocket over HTTP/2 (RFC 8441): the `http2 on` of the pages does not change the
  socket's location, which nginx serves over HTTP/1.1.

**Traefik and Cloudflare** pass WebSockets with nothing to set; the tick and the client's `ping` keep the
connection from going idle. Check your plan's idle timeout in their documentation if you raise
`streams.tick_secs`.

**A deploy.** On SIGTERM each socket gets `stop` `renew` with a 1 to 10 s `retry`, and its presence
stays in its grace (`streams.presence_grace_secs`, 15 s): the devices reconnect to another instance
without showing offline.

## Logical replication and CDC

The cache, the rate limits and the outbound budgets keep their state in six tables of the app's
database: `rwfw_cache`, `rwfw_rate_limits`, `rwfw_budgets`, `rwfw_budget_slots`, `rwfw_budget_spend` and
`rwfw_budget_reservations` ([CACHE.md](CACHE.md), [LIMITS.md](LIMITS.md)). A rate limit on a public route,
and mod-auth's on every sign-in, write a row per request. The tables are ordinary logged tables: they
reach a streaming replica, the WAL archive and point-in-time recovery, and add WAL at that pace.

A publication `FOR ALL TABLES` (logical replication, a CDC pipeline) ships one change per request from
them. Leave the six out: name the app's tables in the publication (`CREATE PUBLICATION app FOR TABLE
..`), or exclude them in the CDC tool.

## Releasing

Run from the release branch, with the gate green:

```bash
cargo check --workspace --all-targets
cargo test --workspace                       # SQLite
RWFW_TEST_DATABASE_URL=postgres://... cargo test --workspace
RWFW_SMOKE_SKIP_DOCKER=1 scripts/smoke-template.sh
```

The smoke script validates what users actually receive: a fresh generated app, Docker files, scaffold
templates and migrations, and, when not skipped, a running server that renders HTML. There is no
npm/Node build step.

1. `scripts/set-version.sh X.Y.Z`: the workspace version, the `=X.Y.Z` pins between the crates and the
   version in the install commands of the docs. `cargo update -p jiff-tzdb` takes the latest tz database
   for the schedules' time zones; the CHANGELOG says when it changed.
2. `CHANGELOG.md`: rename `Unreleased` to `X.Y.Z (YYYY-MM-DD)`. `UPGRADING.md`: the section for this
   version.
3. Merge into `main`, tag `vX.Y.Z` and push `main` and the tag.
4. From a clean checkout of the tag, with the maintainer's `cargo login` token (kept in
   `~/.cargo/credentials.toml`, never in the repository or CI):

   ```bash
   cargo publish --workspace --dry-run
   cargo publish --workspace
   ```

   Cargo publishes in dependency order and waits for each crate to reach the index. If crates.io stops
   it midway (for example the rate limit on brand-new crates), wait and publish the rest with
   `cargo publish -p <crate>`.
5. A version on crates.io is never replaced. A bad one is yanked (`cargo yank --version X.Y.Z <crate>`)
   and fixed in the next version.

## Files the crates carry by symlink

A published crate cannot read files outside its own folder, so two crates reach the repository's files
through symlinks, and `cargo package` stores the file each link points at:

- `crates/rwfw-core/docs/` links to the guides (`docs/*.md`, `UPGRADING.md`, `CHANGELOG.md`). Each release
  of `rwfw-core` carries the guides of that release, and `rwfw docs` serves them from the version an app
  has in `Cargo.lock`. A new guide meant for apps gets a link there (`ln -sr docs/NEW.md
  crates/rwfw-core/docs/NEW.md`). The roadmap, the specs and `FRONTEND_NPM_FREE.md` stay out.
- `crates/rwfw-cli/template-assets/` links to the dogfood layouts, components and vendored JS that
  `rwfw new app` embeds, and holds the icon of the `--tauri` shell. mod-auth's templates are no longer among them (0.1.0-alpha.26): mod-auth carries its
  own `web/templates/`, which `cargo package` includes as files of the crate.

Tests check that every link resolves to a non-empty file. On Windows, a Git clone without
`core.symlinks` turns each link into a text file holding the path, and those builds break; the crates on
crates.io carry real files and are not affected.
