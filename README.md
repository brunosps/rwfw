# RWFW

RWFW is a Rust web framework distributed through a CLI and [crates.io](https://crates.io/crates/rwfw-core). It is in alpha: each release may break the previous one, and [UPGRADING.md](UPGRADING.md) lists what to change.

The CLI generates a runnable starter application, while the framework crates provide the reusable runtime pieces: modules, routing, migrations, auth, server-side rendering with MiniJinja templates, Hotwire (Turbo + Stimulus), flash messages, and code generation conventions — with **zero npm/Node** in the frontend.

## Documentation

- [Roadmap (what RWFW is taking from Laravel Rust, in order)](docs/ROADMAP.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Modules (routes, migrations, permissions, templates)](docs/MODULES.md)
- [Frontend guide (Hotwire + MiniJinja, zero npm)](docs/FRONTEND.md)
- [Messages by locale and error pages](docs/I18N.md)
- [CLI contract](docs/CLI_CONTRACT.md)
- [Auth: sessions and sign-in routes](docs/AUTH.md)
- [Two-step sign-in and confirmation](docs/SECOND_FACTOR.md)
- [API tokens](docs/API_TOKENS.md)
- [SSO / OIDC](docs/SSO.md)
- [Scaffold template contract](docs/TEMPLATE_CONTRACT.md)
- [Distribution plan](docs/DISTRIBUTION.md)

## Distribution Model

- `rwfw-cli` is the product entrypoint. Developers use `rwfw new app`, `rwfw dev`, `rwfw migrate`, `rwfw seed admin`, `rwfw auth sso add`, and `rwfw generate scaffold`.
- Generated apps are starter applications, not throwaway demos. They include Docker, PostgreSQL, pgAdmin, production build files, local scaffold templates, auth pages, and a selectable example: `--example blog` or `--example ecommerce`.
- Generated apps depend on the framework crates from crates.io by default, pinned to the CLI's version. `--rwfw-git` + `--rwfw-tag` pins a Git tag instead, and `--rwfw-path` a local checkout for framework development.
- Project-local templates live in `.rwfw/templates` inside every generated app. Teams can customize scaffold output without forking the CLI.

## Local Framework Workflow

```bash
cargo check --workspace
```

There is **no frontend build step**: the dogfood and generated apps render server-side (Hotwire + MiniJinja)
with vendored Turbo/Stimulus, so `cargo` is the only toolchain you need. See the
[Frontend guide](docs/FRONTEND.md). To run the integration tests, point `RWFW_TEST_DATABASE_URL` at a
Postgres instance (e.g. `docker compose -f compose.dev.yaml up -d db`) and run `cargo test --workspace`.

Generate a test application from this checkout:

```bash
mkdir -p /tmp/rwfw-test
cd /tmp/rwfw-test
cargo run --manifest-path /home/bruno/code/rwfw/Cargo.toml -p rwfw-cli -- \
  new app demo-app --example blog --rwfw-path /home/bruno/code/rwfw
```

Inside the generated app:

```bash
docker compose -f compose.dev.yaml up -d
cargo run --manifest-path /home/bruno/code/rwfw/Cargo.toml -p rwfw-cli -- migrate
cargo run --manifest-path /home/bruno/code/rwfw/Cargo.toml -p rwfw-cli -- \
  seed admin --email admin@example.com --password rwfw-admin-123
cargo run --manifest-path /home/bruno/code/rwfw/Cargo.toml -p rwfw-cli -- dev
```

`rwfw dev` runs the app locally in Cargo's `dev` profile. Templates and CSS
live reload in the browser; Rust code auto-restarts when `cargo-watch` is
installed and falls back to plain `cargo run` otherwise.

## Install

Cargo skips pre-releases unless you name one, so ask for the version:

```bash
cargo install rwfw-cli --version 0.1.0-alpha.37
rwfw new app demo-app --example blog
```

The generated app depends on the crates.io release that matches the CLI, pinned exactly
(`version = "=0.1.0-alpha.37"`), because alphas break each other. To upgrade, change that pin on every
RWFW crate and follow [UPGRADING.md](UPGRADING.md).

A Git tag works too:

```bash
cargo install --git https://github.com/brunosps/rwfw --tag v0.1.0-alpha.37 rwfw-cli
rwfw new app demo-app --example ecommerce \
  --rwfw-git https://github.com/brunosps/rwfw \
  --rwfw-tag v0.1.0-alpha.37
```

Published crates: `rwfw-core`, `rwfw-shared`, `rwfw-macros`, `mod-auth`, `rwfw-tauri` and `rwfw-cli`.
How a release is cut is in [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md#releasing).

Inside an app, `rwfw docs` lists the guides of the RWFW version in its `Cargo.lock` and `rwfw docs <topic>`
prints one. Generated apps carry `AGENTS.md`, `CLAUDE.md` and `rwfw-*` skills that point coding agents
there; `rwfw agents sync` adds or refreshes them in an existing app.

## SSO / OIDC

RWFW auth supports OpenID Connect SSO for providers such as Keycloak and Azure AD B2C:

```bash
rwfw auth sso add keycloak \
  --provider keycloak \
  --issuer-url http://localhost:8081/realms/rwfw \
  --client-id-env KEYCLOAK_CLIENT_ID \
  --client-secret-env KEYCLOAK_CLIENT_SECRET
```

The command updates app config and `.env.example`. Runtime secrets stay in env vars.

## Smoke Test

The template smoke test generates a fresh app, checks scaffold output, `cargo check`s the app plus a
generated module and a `Product` scaffold, and — when not skipped — starts Docker, runs migrations and the
admin seed, and curls the **server-rendered** pages (`/blog/posts`, `/vendor/turbo.min.js`, `/assets/app.css`).
There is no npm/Node step.

```bash
scripts/smoke-template.sh
```

This script is the release gate for generated app distribution. CI runs it with Docker disabled.

Useful switches:

```bash
RWFW_SMOKE_SKIP_NPM=1 scripts/smoke-template.sh     # stop after the cargo checks (CI default)
RWFW_SMOKE_SKIP_DOCKER=1 scripts/smoke-template.sh  # skip the Docker + runtime checks
RWFW_SMOKE_KEEP_TMP=1 scripts/smoke-template.sh     # keep the generated app for inspection
```

## Production

Generated apps include `Dockerfile.prod` and `compose.yaml`. The production image is **Rust-only** (no Node stage): it builds the binary with `cargo build --release` and serves the Hotwire web assets — MiniJinja templates, vendored Turbo/Stimulus under `/vendor`, and the compiled `app.css` under `/assets` — from the app's `web/` directory.

```bash
docker compose up --build
```

Use the production image for release validation and deployment, not as the
normal edit/run development loop.

Set `RWFW_RUN_MIGRATIONS=0` if migrations should be handled by external deployment automation.
