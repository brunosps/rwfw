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
cargo install rwfw-cli --version 0.1.0-alpha.21
rwfw new app demo --example blog
```

Outside a RWFW checkout, `rwfw new app` depends on the crates.io release of the CLI itself, pinned
exactly, because alphas break each other:

```toml
rwfw-core = { version = "=0.1.0-alpha.21", default-features = false, features = ["postgres"] }
rwfw-shared = "=0.1.0-alpha.21"
rwfw-macros = "=0.1.0-alpha.21"
mod-auth = { version = "=0.1.0-alpha.21", default-features = false, features = ["postgres", "oidc"] }
```

### Git tag

```bash
cargo install --git https://github.com/brunosps/rwfw --tag v0.1.0-alpha.21 rwfw-cli
rwfw new app demo --example blog \
  --rwfw-git https://github.com/brunosps/rwfw \
  --rwfw-tag v0.1.0-alpha.21
```

Release scripts can set `RWFW_FRAMEWORK_GIT` and `RWFW_FRAMEWORK_TAG` instead of the flags. The generated
dependencies then read `{ git = "https://github.com/brunosps/rwfw", tag = "v0.1.0-alpha.21", ... }`.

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
    stop_grace_period: 12s        # above jobs.shutdown_secs (8) + 2
    healthcheck:
      disable: true               # the worker role opens no HTTP port
```

- The image's entrypoint runs `exec rwfw-app "$@"`, so the app is PID 1 and gets the SIGTERM, and the
  argument reaches it.
- **Migrate before a new version serves.** A version can write columns that only its own migrations add
  (0.1.0-alpha.21 does, on every enqueue), so the new binary fails on the old schema, while the old binary
  keeps working on the new one. The generated entrypoint migrates when the container starts; when every
  service has `RWFW_RUN_MIGRATIONS: "0"`, or migrations run in a separate step, that step goes first.
- The Dockerfile sets `RWFW__JOBS__APP_NAME` to the app's package: the worker records the app and the
  environment in the queues it serves, and refuses a database another app's worker uses.
- A `HEALTHCHECK` on the image would mark the worker unhealthy, and Coolify then fails the deploy: turn it
  off on the worker service.
- The scheduler runs in the `worker` and `all` roles, never in `web`. Any number of workers may run it; each
  time runs once across them ([SCHEDULE.md](SCHEDULE.md)). A `web`-only deploy runs no schedule, and the
  watcher's alarm says so.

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
- `crates/rwfw-cli/template-assets/` links to the dogfood layouts, components, auth templates and vendored
  JS that `rwfw new app` embeds.

Tests check that every link resolves to a non-empty file. On Windows, a Git clone without
`core.symlinks` turns each link into a text file holding the path, and those builds break; the crates on
crates.io carry real files and are not affected.
