# SQL

Most of an RWFW app reads and writes through SeaORM entities. For the SQL the ORM does not say
well (a report, a `CASE`, a `jsonb` operator, a lock), `sql!` writes the SQL as it is and sends
the values apart from it, as bind parameters:

```rust
use rwfw_core::sql;

let rows = sql!(
    "SELECT id, kind, created_at FROM audit_events \
     WHERE account_id = {account.id} AND kind = {kind} \
     ORDER BY created_at DESC LIMIT {limit}"
)
.all(&state.db)
.await?;
```

`{account.id}`, `{kind}` and `{limit}` are variables of the code around it. Each one goes to the
database as a parameter, `$1`, `$2`, `$3` on Postgres and `?` on SQLite, never as text in the
query, so a value can hold any quote or `--` and stays a value. The same `sql!` runs on both
databases: the placeholders are numbered when it runs.

`sql!` is in `rwfw_core::prelude` too. `use rwfw_core::sql;` brings the macro and the module
`rwfw_core::sql` with [`Sql`](#nested-sql), the type it builds.

## What goes in the braces

| In the string | What it does |
|---|---|
| `{name}`, `{user.id}`, `{pair.0}` | A value, as a parameter. A variable or its fields, nothing else. |
| `{part}`, where `part` is a `Sql` | Another `sql!`, with its text and its parameters, in place. |
| `{name:raw}` | A `&'static str` put in the text: a table, a column, `ASC`/`DESC`. |
| `{ids:list}` | A list, as one parameter per item: `IN ({ids:list})`. |
| `{{` and `}}` | A literal `{` and `}`, as in `format!`. |

A value is anything SeaORM binds: `String`, `&str`, the integers, `f64`, `bool`, `Uuid`, the
`chrono` types, `Decimal`, `serde_json::Value`, `Vec<u8>`. A reference works as the value it
points to. `Option<T>` is the value or `NULL`. On Postgres a `Vec<T>` is an array.

A call or an expression does not go in the braces; compute it in a `let` first:

```rust
let email = input.email.trim().to_lowercase();
sql!("SELECT id FROM auth_users WHERE email = {email}")
```

The string is read when the code compiles, and these fail there, pointing at it:

- `{}`: a value needs a name;
- `{user.name()}`, `{a + 1}`: not a name or a field path;
- `{x:foo}`: the options are `raw` and `list`;
- an unclosed `{` or a lone `}`: write `{{` or `}}` for a brace;
- `$1` in the text: capture the value with `{name}`.

Casts and dollar quotes stay as they are: `{data}::jsonb`, `$$text$$`.

## Text that is not a value: `:raw`

A table name, a column to sort by or a direction cannot be a parameter. `{x:raw}` puts `x` in the
text, and takes only a `&'static str`: text written in the code, never text that came in with a
request. A `String` there does not compile.

```rust
const TABLE: &str = "audit_events";

let column: &'static str = match params.sort.as_str() {
    "kind" => "kind",
    _ => "created_at",
};
let direction = if params.descending { "DESC" } else { "ASC" };

sql!("SELECT * FROM {TABLE:raw} ORDER BY {column:raw} {direction:raw}")
```

The `match` is the list of what the request may choose. Anything else falls to the default; it
never reaches the SQL.

## Nested SQL

`sql!` builds a `rwfw_core::sql::Sql`. A `Sql` in the braces of another goes in with its
parameters, numbered in order. That is how a query takes its optional conditions:

```rust
use rwfw_core::sql::{Sql, sql};

let mut conditions = vec![sql!("account_id = {account_id}")];
if let Some(kind) = &filters.kind {
    conditions.push(sql!("kind = {kind}"));
}
if let Some(since) = filters.since {
    conditions.push(sql!("created_at >= {since}"));
}
let conditions = Sql::join(conditions, " AND ");

let mut query = sql!("SELECT id, kind FROM audit_events WHERE {conditions}");
if filters.newest_first {
    query.push(sql!(" ORDER BY created_at DESC"));
}
let rows = query.all(&state.db).await?;
```

- `Sql::join(parts, separator)` puts the separator, a `&'static str`, between the parts. No part
  gives an empty `Sql`.
- `query.push(other)` adds `other` at the end.
- `Sql::new()` is empty, to push onto; `is_empty()` says whether anything was.

A function can return a `Sql`, a fragment that several queries share:

```rust
fn situation(alias: &'static str) -> Sql {
    sql!("CASE WHEN {alias:raw}.paid_at IS NOT NULL THEN 'paid' ELSE 'open' END")
}

let situation = situation("t");
sql!("SELECT t.id, {situation} AS situation FROM titles t WHERE t.account_id = {account_id}")
```

## Lists: `:list`

`{ids:list}` takes a slice, a `Vec`, an array, a `HashSet` or a `BTreeSet`, and sends one
parameter per item, on both databases:

```rust
let ids: Vec<Uuid> = selected_ids();
sql!("SELECT id, name FROM products WHERE id IN ({ids:list})")
```

- An empty list in `IN (..)` becomes `IN (NULL)`, which matches no row: the query runs and finds
  nothing.
- An empty list in `NOT IN (..)` would leave every row in; that one fails when it runs, with
  "sql!: the list after NOT IN is empty, so every row would be left out; check for an empty list
  before the query".

On Postgres a `Vec` captured as a plain value is an array, for `= ANY(..)`:

```rust
sql!("SELECT id FROM products WHERE id = ANY({ids})")
```

SQLite has no arrays; `{ids:list}` works on both.

## Times

On Postgres a `DateTime<Utc>` goes as a `timestamptz`. SQLite keeps times as text, compared as
text, so the format matters there: the framework writes `2026-12-09T12:00:00.000+00:00`
(milliseconds, `+00:00`), as `rwfw_core::sql::now_iso()` gives. `Sql::time(at)` and `Sql::now()`
send a time in that form on SQLite and as a `timestamptz` on Postgres:

```rust
let now = Sql::now();
sql!("DELETE FROM auth_sessions WHERE expires_at < {now}")

let until = Sql::time(clock::now() + Duration::hours(1));
sql!("UPDATE invites SET expires_at = {until} WHERE id = {id}")
```

`Sql::now()` reads `rwfw_core::clock::now()`, which a test moves with `app.travel(..)`. A column
that is `TEXT` on Postgres too takes `now_iso()`, a `String`.

## Running it and reading the rows

Each runs on a `DatabaseConnection` or a transaction, anything that is a `ConnectionTrait`:

| Method | Gives |
|---|---|
| `.execute(&db)` | `u64`, the rows changed |
| `.all(&db)` | `Vec<QueryResult>` |
| `.optional(&db)` | `Option<QueryResult>`, the first row |
| `.one(&db)` | `QueryResult`; no row is an error |
| `.all_as::<T>(&db)`, `.optional_as`, `.one_as` | the same, as a `T: FromQueryResult` |

```rust
#[derive(FromQueryResult)]
struct Balance {
    account_id: Uuid,
    total: Decimal,
}

let balances: Vec<Balance> = sql!(
    "SELECT account_id, SUM(amount) AS total FROM entries \
     WHERE booked_on >= {from} GROUP BY account_id"
)
.all_as(&state.db)
.await?;

let row = sql!("SELECT COUNT(*) AS n FROM entries WHERE account_id = {id}")
    .one(&state.db)
    .await?;
let n: i64 = row.try_get("", "n")?;
```

The error is SeaORM's `DbErr`, and `?` turns it into `AppError` (a 500) in a handler. In a
transaction:

```rust
let txn = state.db.begin().await?;
sql!("UPDATE stock SET quantity = quantity - {quantity} WHERE product_id = {product_id}")
    .execute(&txn)
    .await?;
sql!("INSERT INTO stock_moves (product_id, quantity) VALUES ({product_id}, {quantity})")
    .execute(&txn)
    .await?;
txn.commit().await?;
```

`.statement(backend)` gives the SeaORM `Statement`, for an API that takes one; it fails as the
query would, on an empty `NOT IN` list.

The values never show: `{:?}` of a `Sql` prints `Sql("SELECT .. WHERE id = $1 (1 parameter)")`,
and the error of `.one` with no row says "sql! found no row for: SELECT .. WHERE id = $1
(1 parameter)". A value may be a token or a password hash.

## A time limit for statements

`database.statement_timeout_ms` sets Postgres's `statement_timeout` on the pools where the app's code
works, so a slow query is cancelled instead of holding a connection until the pool runs dry:

```yaml
database:
  statement_timeout_ms: 5000
```

- **Covered:** `state.db`, the requests' transactions (`ScopedDb`), the pool of the cache, the rate limits and
  the budgets, and the job's `ctx.db()`. The limit is a startup option of the connection, so it lasts the session.
- **Not covered:** migrations and the CLI commands (`rwfw_core::db::connect`), the bus's connections, the
  migration lock and the queue's own pools (claims, reaper, heartbeat). A long migration is never cut.
- **Absent,** there is no limit. `0` is refused at boot: omit the key for no limit. SQLite ignores the key and
  logs one warning at boot.
- **The answer.** A statement cancelled by it (SQLSTATE 57014) answers `503 Service Unavailable`, with the
  body `{"error": "The service is busy. Try again later."}`, and logs one `error!` line on the target `rwfw::db`
  that names `database.statement_timeout_ms`. Any other database error answers as before.
- **A heavy job** raises or lifts the limit for its own transaction, and the transaction's value beats the
  session's:

  ```rust
  sql!("SET LOCAL statement_timeout = 0").execute(ctx.db()).await?;
  ```

- **Keep it under the wait for a connection.** The pools give up waiting for a connection after 8 s
  (8000 ms). With a limit at or above that, the other requests fail waiting before the slow statement is cut, and
  the limit no longer protects them. The boot logs a warning for such a value.
- **JIT (observed, not confirmed).** In an app with `statement_timeout = 5000`, a slow query still took 14.6 s
  to be cancelled; with `jit = off` it was cancelled on time. The likely reason is that a JIT compilation is not
  interrupted. An app that sets a short limit may want `jit = off` too: `ALTER ROLE ... SET jit = off`, or
  `options=-c%20jit%3Doff` in the database URL.

## The guard test

`rwfw new app` writes `crates/app/tests/sql_guard.rs`:

```rust
#[test]
fn sql_takes_values_as_parameters() {
    rwfw_core::testing::assert_sql_is_bound(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
}
```

It reads the code (not strings or comments) of the `.rs` files in every `src/` folder of the app,
skipping `target`, `node_modules` and hidden folders, and fails with file and line where it finds:

- `escape_sql(`, an escaper of quotes, the framework's old one or a copy;
- a `format!` whose string has SQL (`SELECT `, `INSERT INTO`, `UPDATE `, `DELETE FROM`, ` WHERE `,
  ` VALUES`) and something put in it, `{}` or `{name}`. It catches SQL built into a variable and
  run later, too.

```text
crates/modules/billing/src/repository.rs:214: SQL built with format! and a value; use sql! (docs/SQL.md), or mark it with `// rwfw: raw sql: <reason>`
```

Some SQL takes no parameter: Postgres DDL (`CREATE DATABASE`, `COMMENT ON`) names things as text.
A comment right before the statement lets it through, up to the statement's `;`, and needs a
reason:

```rust
// rwfw: raw sql: DDL takes no parameter; the name is generated here and quoted.
db.execute_unprepared(&format!("CREATE DATABASE {}", quote(&name))).await?;
```

An app made before 0.1.0-alpha.17 creates the file by hand, as above. It needs `rwfw-core` with
the `testing` feature in the dev-dependencies, as the other tests do (`rwfw docs testing`).

## Before and after

What apps on RWFW wrote before `sql!`, and the same with it.

### A `stmt()` of the app's own

```rust
// Before: the $N counted by hand, the values in a vec in the same order.
fn stmt(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}
let row = db
    .query_one(stmt(
        "SELECT * FROM devices WHERE tenant_id = $1 AND serial = $2",
        vec![tenant_id.into(), serial.into()],
    ))
    .await?;

// After: each value where it goes.
let row = sql!("SELECT * FROM devices WHERE tenant_id = {tenant_id} AND serial = {serial}")
    .optional(&db)
    .await?;
```

### A `placeholder` copied from the framework

```rust
// Before
let sql = format!(
    "UPDATE mailboxes SET quota = {} WHERE id = {}",
    placeholder(backend, 1),
    placeholder(backend, 2),
);
db.execute(Statement::from_sql_and_values(backend, sql, [quota.into(), id.into()])).await?;

// After: the numbering is the macro's, on both databases.
sql!("UPDATE mailboxes SET quota = {quota} WHERE id = {id}").execute(&db).await?;
```

### An optional `WHERE` with `$N` counted by hand

```rust
// Before
let mut sql = String::from("SELECT * FROM audit_log WHERE account_id = $1");
let mut values: Vec<Value> = vec![account_id.into()];
if let Some(user) = filter.user {
    values.push(user.into());
    sql.push_str(&format!(" AND user_id = ${}", values.len()));
}
if let Some(from) = filter.from {
    values.push(from.into());
    sql.push_str(&format!(" AND at >= ${}", values.len()));
}

// After
let mut query = sql!("SELECT * FROM audit_log WHERE account_id = {account_id}");
if let Some(user) = filter.user {
    query.push(sql!(" AND user_id = {user}"));
}
if let Some(from) = filter.from {
    query.push(sql!(" AND at >= {from}"));
}
```

### An `IN` built in a loop

```rust
// Before
let marks: Vec<String> = (1..=keys.len()).map(|n| format!("${n}")).collect();
let sql = format!("DELETE FROM cache WHERE key IN ({})", marks.join(", "));
let values: Vec<Value> = keys.iter().map(|key| key.clone().into()).collect();

// After; an empty list deletes nothing.
sql!("DELETE FROM cache WHERE key IN ({keys:list})").execute(&db).await?;
```

### A list sent as JSON

```rust
// Before: the list as JSON text, unpacked by the database.
let ids = serde_json::to_string(&ids)?;
stmt("SELECT * FROM jobs WHERE id IN (SELECT value::uuid FROM jsonb_array_elements_text($1::jsonb))", vec![ids.into()])

// After
sql!("SELECT * FROM jobs WHERE id IN ({ids:list})")
// or, on Postgres only, as an array:
sql!("SELECT * FROM jobs WHERE id = ANY({ids})")
```

### `escape_sql` and literals

```rust
// Before: the value in the text, with its quotes doubled.
let sql = format!(
    "SELECT * FROM releases WHERE channel = '{}' AND app_id = {}",
    escape_sql(&channel),
    uuid_literal(backend, app_id),
);
db.query_all(Statement::from_string(backend, sql)).await?;

// After: the channel from the URL is a parameter, and so is the id.
sql!("SELECT * FROM releases WHERE channel = {channel} AND app_id = {app_id}")
    .all(&db)
    .await?;
```

A `Uuid` goes as a parameter on both databases, so `uuid_literal` is not needed: SQLite gets
the 16 bytes SeaORM writes there.

### A fragment for each database

```rust
// Before
let now = match backend {
    DbBackend::Postgres => "NOW()",
    _ => "datetime('now')",
};
let sql = format!("UPDATE pairings SET confirmed_at = {now} WHERE code = {}", placeholder(backend, 1));

// After: the time from the app's clock, in each database's form.
let now = Sql::now();
sql!("UPDATE pairings SET confirmed_at = {now} WHERE code = {code}")

// Or, for SQL that does differ, a &'static str from a match:
let now: &'static str = match db.get_database_backend() {
    DbBackend::Postgres => "NOW()",
    _ => "datetime('now')",
};
sql!("UPDATE pairings SET confirmed_at = {now:raw} WHERE code = {code}")
```

### A table from a list

```rust
// Before
let sql = format!("SELECT COUNT(*) AS n FROM {table} WHERE created_at < $1");

// After: the list is a match, and what is not in it never reaches the SQL.
let table: &'static str = match kind {
    Kind::Requests => "audit_requests",
    Kind::Logins => "audit_logins",
};
sql!("SELECT COUNT(*) AS n FROM {table:raw} WHERE created_at < {before}")
```
