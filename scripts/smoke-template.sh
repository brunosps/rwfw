#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/rwfw-template-smoke.XXXXXX")"
APP_NAME="${RWFW_SMOKE_APP_NAME:-sample-shop}"
ADMIN_EMAIL="${RWFW_SMOKE_ADMIN_EMAIL:-admin@example.com}"
ADMIN_PASSWORD="${RWFW_SMOKE_ADMIN_PASSWORD:-rwfw-admin-123}"
export CARGO_TARGET_DIR="${RWFW_SMOKE_TARGET_DIR:-$ROOT_DIR/target/smoke-template}"

cleanup() {
  if [[ -n "${DEV_PID:-}" ]]; then
    kill "$DEV_PID" >/dev/null 2>&1 || true
  fi

  if [[ -d "$TMP_DIR/$APP_NAME" ]] && command -v docker >/dev/null 2>&1; then
    (
      cd "$TMP_DIR/$APP_NAME"
      docker compose -f compose.dev.yaml down -v >/dev/null 2>&1 || true
    )
  fi

  if [[ "${RWFW_SMOKE_KEEP_TMP:-0}" != "1" ]]; then
    for _ in 1 2 3; do
      rm -rf "$TMP_DIR" 2>/dev/null && break
      sleep 1
    done
    if [[ -d "$TMP_DIR" ]]; then
      echo "Could not remove smoke workspace: $TMP_DIR" >&2
    fi
  else
    echo "Kept smoke workspace: $TMP_DIR"
  fi
}
trap cleanup EXIT

pick_port() {
  local candidate
  while true; do
    candidate="$((30000 + RANDOM % 20000))"
    if ! ss -ltn 2>/dev/null | awk '{print $4}' | grep -q ":${candidate}$"; then
      echo "$candidate"
      return
    fi
  done
}

wait_for_url() {
  local url="$1"
  local attempts="${2:-60}"

  for _ in $(seq 1 "$attempts"); do
    if curl -fsS "$url" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done

  echo "Timed out waiting for $url" >&2
  return 1
}

run_rwfw() {
  cargo run --manifest-path "$ROOT_DIR/Cargo.toml" -p rwfw-cli -- "$@"
}

echo "Smoke workspace: $TMP_DIR"

cd "$TMP_DIR"
run_rwfw new app "$APP_NAME" --rwfw-path "$ROOT_DIR"

cd "$TMP_DIR/$APP_NAME"
test -f Dockerfile
test -f Dockerfile.prod
test -f compose.yaml
test -f compose.dev.yaml
test -f docker/entrypoint.sh
test -f .rwfw/templates/page_show.html.j2.tera
# The scaffold's factory, test and SQLite migration come with the app (R14a).
for template in factory.rs.tera test.rs.tera migration.sqlite.sql.tera migration.down.sql.tera; do
  test -f ".rwfw/templates/$template"
done
grep -q "rwfw seed admin" README.md
# The sign-in pages and mails come from mod-auth's crate (R22a): no copy in the app, and the four
# features that mail are on in development and in production.
test ! -e crates/app/web/templates/auth/login.html.j2
test ! -e crates/app/web/templates/auth/register.html.j2
for config in config/development.yaml config/production.yaml; do
  for line in "password_reset: true" "invites: true" "email_confirmation: required" "email_change: true"; do
    grep -q "  $line" "$config"
  done
done
grep -q "RWFW_SECRET_KEY" README.md

# Agent instructions and the guides of the pinned RWFW (R02).
for file in AGENTS.md CLAUDE.md; do
  grep -q "<!-- rwfw:start -->" "$file"
done
for skill in rwfw-module rwfw-frontend rwfw-auth rwfw-scaffold rwfw-testing rwfw-upgrade; do
  test -f ".agents/skills/$skill/SKILL.md"
  test -f ".claude/skills/$skill/SKILL.md"
done
run_rwfw agents sync >"$TMP_DIR/agents-sync.log"
if grep -Eq "^ +(created|updated|removed) " "$TMP_DIR/agents-sync.log"; then
  echo "rwfw agents sync changed a freshly generated app:" >&2
  cat "$TMP_DIR/agents-sync.log" >&2
  exit 1
fi
run_rwfw docs >"$TMP_DIR/docs.txt"
for topic in architecture auth cache changelog cli-contract distribution events frontend limits mail modules reactive \
  sockets sso template-contract testing upgrading; do
  grep -Eq "^  $topic " "$TMP_DIR/docs.txt"
done
run_rwfw docs auth | cmp - "$ROOT_DIR/docs/AUTH.md"
test "$(run_rwfw docs --path)" -ef "$ROOT_DIR/crates/rwfw-core/docs"

cargo check

run_rwfw new module billing
# The module declares its rate limits and budgets in an empty `limits.rs` (R21).
test -f crates/modules/billing/src/limits.rs
# Its events and listeners, empty, declared in lib.rs (R24).
test -f crates/modules/billing/src/events.rs
test -f crates/modules/billing/src/listeners.rs
grep -q '^pub mod events;' crates/modules/billing/src/lib.rs
grep -q '^pub mod listeners;' crates/modules/billing/src/lib.rs
grep -q "limits::declare(l)" crates/modules/billing/src/lib.rs
# Its templates go in the binary, and a new one rebuilds it (R22a).
grep -q 'embed_templates!("web/templates")' crates/modules/billing/src/lib.rs
grep -q "rerun-if-changed=web/templates" crates/modules/billing/build.rs
cargo check
printf '%s\n' "<p>{{ route('/billing') }}</p>" >crates/modules/billing/web/templates/added.html.j2
cargo check

# The desktop shell (R22a) turns off what sends mail, with any database. Its build needs
# webkit2gtk, which the CI does not install: it runs where the library is.
(
  cd "$TMP_DIR"
  run_rwfw new app "$APP_NAME-tauri" --tauri --rwfw-path "$ROOT_DIR"
  cd "$TMP_DIR/$APP_NAME-tauri"
  for feature in password_reset invites email_change; do
    grep -q "with_override(\"auth.$feature\", false)" src-tauri/src/main.rs
  done
  grep -q 'with_override("auth.email_confirmation", "off")' src-tauri/src/main.rs
  # `tauri::generate_context!` does not build without the window's icon.
  test -f src-tauri/icons/icon.png
  if pkg-config --exists webkit2gtk-4.1 2>/dev/null; then
    cargo check -p "$APP_NAME-tauri-desktop"
  else
    echo "Skipping the desktop build: webkit2gtk-4.1 is not installed"
  fi
)

PRODUCT_FIELDS=(
  name:string
  summary:text?
  description:text
  active:bool
  price:decimal
  available_on:date
  published_at:datetime
)
run_rwfw generate scaffold Product --module blog "${PRODUCT_FIELDS[@]}"

# The scaffold's files; tests of scaffolds come in their own file.
check_scaffold() {
  test -f crates/modules/blog/web/templates/products/show.html.j2
  test -f 'crates/modules/blog/src/routes/products/[id].rs'
  grep -q "DOUBLE PRECISION" crates/modules/blog/src/migrations/*_create_products.sql
  grep -q "summary TEXT" crates/modules/blog/src/migrations/*_create_products.sql
  grep -q "DATE NOT NULL" crates/modules/blog/src/migrations/*_create_products.sql
  # The table has the module's prefix and no schema, with a SQLite twin (R14a).
  grep -q "CREATE TABLE IF NOT EXISTS blog_products" crates/modules/blog/src/migrations/*_create_products.sql
  if grep -q "CREATE SCHEMA" crates/modules/blog/src/migrations/*_create_products.sql; then
    echo "the scaffold's migration creates a schema" >&2
    exit 1
  fi
  grep -q "id INTEGER PRIMARY KEY AUTOINCREMENT" crates/modules/blog/src/migrations/*_create_products.sqlite.sql
  grep -q 'table_name = "blog_products"' crates/modules/blog/src/models/product.rs
  # The down the rollback runs (R15).
  grep -q "DROP TABLE IF EXISTS blog_products" crates/modules/blog/src/migrations/*_create_products.down.sql
  grep -q '_create_products.down.sql"))' crates/modules/blog/src/migrations/mod.rs
  # The factory, behind the module's `testing` feature, and the test that uses it (R14a).
  grep -q "pub struct ProductFactory" crates/modules/blog/src/factories/product.rs
  grep -q 'testing = \["rwfw-core/testing"\]' crates/modules/blog/Cargo.toml
  grep -q 'mod-blog = { path = "../modules/blog", features = \["testing"\] }' crates/app/Cargo.toml
  grep -q "ProductFactory::new()" crates/app/tests/blog_products.rs
}
check_scaffold
# Update and delete use the real methods; the forms carry `_method` (R06).
grep -q "routing::get(get).put(put).delete(delete)" 'crates/modules/blog/src/routes/products/[id].rs'
grep -q 'set method = "put"' crates/modules/blog/web/templates/products/edit.html.j2
grep -q 'name="_method" value="delete"' crates/modules/blog/web/templates/products/show.html.j2
# The scaffold form validates live, with a place for each error (R13).
grep -q 'data-controller="precognition"' crates/modules/blog/web/templates/products/_form.html.j2
grep -q 'data-precognition-error-for="name"' crates/modules/blog/web/templates/products/_form.html.j2
# Links and redirects name their route; the boot checks them (R07).
grep -q "route('/blog/products/{id}', id=item.id)" crates/modules/blog/web/templates/products/show.html.j2
grep -q 'route!("/blog/products")' 'crates/modules/blog/src/routes/products/[id].rs'
# The app ships <x-lazy> and <x-poll> with their controllers, registered in boot.js (R08).
test -f crates/app/web/templates/components/lazy/index.html.j2
test -f crates/app/web/templates/components/poll/index.html.j2
grep -q 'register("lazy", LazyController)' crates/app/web/assets/boot.js
grep -q 'register("poll", PollController)' crates/app/web/assets/boot.js
test -f crates/app/web/assets/lazy.js
test -f crates/app/web/assets/poll.js
# Live validation: the controller, registered in boot.js, and the place of the error in
# <x-field> (R13).
grep -q 'register("precognition", PrecognitionController)' crates/app/web/assets/boot.js
test -f crates/app/web/assets/precognition.js
grep -q 'data-precognition-error-for="{{ name }}"' crates/app/web/templates/components/field/index.html.j2
# The layout links its CSS and JS through asset(), which versions the URL, and Turbo
# reloads the page when they change (R09).
grep -q "href=\"{{ asset('app.css') }}\" data-turbo-track=\"reload\"" crates/app/web/templates/layouts/base.html.j2
grep -q "src=\"{{ asset('boot.js') }}\" data-turbo-track=\"reload\"" crates/app/web/templates/layouts/base.html.j2
# The layout writes the import map from vendor.lock, before the page's head block (R11).
grep -qF '{{ importmap(preload=["@hotwired/turbo", "@hotwired/stimulus"]) }}' crates/app/web/templates/layouts/base.html.j2
# The vendored files and their lock agree (R10).
grep -q "rwfw vendor verify" crates/app/web/vendor.lock
run_rwfw vendor verify
cargo check

# The app comes with tests that run it in memory, each on a database of its own (R14): on
# the Postgres that config/test.yaml names (the dev compose of RWFW, on 54329), or the one in
# RWFW_TEST_DATABASE_URL. RWFW_SMOKE_SKIP_TESTS=1 skips them.
test -f config/test.yaml
test -f crates/app/tests/home.rs
# On Postgres the app acts as a role that owns nothing, so row-level security applies to it, in
# its tests too (R17).
grep -q 'runtime_role: "' config/development.yaml
grep -q 'runtime_role: "' config/test.yaml
grep -q 'runtime_role: "' config/production.yaml
# SQL takes values as parameters (R16): the guard test comes with the app, and runs with the rest.
grep -q "assert_sql_is_bound" crates/app/tests/sql_guard.rs
grep -q '#\[rwfw_macros::test\]' crates/app/tests/blog.rs
if [[ "${RWFW_SMOKE_SKIP_TESTS:-0}" != "1" ]]; then
  cargo test --workspace
  # The same tests on an app that runs on SQLite, which needs no server.
  (
    cd "$TMP_DIR"
    run_rwfw new app "$APP_NAME-sqlite" --database sqlite --rwfw-path "$ROOT_DIR"
    cd "$TMP_DIR/$APP_NAME-sqlite"
    test -f config/test.yaml
    if grep -q "^database:" config/test.yaml; then
      echo "config/test.yaml of a SQLite app names a database" >&2
      exit 1
    fi
    if grep -q "runtime_role" config/*.yaml; then
      echo "a SQLite app has a runtime_role" >&2
      exit 1
    fi
    # The CLI that `run_rwfw` just built, called as it is: through `cargo run`, each command
    # would rebuild the CLI and then the app, which share the target folder.
    rwfw_bin() {
      "$CARGO_TARGET_DIR/debug/rwfw" "$@"
    }
    # The app's own tables first, so the scaffold below is a batch of its own (R15).
    rwfw_bin migrate
    # The same scaffold, whose migration has a SQLite twin (R14a).
    run_rwfw generate scaffold Product --module blog "${PRODUCT_FIELDS[@]}"
    check_scaffold
    # The CI points RWFW_TEST_DATABASE_URL at its Postgres, which an app built for SQLite
    # refuses.
    env -u RWFW_TEST_DATABASE_URL cargo test --workspace

    # Migrations go both ways (R15): status, the rollback of the last batch, migrate again.
    product_status() {
      rwfw_bin migrate status | awk '$3 == "create_products_table" { print $4, $5, $6 }'
    }
    rwfw_bin migrate
    test "$(product_status)" = "applied 2 yes"
    rwfw_bin migrate rollback
    test "$(product_status)" = "pending - yes"
    rwfw_bin migrate
    test "$(product_status)" = "applied 2 yes"
    # The first batch has the auth tables, which have no down: the rollback refuses it whole.
    rwfw_bin migrate rollback
    if rwfw_bin migrate rollback >"$TMP_DIR/rollback.log" 2>&1; then
      echo "rollback undid the first batch, which has migrations without a down" >&2
      exit 1
    fi
    grep -q "has no down migration" "$TMP_DIR/rollback.log"
    grep -q "Nothing was rolled back." "$TMP_DIR/rollback.log"
    # A migration from `rwfw generate migration` compiles, runs and rolls back.
    rwfw_bin generate migration add_product_sku --module blog
    rwfw_bin migrate
    rwfw_bin migrate status | grep -Eq '^blog +[0-9]{14} +add_product_sku +applied +[0-9]+ +yes$'
    rwfw_bin migrate rollback --step 1
    rwfw_bin migrate status | grep -Eq '^blog +[0-9]{14} +add_product_sku +pending +- +yes$'
  )
fi

# Generated apps are npm-free (Hotwire + MiniJinja). RWFW_SMOKE_SKIP_NPM is kept
# for CI compatibility; with it set we stop after the cargo checks above.
if [[ "${RWFW_SMOKE_SKIP_NPM:-0}" == "1" ]]; then
  echo "Skipping runtime smoke checks because RWFW_SMOKE_SKIP_NPM=1"
  exit 0
fi

if [[ "${RWFW_SMOKE_SKIP_DOCKER:-0}" == "1" ]]; then
  echo "Skipping docker smoke checks because RWFW_SMOKE_SKIP_DOCKER=1"
  exit 0
fi

if ! command -v docker >/dev/null 2>&1 || ! docker compose version >/dev/null 2>&1; then
  echo "Skipping docker smoke checks because docker compose is not available"
  exit 0
fi

export RWFW_DEV_DB_PORT="${RWFW_DEV_DB_PORT:-$(pick_port)}"
export RWFW_PGADMIN_PORT="${RWFW_PGADMIN_PORT:-$(pick_port)}"
export RWFW_MAILPIT_SMTP_PORT="${RWFW_MAILPIT_SMTP_PORT:-$(pick_port)}"
export RWFW_MAILPIT_UI_PORT="${RWFW_MAILPIT_UI_PORT:-$(pick_port)}"
# The app's Mailpit transport goes with the port compose gives Mailpit.
export RWFW__MAIL__TRANSPORTS__MAILPIT__PORT="$RWFW_MAILPIT_SMTP_PORT"
export RWFW_APP_PORT="${RWFW_APP_PORT:-$(pick_port)}"
export RWFW__DATABASE__URL="postgres://rwfw:rwfw@localhost:${RWFW_DEV_DB_PORT}/${APP_NAME//-/_}_dev"
export RWFW__SERVER__PORT="$RWFW_APP_PORT"

docker compose -f compose.dev.yaml up -d
run_rwfw migrate
run_rwfw seed admin --email "$ADMIN_EMAIL" --password "$ADMIN_PASSWORD" --update-password

RWFW__DATABASE__URL="$RWFW__DATABASE__URL" \
RWFW__SERVER__PORT="$RWFW_APP_PORT" \
run_rwfw dev >"$TMP_DIR/rwfw-dev.log" 2>&1 &
DEV_PID="$!"

wait_for_url "http://localhost:${RWFW_APP_PORT}/health"
wait_for_url "http://localhost:${RWFW_APP_PORT}/"
# Server-rendered HTML pages (no client bundle, no SSR node process).
curl -fsS "http://localhost:${RWFW_APP_PORT}/blog/posts" | grep -q "Posts"
curl -fsS "http://localhost:${RWFW_APP_PORT}/vendor/turbo.min.js" >/dev/null
curl -fsS "http://localhost:${RWFW_APP_PORT}/assets/app.css" >/dev/null
# The versioned URL the page links is cached as immutable (R09).
CSS_URL="$(curl -fsS "http://localhost:${RWFW_APP_PORT}/blog/posts" | grep -o '/assets/app.css?v=[0-9a-f]\{16\}' | head -n1)"
test -n "$CSS_URL"
curl -fsSI "http://localhost:${RWFW_APP_PORT}${CSS_URL}" | grep -qi '^cache-control: public, max-age=31536000, immutable'
# The import map gives Turbo its version, which is cached the same way, and the page's CSP
# lets the map run by its hash (R11).
TURBO_URL="$(curl -fsS "http://localhost:${RWFW_APP_PORT}/blog/posts" | grep -o '/vendor/turbo.min.js?v=[0-9a-f]\{16\}' | head -n1)"
test -n "$TURBO_URL"
curl -fsSI "http://localhost:${RWFW_APP_PORT}${TURBO_URL}" | grep -qi '^cache-control: public, max-age=31536000, immutable'
curl -fsSI "http://localhost:${RWFW_APP_PORT}/blog/posts" | grep -qi "^content-security-policy: .*script-src 'self' 'sha256-"

# Mail (R22): a test message straight through the Mailpit transport of
# config/development.yaml, and Mailpit's API shows it.
wait_for_url "http://localhost:${RWFW_MAILPIT_UI_PORT}/api/v1/messages"
run_rwfw mail send-test --to smoke@example.com | grep -q "Sent: the transport took it"
curl -fsS "http://localhost:${RWFW_MAILPIT_UI_PORT}/api/v1/messages" | grep -q "smoke@example.com"

# Password reset (R22a): the JSON request goes through the worker of `rwfw dev`, and the link
# lands in Mailpit. The login page, from mod-auth's crate, links to it.
curl -fsS "http://localhost:${RWFW_APP_PORT}/auth/login" | grep -q "Forgot your password?"
curl -fsS -X POST -H 'content-type: application/json' \
  -d "{\"email\": \"$ADMIN_EMAIL\"}" \
  "http://localhost:${RWFW_APP_PORT}/auth/password/forgot" | grep -q '"accepted"'
reset_mail_arrived() {
  curl -fsS "http://localhost:${RWFW_MAILPIT_UI_PORT}/api/v1/search?query=subject:%22Reset%20your%20password%22" \
    | grep -q "$ADMIN_EMAIL"
}
for _ in $(seq 1 60); do
  reset_mail_arrived && break
  sleep 1
done
reset_mail_arrived

echo "Template smoke test passed."
