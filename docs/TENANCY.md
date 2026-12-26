# Tenancy

An app with tenants (accounts, vaults, organizations, condominiums) keeps every tenant's rows in
the same tables, with a column that says whose a row is. Filtering by that column in every query
works until one query forgets it. RWFW puts the filter in Postgres instead: row-level security
(RLS) on the tenant's tables, a policy that compares the column with the request's tenant, and a
request that tells Postgres who its tenant is.

```rust
RwfwApp::new(config)
    .module(Box::new(VaultsModule))
    .scope(scope::from_path::<Uuid>("vault_id").check(member_of_vault))
```

```rust
async fn show(db: ScopedDb, Path((_, id)): Path<(Uuid, Uuid)>) -> Result<Html<String>, AppError> {
    let item = sql!("SELECT * FROM items WHERE id = {id}")
        .optional(&db)
        .await?
        .ok_or_else(|| AppError::NotFound("item".into()))?;
    // ...
}
```

The query has no `vault_id` in it. If `id` belongs to another vault, Postgres does not show the
row, and the handler answers 404 as for an id that does not exist.

The database keeps the tenants apart only on Postgres. On SQLite the scope reaches the resolver
and the code, and the tables show every row ([SQLite](#sqlite)).

## The runtime role

A superuser ignores row-level security, and the `rwfw` login of the dev compose is a superuser. So
the app acts as another role, which owns nothing:

```yaml
database:
  url: "postgres://rwfw:rwfw@localhost:54329/coffrebox"
  runtime_role: coffrebox_runtime
```

- **The app's connections act as the role.** `state.db` and the pool of the requests connect
  with the URL and ask for the role when they connect (`options=-c role=coffrebox_runtime`), so
  no query runs before the switch. `current_user` is the role; `session_user` is still the login.
- **The migrations run as the login,** the owner of the tables, and so do `rwfw migrate`,
  `rollback` and `status`. `db::connect` and the app's `run_migrations` do not change.
- **At boot, on `rwfw migrate` and in the test harness, RWFW connects as the login and:**
  - makes the role when it is missing (`CREATE ROLE coffrebox_runtime NOLOGIN NOINHERIT`), if the
    login may; otherwise it stops and shows the SQL a database admin runs;
  - checks that the login may act as the role: a superuser always may, another login needs
    `GRANT coffrebox_runtime TO login`; otherwise it stops the same way;
  - grants the role `USAGE` on the database's schemas (all but `pg_*` and `information_schema`),
    `SELECT, INSERT, UPDATE, DELETE` on their tables and views, and `USAGE, SELECT, UPDATE` on
    their sequences, also for the tables the login makes later (`ALTER DEFAULT PRIVILEGES`).
- **The role runs no DDL:** it cannot alter a table, switch row-level security off or drop a
  policy.
- **Without `runtime_role`, nothing changes:** the app connects as the login, as before R17. The
  boot then refuses a superuser login once a table is protected ([What the boot
  refuses](#what-the-boot-refuses)).

`rwfw new` writes `runtime_role: <database>_runtime` in the config of a Postgres app.

### Two logins in production

The safer setup gives the app a login of its own, without superuser, and keeps the owner's login
for the migrations:

- the app's URL is the runtime login, and `runtime_role` names that same login: the switch does
  nothing;
- `rwfw migrate` runs with the owner's URL and the same `runtime_role`, and gives the grants.

### What it protects against

It protects against the filter a query forgot and the id of another tenant in the code. It does
not protect against code that runs SQL of its own choosing. With the dev setup, an injected
`RESET ROLE` goes back to the login, a superuser; with two logins, it can still switch to the role
of [`Scope::unscoped`](#crossing-tenants-scopeunscoped). Injection is what `sql!` is for
(`rwfw docs sql`).

## Protecting a table

A migration protects the table after it makes it:

```sql
CREATE TABLE items (
    id UUID PRIMARY KEY,
    vault_id UUID NOT NULL REFERENCES vaults (id),
    title TEXT NOT NULL
);
CREATE INDEX items_vault ON items (vault_id);
SELECT rwfw_protect('items', 'vault_id');
```

`rwfw_protect(table, column)`:

- switches row-level security on (`ENABLE ROW LEVEL SECURITY`);
- adds the policy `rwfw_tenant`: a row is the scope's when `column = rwfw_tenant_id()::<the
  column's type>`, for reads (`USING`) and for writes (`WITH CHECK`). The cast is on the
  function's side, so the index on the column still serves;
- adds the policy `rwfw_unscoped`, for [`Scope::unscoped`](#crossing-tenants-scopeunscoped);
- runs again without error.

The table may have a schema: `rwfw_protect('lettrebox.mailboxes', 'account_id')`. A row whose
tenant column is `NULL` shows only to `Scope::unscoped`.

The owner of the table, the login that runs the migrations, passes the policies (there is no
`FORCE`), so a backfill in a later migration sees every tenant's rows. The boot refuses an app
whose role owns a protected table.

### A policy of the app's own

When the rule is not "the column is the tenant", `rwfw_enable(table)` does the same without
`rwfw_tenant`, and the app writes its policy. In Coffrebox an item is open to the members of its
vault:

```sql
SELECT rwfw_enable('items');
CREATE POLICY member ON items
    USING (EXISTS (
        SELECT 1 FROM vault_members m
        WHERE m.vault_id = items.vault_id
          AND m.user_id = rwfw_user_id()::uuid
          AND m.status = 'active'))
    WITH CHECK (EXISTS (
        SELECT 1 FROM vault_members m
        WHERE m.vault_id = items.vault_id
          AND m.user_id = rwfw_user_id()::uuid
          AND m.status = 'active'));
```

The policies read the scope through:

| Function | Returns |
|---|---|
| `rwfw_tenant_id()` | The scope's tenant, as `text`, or `NULL`. |
| `rwfw_user_id()` | The scope's user, as `text`, or `NULL`. |
| `rwfw_setting('app.condominio')` | One of the app's keys ([`Scope::set`](#the-scope)), or `NULL`. |

Policies add up (Postgres ORs the permissive ones), so the app's policy does not repeat the
unscoped case. Cast on the function's side (`rwfw_user_id()::uuid`), so an index on the column
serves.

### SQLite and the down

SQLite has no row-level security and no `rwfw_protect`. A migration that protects a table needs
a SQLite body without the call (`Migration::with_sqlite`, `rwfw docs modules`). The down drops the
app's own policies, then calls `rwfw_unprotect(table)`, which takes rwfw's two policies away and
switches row-level security off.

## The scope

A `Scope` is what a transaction may see: a tenant, a user and keys of the app, each optional.

```rust
let scope = Scope::new()
    .tenant(account_id)
    .user(user.id)
    .set("app.condominio", condominio);
```

- Each value goes in as text, through `Display`: a `Uuid` comes out as Postgres reads it.
- `set` takes `app.` followed by `[a-z0-9_]`, and panics on another key, like a malformed route.
  The app cannot set `rwfw.*` or a setting of Postgres.
- `scope.tenant_id()`, `scope.user_id()`, `scope.get("app.x")` and `scope.is_unscoped()` read it.
- `Debug` shows the tenant, the user and the names of the app's keys, not their values.

In a Postgres transaction the scope becomes settings local to it (`rwfw.tenant_id`,
`rwfw.user_id`, `app.*`), set in one statement when the transaction opens. They end with the
transaction, so nothing stays on a pooled connection.

## Where the scope comes from: the resolver

`RwfwApp::scope(..)` registers how a request finds its scope. It runs once per request, the
first time something asks for the scope (`ScopedDb`, the `Scope` extractor, `auth.db()`), and the
answer stays in the request. A route that asks for nothing pays nothing.

### From the path, with a check

```rust
RwfwApp::new(config).scope(scope::from_path::<Uuid>("vault_id").check(member_of_vault))
```

```rust
async fn member_of_vault(check: TenantCheck<Uuid>) -> Result<bool, AppError> {
    let Some(user) = check.user else { return Ok(false) };
    let (vault, user) = (check.tenant, user.id);
    let tx = Scope::new().user(user).begin(&check.state.db).await?;
    let found = sql!(
        "SELECT 1 AS found FROM vault_members
         WHERE vault_id = {vault} AND user_id = {user} AND status = 'active'"
    )
    .optional(&tx)
    .await?;
    Ok(found.is_some())
}
```

- The tenant comes from the route's parameter. A route without the parameter gets a scope with
  the user and no tenant.
- A parameter that does not parse as `T` answers 404.
- A check that returns `false` answers 404: to someone who is not a member, the tenant does not
  exist, which is also what the policies would show.
- An `Err` from the check goes out as it is.
- `TenantCheck` has `tenant`, `user` (the signed-in user, if any) and `state`.

The check cannot be forgotten: `.scope(scope::from_path::<Uuid>("vault_id"))` does not compile,
with "`FromPath<Uuid>` does not resolve a scope" and "a tenant from the path or a header needs
`.check(..)`".

### From a header

`scope::from_header::<T>("x-account").check(f)` is the same with a header. A missing header gives
a scope without a tenant; a header that does not parse answers 400.

### From the user

```rust
RwfwApp::new(config).scope(scope::from_user(account_of))

async fn account_of(lookup: UserLookup) -> Result<Option<Uuid>, AppError> { .. }
```

For an app with one tenant per user. The lookup gets the signed-in user and the app, and its
answer is the check. Without a signed-in user, the scope has no tenant.

### The app's own

```rust
struct Broker;

impl ScopeResolver for Broker {
    async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError> {
        let Some(condominio) = auth.header("x-broker-contexto") else {
            return Ok(Scope::new());
        };
        // check that the client may act for it, then:
        Ok(Scope::new().set("app.condominio", condominio))
    }
}
```

`Authorize` is the one of `#[input(authorize = ..)]` (`rwfw docs auth`): the request's parts, the
app's state and the signed-in user, plus `header(name)`. A resolver cannot use the request's
`ScopedDb`, which needs the scope it is making; it reads with `Scope::begin` on `state.db`.

On a route with `.guests()` (`rwfw docs auth`), a resolver may let in who is no member of the tenant by a
grant of `auth.grants()`. End that scope with `.guest_only()`: without it, an account signed in in the same
browser answers beside the grant, with any role it still has in that tenant. With an account and a guest's
cookie in the request, the resolver also runs before the layers inside the marked group: when something they
add is missing, give an empty scope or a 4xx. An error of the server becomes the answer of the request.

### No resolver, and admin

- Without `.scope(..)`, a request's scope is the signed-in user, or nothing.
- The three resolvers put the signed-in user in the scope.
- For admin routes, the app's resolver checks the platform permission and returns
  `Scope::unscoped("admin: ...")`. RWFW's `admin` role alone does not cross tenants in the
  database.

### API tokens

A request with an API token runs with the tenant of the token's resource and no user. With `from_path` or
`from_header`, another tenant is a 404 and the app's check does not run. A resolver of the app's own runs, and
the framework then puts the token's tenant; an `unscoped` scope is a 500. The table `rwfw_api_tokens` has no
row-level security, because a token is read before there is a tenant ([API_TOKENS.md](API_TOKENS.md#the-tenant)).

## In a handler: `ScopedDb`

`ScopedDb` is an extractor, and a connection: it implements sea-orm's `ConnectionTrait` and
`TransactionTrait`, so `sql!`, the entities and the repositories that take
`C: ConnectionTrait` take it as they take `state.db`.

- **One transaction per request.** It opens at the first query, with the scope, and the clones of
  the `ScopedDb` share it.
- **At the end of the request:**
  - **commit** when the handler returned `Ok`, also an `Ok` with a 4xx;
  - **rollback** when it returned `Err(AppError)`, the answer is a 5xx, or the handler panicked;
  - when the commit fails, the answer becomes a 500, so the client does not think it saved.
- **`db.commit()` and `db.rollback()`** in the middle of the handler end what was done so far; the
  next query opens another transaction with the same scope. To keep a failed attempt and still
  answer with the error:

  ```rust
  record_attempt(&db, &input).await?;
  db.commit().await?;
  return Err(AppError::BadRequest("wrong code".into()));
  ```

- **`db.begin()`** is a savepoint: its rollback undoes what came after it.
- **`db.scope()`** is the request's `Scope`.
- **The `Scope` extractor** reads the scope without opening a transaction.
- **In a rule:** `auth.db().await?` in an `#[input(check = ..)]` or `authorize` gives the
  request's `ScopedDb`, so the rule sees the tenant's rows.
- **A pool of its own.** The requests' transactions take their connections from a pool of
  `database.scope_connections` (by default `max_connections`), so a handler that holds its
  transaction and calls code that uses `state.db` does not wait on a connection it holds itself.
  Writing through `state.db` to a row the request's transaction locked still waits.
- **After the request,** a `ScopedDb` kept somewhere (a `tokio::spawn`, a struct) fails with "the
  request's scope ended". Work that outlives the request goes in a job (`docs/JOBS.md`): it keeps the
  request's tenant and user, runs with them, and survives a restart. For a short task that may be lost,
  clone the scope:

  ```rust
  let scope = db.scope().clone();
  tokio::spawn(async move {
      let tx = scope.begin(&state.db).await?;
      send_digest(&tx).await?;
      tx.commit().await
  });
  ```

## Outside a request: `Scope::begin`

`scope.begin(&state.db)` opens a sea-orm transaction with the scope set. Dropping it without
`commit` rolls it back, as with `db.begin()`.

```rust
// a worker
let tx = Scope::unscoped("worker: claim jobs").begin(&state.db).await?;
let jobs = claim_pending_jobs(&tx).await?;
tx.commit().await?;
for job in jobs {
    let tx = Scope::new().tenant(job.account_id).begin(&state.db).await?;
    run(&job, &tx).await?;
    tx.commit().await?;
}
```

- **A worker or a CLI command** opens one transaction per tenant, as above.
- **A webhook** has no session, so its scope is empty: the handler finds the account with
  `Scope::unscoped`, then goes on with that account's scope.
- **On a transaction,** `scope.begin(&tx)` opens a savepoint where this scope replaces the outer
  one. A rollback of the savepoint brings the outer scope back; a commit keeps the inner one until
  the outer transaction ends, as Postgres does with `SET LOCAL`.

## Crossing tenants: `Scope::unscoped`

```rust
let tx = Scope::unscoped("admin: accounts report").begin(&state.db).await?;
```

- The reason is a `&'static str`. It goes to the log (`debug`, target `rwfw::scope`) each time a
  transaction opens with it, and a grep finds every use.
- On Postgres the transaction acts as the role of `Scope::unscoped`, which the policy
  `rwfw_unscoped` of each protected table lets see every row. `current_user` shows it.
- That role is the migrations' login with `_unscoped` (`rwfw_unscoped` in development), made by
  the first `rwfw_protect`. Two apps on one server, each with its own login, do not share it.
- The app's role may switch to it without inheriting its rows (`WITH INHERIT FALSE`), so its own
  queries meet the tenant's policy alone. The boot refuses a role that inherits it.
- A login that cannot make roles needs an admin once; `rwfw_protect` stops with the SQL:
  `CREATE ROLE <login>_unscoped NOLOGIN NOINHERIT; GRANT <login>_unscoped TO <login> WITH ADMIN
  OPTION;`.
- Before any table is protected there is no such role, and the transaction acts as the app's role.

## What the boot refuses

On Postgres, once the database has a table with row-level security or a policy, `build` stops
with a message when the policies would not apply to the app:

- the app's role is a superuser or has `BYPASSRLS`;
- the app's role inherits the role of `Scope::unscoped`;
- the app's role owns a table with row-level security, or has the rights of its owner: the owner
  passes the policies;
- a table has policies, but row-level security is off;
- a view reads a table with row-level security and runs as its owner: `ALTER VIEW v SET
  (security_invoker = on)` (Postgres 15 or later).

An app without protected tables starts as before, even as a superuser.

## A refused write is a 404

A write the policies refuse ("new row violates row-level security policy") becomes
`AppError::NotFound`, so `?` answers 404. The log gets a `warn` with the table and which parts of
the scope were set, not their values. An `UPDATE` or `DELETE` of a row the scope does not see
changes 0 rows, as with an id that does not exist.

## Tests

The harness builds the app as in production: the template database is migrated as the login,
the role gets its grants, and the app acts as the role, with the boot's checks. A test that sends
requests goes through the session, the resolver and the request's transaction.

`assert_tenant_tables_protected` keeps a new table from forgetting its policy:

```rust
use rwfw_core::testing::{TestApp, assert_tenant_tables_protected};

#[rwfw_macros::test]
async fn every_vault_table_is_protected(app: TestApp) {
    assert_tenant_tables_protected(
        app.db(),
        &["vault_id"],
        &[("vault_members", "the resolver reads it before a tenant is known")],
    )
    .await;
}
```

It fails, one line per finding:

- for each table with one of the columns and no row-level security, or no policy;
- for each materialized view that reads a protected table: row-level security does not apply to
  what it holds.

Each exception names the table and says why; an empty reason fails. On SQLite it does nothing.

## SQLite

SQLite has no row-level security, so on SQLite:

- there are no functions and no policies, and the tables show every row;
- the resolver runs and refuses as on Postgres;
- `ScopedDb` opens no transaction per request. SQLite's pool has one connection, and holding it
  for the request would stop the other requests and RWFW's own code that uses `state.db`. Each
  statement commits on its own, and `db.begin()` opens a real transaction;
- `Scope::begin` is a plain `begin`.

Only Postgres keeps the tenants apart in the database.

## What it does not cover

- **A unique constraint spans tenants.** `UNIQUE (email)` on a protected table refuses an email
  another tenant has, and the error says so. Make it `UNIQUE (vault_id, email)` when the value is
  per tenant.
- **Materialized views** hold every tenant's rows; the assert finds them.
- **Code that runs SQL of its own choosing** ([What it protects against](#what-it-protects-against)).
