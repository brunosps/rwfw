# CLI Contract

Version target: `0.1.0-alpha.40`.

## App Lifecycle

```bash
rwfw new app demo --example blog --rwfw-path /path/to/rwfw
rwfw dev
rwfw build
rwfw migrate
rwfw migrate status
rwfw migrate rollback [--step N] [--force]
rwfw seed admin --email admin@example.com --password rwfw-admin-123
rwfw auth sso add keycloak --provider keycloak --issuer-url http://localhost:8081/realms/rwfw --client-id-env KEYCLOAK_CLIENT_ID --client-secret-env KEYCLOAK_CLIENT_SECRET
```

`rwfw dev` runs the generated app locally with `RWFW_ENV=development`. It uses
`cargo-watch` for Rust auto-restart when available, falls back to `cargo run`
when not installed, and relies on RWFW live reload for templates/CSS. It does
not require npm, Node, or a JavaScript bundler.

`rwfw new app <name>` writes to `./<kebab-name>`; `rwfw new app .` writes to the current directory and
takes the app name from the folder name. The target must not exist yet or be empty — a directory holding
only `.git` (fresh `git init` or clone) counts as empty. Anything else is refused before any file is written.

The generated app compiles only the chosen database driver (`--database postgres|sqlite`): its framework
dependencies use `default-features = false` with that feature, plus `oidc` for `mod-auth`. See
`docs/DISTRIBUTION.md` for the feature list.

`rwfw new app` and `rwfw new example` support these app templates:

- `--example blog`: editorial/blog CMS with public posts and protected admin post management.
- `--example ecommerce`: storefront/cart/checkout example.

Dependency source flags are mutually exclusive:

- `--rwfw-path /path/to/rwfw`: local framework checkout, preferred for framework development.
- `--rwfw-git https://github.com/brunosps/rwfw --rwfw-tag v0.1.0-alpha.40`: a Git tag.
- `--rwfw-version =0.1.0-alpha.40`: a crates.io version requirement, written as given.

With none of them, `rwfw new app` uses `RWFW_FRAMEWORK_PATH`, then the RWFW checkout it runs inside, then
`RWFW_FRAMEWORK_GIT` + `RWFW_FRAMEWORK_TAG`, and otherwise the crates.io release of the CLI itself, pinned
exactly (`=0.1.0-alpha.40`).

## Module and Scaffold

```bash
rwfw new module billing
rwfw generate model Product --module billing --fields "name:string price:decimal"
rwfw generate scaffold Product --module billing name:string summary:text? price:decimal active:bool
rwfw generate migration add_due_date --module billing
```

`rwfw migrate`, `status` and `rollback` run inside the app's binary (`cargo run -p <app> -- __rwfw
migrate`, `migrate:status`, `migrate:rollback`), whose `main.rs` hands them to `rwfw_core::command`. An app
whose `main.rs` predates them still migrates; `status` and `rollback` tell it which lines to add
(UPGRADING.md). `rollback` undoes the last batch, or the last N migrations with `--step`, and refuses when
one of them has no down; with `env: production` it needs `--force`. `rwfw docs modules`, "Migrations",
explains them.

`rwfw generate migration <name> --module <module>` writes an empty migration (`.sql`, `.sqlite.sql`,
`.down.sql`) and its entry at the end of the module's `migrations()`.

## Mail

```bash
rwfw mail list [--state failed] [--to ana@example.com] [--mailable billing.receipt] [--since 1h]
rwfw mail show <id>
rwfw mail retry <id> [--force]
rwfw mail send-test --to you@example.com [--transport relay]
```

Like `rwfw jobs` and `rwfw cache`, these run inside the app's binary (`__rwfw mail:list` and the others),
which reads the config and the ledger `rwfw_mails`; `send-test` builds only the transport and sends a fixed
message straight through it, without the queue. `rwfw docs mail`, "Commands", explains them.

## Storage

```bash
rwfw storage check            # every disk of the storage: section
rwfw storage check media      # one disk
```

It runs inside the app's binary (`__rwfw storage:check`), with the app's config and credentials, and talks
to the provider: it writes, reads and deletes a probe on each disk, and on S3 also checks the bucket and,
with `direct_upload`, its CORS from the origin of `app.url`. It checks every disk, prints `FAILED` and the
error for each one that fails, and then exits non-zero.
`rwfw docs storage`, "Maintenance", explains it.

## Features

```bash
rwfw features list
rwfw features on new-checkout [other-feature] [--reason "approved in staging"]
rwfw features off new-checkout
rwfw features reset new-checkout      # the value of the code again
```

They run inside the app's binary (`__rwfw features:list` and the others), where the features are declared, and
change the table `rwfw_features`. `on` and `off` refuse a name the app does not declare, and print the value
before and after. `rwfw docs features` explains them.

## Guides and Coding Agents

```bash
rwfw docs                 # list the guides of the RWFW version in Cargo.lock
rwfw docs modules         # print one guide as Markdown
rwfw docs --path          # print the folder that holds them
rwfw agents sync          # write or refresh AGENTS.md, CLAUDE.md and the rwfw-* skills
rwfw agents sync --dir path/to/app
```

`rwfw docs` runs `cargo metadata` in the current folder and reads the guides packaged in the `rwfw-core`
it resolved (`<rwfw-core>/docs/`), so they match the version in `Cargo.lock` whatever the source and
whatever `rwfw-cli` binary runs. A topic is the guide's file name in lowercase with `_` turned into `-`
(`CLI_CONTRACT.md` is `cli-contract`); an unknown topic lists the valid ones. The listing starts with the
version and its source, for example `RWFW 0.1.0-alpha.40 (crates.io)`; a guide prints with nothing around
it. It fails when the project resolves more than one `rwfw-core` (listing each, with its source) and when
it resolves none. A release from before the guides moved into the crate (alpha.8 and older) is read from the
Git or path checkout; from crates.io, the error links the release tag on GitHub.

`rwfw agents sync` works in the nearest folder with `rwfw.toml` (or `--dir`):

- `AGENTS.md` and `CLAUDE.md`: created with the RWFW block when missing; otherwise the block between
  `<!-- rwfw:start -->` and `<!-- rwfw:end -->` is appended or replaced, and nothing outside the markers
  changes. Broken markers (one without the other, or two blocks) are an error.
- `.agents/skills/rwfw-*/SKILL.md` and `.claude/skills/rwfw-*/SKILL.md`: written when missing or when they
  carry `<!-- rwfw:generated -->`. A `rwfw-*` skill without the marker is the user's and is skipped; a
  generated one RWFW no longer ships is removed. Other skills are never touched.
- A second run changes nothing. Each file is listed as `created`, `updated`, `unchanged`, `removed` or
  `skipped`.

`rwfw new app` runs the same code, so a new app starts with the block and the skills.

## Auth and SSO

```bash
rwfw auth create-admin --email admin@example.com --password rwfw-admin-123
rwfw auth sso add keycloak \
  --provider keycloak \
  --issuer-url http://localhost:8081/realms/rwfw \
  --client-id-env KEYCLOAK_CLIENT_ID \
  --client-secret-env KEYCLOAK_CLIENT_SECRET
```

`auth sso add` writes OIDC provider config into the generated app, keeps secrets in env vars, and supports `oidc`, `keycloak`, and `azure-b2c` provider presets.

```bash
rwfw auth org-sso list
rwfw auth org-sso confirm-domain 42 acme.com --issuer https://acme.okta.com --by marina@example.com
rwfw auth org-sso remove-domain 42 acme.com --by marina@example.com
```

They run inside the app's binary (`__rwfw auth:org-sso`): which email domains the provider of each organization speaks
for ([SSO.md](SSO.md#the-sign-in-of-each-organization)).

## Roles on a Resource

```bash
rwfw authz roles project 7                              # who has which role, and from where
rwfw authz grant vault 7 ana@example.com admin
rwfw authz revoke vault 7 ana@example.com admin --tenant acme
```

They run inside the app's binary (`__rwfw authz:roles` and the others), which builds the app, because only
`build_app` declares the resource types. The first argument is the type's `KIND`, and the second the id in its
table. `grant` and `revoke` write only `rwfw_memberships`: they refuse a type that keeps its memberships in a
table of the app, an unknown role, and an email without a user; `grant` also refuses an id without a row. Each
says the tenant it wrote in, since a role in another tenant counts for nothing, and exits zero when there was
nothing to change. `rwfw docs auth` explains them.

## API Tokens

```bash
rwfw api-tokens list                                    # the ones not revoked
rwfw api-tokens list --kind project --resource 7 --all  # the revoked ones too
rwfw api-tokens list --user ana@example.com --tenant acme
rwfw api-tokens revoke <id> --reason "leaked in a log" --force
```

For support. They run inside the app's binary (`__rwfw api-tokens:list` and `api-tokens:revoke`), which builds
the app, and both fail when `api_tokens.enabled` is off. `list` shows each token's state, with the reason of a
stopped one, and never a value or its hash, only the start of the value. `--user` takes an email or an id and
keeps that account's personal tokens. It shows up to 200 and says when there are more. `revoke` takes the
token's id: with `env: production` it only says what it would do and fails, unless `--force`. A token already
revoked is not an error, an unknown id is. Nobody is told of what is done from the command line.
`rwfw docs api-tokens` explains them.

## Field Syntax

- Required field: `name:string`.
- Optional field: `summary:text?` or `summary?:text`.
- Supported types: `string`, `text`, `int`, `integer`, `decimal`, `float`, `bool`, `boolean`, `uuid`, `date`, `datetime`, `timestamp`.

## Scaffold Output

`rwfw generate scaffold` creates:

- SeaORM model, on the table `<module>_<resource>` (`blog_products`), without a schema.
- One module-owned SQL migration, with its SQLite twin (`.sqlite.sql`) and its down (`.down.sql`,
  `DROP TABLE IF EXISTS`). The version is the UTC date and time.
- The model's factory in `src/factories/`, behind the module's `testing` feature, and the line that turns
  the feature on in the dev-dependencies of `crates/app` (`rwfw docs testing`, "Factories").
  `rwfw generate model` writes the model, the migrations and the factory too.
- Repository with `find_by_id`, searchable/paginated `find_all`, `create`, `update`, and `delete`.
- Create/update/delete use-cases with validation and type parsing.
- Protected Axum routes.
- MiniJinja `.html.j2` index, create, edit, and show templates plus a reusable form partial (server-rendered Hotwire, no npm).
- Flash confirmations after create, update, and delete.
- A test of the pages and forms in `crates/app/tests/<module>_<resource>.rs`, on the factory: list, show,
  create, errors, update, delete and the permission. An existing file is left alone.

## Non-Goals For This Alpha

- Publishing to crates.io as the default installation path.
- Supporting every database backend.
- Overwriting existing generated files.
- Fully abstracting frontend choices.
