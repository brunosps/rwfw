# API tokens

A program calls the app with `Authorization: Bearer cs_..`: an AI agent (MCP), an SDK, an integration.
`rwfw_core::api_tokens` creates, checks, rotates and revokes these tokens. They are not the links mod-auth
mails ([AUTH.md](AUTH.md)).

## What a token is

A token is a program, never a person.

- It has **one resource and one role** on it. A leaked token reaches that resource and no other.
- A **personal** token belongs to an account and stops once the account loses that role. A token **of the
  resource** belongs to nobody, and keeps who made it.
- It is never a `CurrentUser`: it opens no session, takes no role from whoever made it, does not get the
  global `admin`, and administers nothing.
- It does what its role allows **and** the app frees, action by action. By default the app frees nothing.
- Its value shows once. The database keeps the SHA-256 and the start a page shows (`cs_k3f7`).
- It is read from the header only, never from the URL or the body.

## Turning it on

```yaml
api_tokens:
  enabled: true       # default false
  prefix: cs          # required once on: 2 to 12 of [a-z0-9]
  ttl_days: 90        # default 90: how long a token lasts when nobody says
  max_ttl_days: 365   # default 365, 1 to 3650
  per_token: 120      # default 120: calls of one token in a minute. 0 counts none
```

There is no token without an end. `ttl_days` is 1 to `max_ttl_days`, and `per_token` 0 to 1,000,000. A key
the section does not have stops the boot.

Then:

1. Run `migrate` (core `202612260001`, the table `rwfw_api_tokens`).
2. Say what a token may do: `Policy::token_passes`, or a `Kind` in an app without `Policy`.
3. Mark the routes with `.tokens()`.

With `enabled`, the boot refuses to start without `prefix`, without the tables `rwfw_api_tokens`,
`auth_users` and `auth_sessions` (the accounts of mod-auth), or with no type that takes a token. Off, a
`Bearer` is nobody's and `.tokens()` does nothing.

## What a token may do

With authorization by resource ([AUTH.md](AUTH.md#authorization-by-resource)), the type says it:

```rust
impl Policy for Project {
    // .. Root, Role, Action, VIEW and allows, as before

    fn token_passes(action: ProjectAction) -> bool {
        matches!(action, ProjectAction::View | ProjectAction::Comment | ProjectAction::Publish)
    }

    fn token_roles(creator: ProjectRole) -> &'static [ProjectRole] {
        match creator {
            ProjectRole::Manager => &[ProjectRole::Author],
            _ => &[],
        }
    }
}
```

- An action passes when the role of the token allows it (`allows`) and `token_passes` frees it. Then `refine`
  runs, with the token in `who`.
- A type that frees an action has to free `VIEW`: the boot refuses otherwise.
- A child type has its own `token_passes`, and reads the role on the root.
- **Leave out what gives access to others:** invitations, roles, passwords, emails and the management of the
  tokens themselves. `authz.grant`, `revoke`, `forget` and `changed` refuse a token whatever you free.
- **Nobody gives a token more than they have.** For a token of the resource, all that its role allows, on
  every type under the resource, a role of the creator must allow too. The global `admin` lends nothing.
  `token_roles` is the declared exception. Only a type without a `PARENT` may declare it.
- A personal token takes a role its owner has on the resource now: their own, a group's or an inherited one.
- A token is of a type without a `PARENT`. It holds on that resource and its children.

## The routes

A token counts only on the routes marked with `.tokens()`. The handler is the usual one.

```rust
use rwfw_core::api_tokens::Tokens;

Router::new()
    .route("/api/projects/{id}/versions", post(publish))
    .tokens()

async fn publish(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<(), AppError> {
    let project = authz.find::<Project>(&db, id, ProjectAction::Publish).await?;
    let actor = authz.actor(&db, &project, ProjectAction::Publish).await?; // Actor::Token(..)
    // ..
    Ok(())
}
```

- `.tokens()` covers the routes added before it. Whoever is signed in still enters the same route with the
  cookie and the CSRF check.
- **`token: ApiToken`** in a handler answers 401 to whoever sent no token, signed in or not.
  `Option<ApiToken>` is for a route both use. It has `id`, `name`, `owner`, `created_by`, `expires_at`,
  `kind`, `resource`, `role`, `role_name`, `tenant`, `scope` and `actor`.
- **Every answer to a token must have checked a resource** (`find`, `require`, `can`, `filter`, `can_many`,
  `#[input(authorize = can_on(..))]`), or said why not with `token.skip("reason")`. A success that did
  neither becomes a 500, in production too. `authz.skip` does not do it for a token. Asking for `ApiToken` is
  not a check.
- The answers to a token go out with `Cache-Control: private, no-store` and no `Set-Cookie`.
- `.guests()` and `.tokens()` add up, in any order: `.guests().tokens()`.
- `#[input(authorize = can_on(..))]` and `anyone` take a token; with `anyone`, which checks no resource, the
  handler says why with `token.skip`. `authenticated` and `can("x")` ask for a person, and answer 403.
- A direct upload works: its ticket belongs to the token.
- `limits::layer(name, By::User)` counts a token by its id, when it comes before `.tokens()` in the chain:
  `.route_layer(limits::layer("api.write", By::User)).tokens()`. After it, it runs before the token is read and
  counts by the address, with a warning in the log.
- `.tokens()` is not for a router of `RwfwApp::host`: it answers 500.
- A route without `.tokens()` sees nobody, and the log says once per route that a token came there.

## The answers

| Status | When |
|---|---|
| 401 `invalid_token`, with `WWW-Authenticate: Bearer` | the token is wrong, expired, revoked, replaced, or of an owner who no longer serves |
| 403 `insufficient_scope` | the role sees the resource and may not do this, the type does not free it, or the route wants a person |
| 404 | the role does not see the resource: another resource, another tenant, one that does not exist |
| 429, with `Retry-After` | more than `per_token` calls in a minute. A token that stopped counts too |

The 401 is the same for every reason. The log (`rwfw::api_tokens`) and the app's page say which.

The door is the outermost layer of the app. A `Bearer` with the exact form of the app's tokens (the prefix,
`_` and 52 of `[a-z0-9]`) loses its `Cookie` and its `Authorization` there: nothing inside finds a session or
a guest, no layer of the app prints the value, and there is no CSRF check, since no cookie counts. A wrong
token does not fall back to the session.

A `Bearer` of another form passes as it came, with the cookie and the CSRF check: a credential the app checks
itself keeps working. Its answers are the ones of a program, though: with `api_tokens` on, a request with any
`Bearer` gets JSON for a validation, the CSRF refusal and an error page, also where a form would get a page. A token cut short is of another form, so a form post with it outside `/api` gets the
CSRF 403. With any `Bearer`, a route that would send to the login answers a 401 in JSON. Two `Authorization`
headers are a 400.

A guard of the app's own that sends to the login uses `rwfw_core::auth::sign_in_redirect()`, so that a program
gets the 401.

## The page that manages them

Only a person with a live session creates, rotates, revokes and keeps. A `CurrentUser` the code built has no
session and is refused (403 `session_required`). No new sign-in is asked and no mail goes out: to ask for the
password or the code first, put `Confirmed` in the handler
([SECOND_FACTOR.md](SECOND_FACTOR.md#the-confirmation-before-a-sensitive-action)).

A token does not go through two-step sign-in. Whoever turns it on keeps the personal ones they had, and the
support's release stops them.

```rust
// The tokens of a project, for whoever may do the action given.
let keys = authz.tokens(&db, &project, ProjectAction::ManageKeys).await?;
keys.roles();                 // the roles this person may give, for the select
keys.list().await?;           // the project's, and everyone's personal ones: Vec<TokenInfo>

// The person's own tokens on a resource, with a role they have there. 404 without one.
let mine = authz.my_tokens(&db, &project).await?;
```

The action passes through `refine`, as any other. Leave it out of what an archived resource refuses, or
nobody can revoke a token there.

### Create

The page that shows the value must not stay in the browser. Put the route behind
`rwfw_core::view::sensitive` ([FRONTEND.md](FRONTEND.md)), render the value in the answer of the POST, and
never keep it in a flash, a session or a log.

```rust
use rwfw_core::api_tokens::{NewToken, TokenError};
use rwfw_core::authz::Named;

#[derive(serde::Deserialize)]
struct NewKeyForm {
    name: String,
    role: String,
    days: u32,
}

async fn create(
    authz: Authz,
    db: ScopedDb,
    view: View,
    Path(id): Path<Uuid>,
    Form(form): Form<NewKeyForm>,
) -> Result<Response, AppError> {
    let project = authz.find::<Project>(&db, id, ProjectAction::View).await?;
    let keys = authz.tokens(&db, &project, ProjectAction::ManageKeys).await?;
    let role = ProjectRole::from_name(&form.role).ok_or(TokenError::RoleNotAllowed)?;
    let new = keys.create(NewToken::new(form.name, role).days(form.days)).await?;
    Ok(view.render(
        "projects/key_created",
        serde_json::json!({ "value": new.secret.reveal(), "expires_at": new.expires_at }),
    ))
}

// in the module's router
.route("/projects/{id}/keys", post(create).layer(middleware::from_fn(rwfw_core::view::sensitive)))
```

Turbo does not render a 200 that answers a form, so the form carries `data-turbo="false"`. `mine.create(..)`
is the same call for a personal token. `Secret` has no `Serialize` and hides in `Debug`: `reveal()` is the only
way out.

`create` and `rotate` return `TokenError`. With `?` in a handler it answers by itself: the first group goes to
the form's field.

| `TokenError::code()` | Answer |
|---|---|
| `name_taken`, `name_invalid` | field `name`: 1 to 100 characters, unique among the tokens of the same owner on the resource that were not revoked, an expired one included. The case does not count (on SQLite, only in letters without an accent) |
| `role_not_allowed` | field `role` |
| `days_out_of_range` | field `days` |
| `overlap_out_of_range` | field `overlap` |
| `too_many_tokens`, `already_rotated`, `ended` | 409 |
| `not_yours`, `session_required` | 403 |
| `not_found` | 404 |
| `session_ended` | 401 |

`text()` gives the sentence in the request's language (`rwfw.api_tokens.*`). `field()` gives the field.

**Limits.** An account has 20 live personal tokens on a resource, a resource 50 live tokens in all, and a
person creates or rotates 20 an hour (`rwfw.api_tokens.issued`, [LIMITS.md](LIMITS.md)).

### List

`TokenInfo` has `id`, `name`, `tenant`, `kind`, `resource_id`, `role`, `personal`, `owner`, `created_by`,
`seen_by` (who saw the value it has now), `hint`, `created_at`, `expires_at`, `last_used_at` (to within five
minutes), `overlap_until`, `revoked_at`, `revoked_by`, `revoked_reason`, `state` and `why`. It never has the
value. It serializes, so it goes to a template as it is.

`state` is `live`, `expiring` (7 days or less), `review`, `stopped`, `expired` or `revoked`. A `stopped` token
says `why`: `role`, `credentials`, `account`, or `undeclared` when the code no longer has its type or its role.

### Rotate, revoke and keep

```rust
use rwfw_core::api_tokens::Rotate;

// `seen` is the `hint` the page showed, sent back in a hidden field.
let how = Rotate::seen(form.seen);
let new = keys.rotate(token_id, how).await?;              // the old value ends now
keys.rotate(token_id, Rotate::seen(seen).overlap(2)).await?; // it serves 2 more hours, up to 24
keys.rotate(token_id, Rotate::seen(seen).leaked()).await?;   // every earlier value ends now
keys.revoke(token_id).await?;   // for good. false if it was revoked before
keys.keep(token_id).await?;     // a token of the resource in review stays
```

- A rotation keeps the id, the name, the role and the resource. The validity starts again with the same
  length, up to the `max_ttl_days` of now. The new value shows once: the same care as in "Create".
- `seen` makes a second click fail (`already_rotated`), so it does not end the value just copied.
- The old value never serves past its own end. One that no longer served, after a change of password, does not
  get extra hours. Rotating again within the hours ends the oldest at once.
- Only the owner rotates a personal token, because the value shows. Whoever manages the resource may revoke it.
- Every call goes with the resource: an id of another resource is a 404. There is no revocation by id alone.

### The tokens of a person

The page of the account lists what the person owns, created or saw the value of, on every resource.

```rust
let mine = rwfw_core::api_tokens::mine(&state, &db, &user)?;
mine.list().await?;
mine.revoke(token_id).await?; // a personal one. One of a resource is for whoever manages it
```

## When a token stops

| What happens | Personal | Of the resource |
|---|---|---|
| It expired or was revoked | ended | ended |
| The resource was deleted | ended | ended |
| The person loses that role | stops | goes on |
| Password reset by link, change of email, account deleted | stops | goes on, in review |
| The account of the person is blocked | stops, and does not serve again by itself with the end of the block | goes on, in review |

- **Stopped is not revoked.** It serves again when the owner has the role back, or rotates it after a change of
  credentials, while it has not expired.
- With `auth.email_confirmation: required`, an owner who has to confirm the email has no token.
- An expired or revoked token does not come back: create another.
- The row is never deleted, so the app's own rows may point to it. Only the hashes go.

## Review

A token of the resource is **in review** when a value that still serves was seen by someone who changed the
password or the email since, or whose account is gone. It keeps working. The mark leaves once whoever manages
it rotates it and the old value ends, or calls `keys.keep(id)`. Someone who only left the project marks
nothing: the list shows who created the token and who saw its value.

Only the app knows who manages a resource, so the app sends the notice:

```rust
use rwfw_core::api_tokens::ApiTokensNeedReview;
use rwfw_core::events::EventContext;
use rwfw_core::listener;

#[listener(name = "projects.review_tokens")]
async fn review_tokens(event: &ApiTokensNeedReview, ctx: &EventContext<'_>) -> Result<(), AppError> {
    for token in event.tokens.iter().filter(|token| token.kind == Project::KIND) {
        let project: Uuid = token.target().resource()?;
        // notify the managers of `project`, for instance with `ctx.state().notify.send_in(ctx.db(), ..)`
    }
    Ok(())
}
```

`event.user` is who saw the values. The event comes from a job (`rwfw.api_tokens_review`), once for each
tenant and in its scope, after the change committed: it needs a worker. Without a listener no job is enqueued,
the boot says so in the log, and only the list shows the mark.

mod-auth calls `api_tokens::notify_review(&state, &db, user_id)` in every page that changes credentials. The
support commands (`auth confirm-email`, and `--update-password` of the admin) tell nobody: only the list shows
the mark. An app with
its own end of account calls it in the same transaction.

## Writing with a token

A request with a token that writes reads the token again right before the commit: the value, the end, the
revocation, the rotation, the password and the role. If it stopped, everything rolls back and the answer is
401.

- **Postgres:** every commit of the request's `ScopedDb` does it, and so does `token.run`. The token and the
  owner's account are locked until the commit ends. The lock never waits for the body of the request.
- **SQLite:** nothing rolls back the statements. `#[input]` reads the token again after the body.
- A handler that reads the body itself, or writes where nothing rolls back (a file, another service, a
  transaction it opened on `state.db`), calls `token.fresh(&db)` first:

  ```rust
  token.fresh(&db).await?; // 401 once the token stopped
  ```

- A `GET` commits without reading again. Do not write in a `GET`.

## The tenant

A token has the tenant of its resource ([TENANCY.md](TENANCY.md)), and its requests run with that tenant and no
user.

- With `from_path`, `from_header` and `member::<R>()`, the framework compares the tenant of the request with the
  token's and does not call the app's check. Another tenant is a 404.
- A resolver of the app's own runs, and may read `auth.token()`. The framework then puts the token's tenant and
  takes the user out. An `unscoped` scope is a 500.
- A route without the tenant in its path, such as `/mcp`, gets the token's.
- In an app with tenants, a resource without one takes no token (500): implement `Resource::tenant`. Where the
  app's resolver does not say whether it gives a tenant, `NewToken::no_tenant()` creates without one.

## An MCP server

The token says which organization and which project: never take them from an argument of a tool.

`token.run` reads the token again, opens the database in its tenant and gives the checks of the token. `Ok`
commits and `Err` rolls back (on SQLite each statement commits on its own). It reads the token again before the
commit. It works in a task of its own too, does not run the app's scope resolver and does not count a call.
It opens a transaction apart from the request's: a handler that already used its own `ScopedDb` calls
`db.commit()` before `run`, or gets a 500 on Postgres.

`per_token` counts every request, the `initialize` of the protocol included. To count only the tools, and to
answer "wait" inside MCP, set `per_token: 0` and declare a limit of the app's, keyed by the id of the token
([LIMITS.md](LIMITS.md)):

```yaml
api_tokens:
  enabled: true
  prefix: cs
  per_token: 0
```

```rust
use std::time::Duration;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use rwfw_core::api_tokens::{ApiToken, Tokens};
use serde_json::{Value, json};

// where the app is built
RwfwApp::new(config).limits(|limits| {
    limits.rate("mcp.tool.token", 60, Duration::from_secs(60));
})

// in the module
Router::new().route("/api/mcp", post(mcp)).tokens()

fn answer(call: &Value, text: String, failed: bool) -> Json<Value> {
    Json(json!({
        "jsonrpc": "2.0",
        "id": call["id"],
        "result": { "content": [{ "type": "text", "text": text }], "isError": failed },
    }))
}

async fn mcp(
    token: ApiToken,
    State(state): State<AppState>,
    Json(call): Json<Value>,
) -> Result<Json<Value>, AppError> {
    if call["method"] != "tools/call" {
        token.skip("initialize and tools/list reach no resource");
        return Ok(protocol(&call)); // the app's answers to the rest of MCP
    }
    let key = token.id().to_string();
    if let Err(limited) = state.limits.rate("mcp.tool.token").hit(&key).await {
        token.skip("over the limit, nothing was read");
        let wait = limited.retry_after().map_or(60, |wait| wait.as_secs().max(1));
        return Ok(answer(&call, format!("Too many calls. Wait {wait} s."), true));
    }
    let text = match call["params"]["name"].as_str() {
        Some("project_name") => {
            token
                .run(async |run| {
                    let project = run
                        .authz()
                        .find::<Project>(run.db(), token.resource()?, ProjectAction::View)
                        .await?;
                    Ok(project.name)
                })
                .await?
        }
        Some("publish") => {
            token
                .run(async |run| {
                    let project = run
                        .authz()
                        .find::<Project>(run.db(), token.resource()?, ProjectAction::Publish)
                        .await?;
                    let (project, by) = (project.id, token.id());
                    sql!("INSERT INTO versions (project_id, token_id) VALUES ({project}, {by})")
                        .execute(run.db())
                        .await?;
                    Ok("Published.".to_string())
                })
                .await?
        }
        _ => return Err(AppError::NotFound("Unknown tool".into())),
    };
    Ok(answer(&call, text, false))
}
```

A client sends the token as a fixed header. OAuth, which some clients require, is not part of this.

## An app without `Policy`

An app with rules of its own declares the type, its roles and one question:

```rust
use rwfw_core::api_tokens::{Kind, OwnerCheck};

RwfwApp::new(config).api_tokens(
    Kind::new("project", &["author", "reviewer"]).owner_holds(owner_holds),
)

async fn owner_holds(check: OwnerCheck<'_>) -> Result<bool, AppError> {
    let project: Uuid = check.resource()?;
    let (user, role) = (check.user, check.role);
    Ok(sql!("SELECT 1 AS holds FROM members WHERE project_id = {project} AND user_id = {user} AND role = {role}")
        .optional(check.db)
        .await?
        .is_some())
}
```

- `owner_holds` answers whether the owner still has the role. `check.db` is in the token's tenant, with the
  owner as the user. It runs when a personal token is created and rotated, in each call and before a commit.
  `false` stops the token. An error goes out as it is, so a client does not throw away a good token. A type
  without `owner_holds` takes no personal token.
- **The app checks first, in the same transaction, who may create and with which role.** The framework checks
  the session, that the role is one of the `Kind`, and the limits. On Postgres that check locks the resource's
  row (`SELECT .. WHERE id = {id} FOR KEY SHARE`), or a resource deleted meanwhile gets a live token.

```rust
use rwfw_core::api_tokens::{self, NewToken, Target};

let target = Target::new("project", project_id).tenant(org_id);
// a token of the resource
api_tokens::of_resource(&state, &db, &user, &target)?.create(NewToken::new("CI", "author")).await?;
// a personal one: `owner_holds` is asked too
api_tokens::of_person(&state, &db, &user, &target)?.create(NewToken::new("Laptop", "author")).await?;
```

Both give a `KindKeys`, with `create`, `list`, `rotate`, `revoke` and `keep`. Both refuse a type that has a
`Policy`: that one goes through `Authz`.

The handler applies the app's rule. `token_passes`, `token_roles` and the 500 of a route that checked nothing
do not exist here:

```rust
async fn read(token: ApiToken, Path(id): Path<Uuid>) -> Result<Json<String>, AppError> {
    if token.kind() != "project" || token.resource::<Uuid>()? != id {
        return Err(AppError::NotFound("Not found".into()));
    }
    Ok(Json(token.role_name().to_string()))
}
```

## Recording who acted

`authz.actor(..)` gives `Actor::Token`. So does `token.actor()`.

- `actor.token_id()` is the token. `actor.user_id()` is `None`: the owner did not act. Keep the token's id in
  your record.
- In a `Policy::refine`, `who.token()` is the token, and `who.user_id()` is the owner of a personal token, so
  "whoever wrote it does not approve it" holds through it. For a token of the resource it is `None`.
- Compare with a column by `who.is(column)`: it is never true of two empty values.
- `Principal::Token` is what `authz.principal()` gives.

## Reading the table

An app may read `rwfw_api_tokens` with SQL, joined by the id. Only rwfw writes it. These columns are a
contract:

`id`, `name`, `tenant_id`, `resource_kind`, `resource_id`, `role`, `user_id` (the owner, `NULL` for a token of
the resource), `created_by`, `created_at`, `expires_at`, `last_used_at`, `revoked_at`, `revoked_by`,
`revoked_reason`, `hint`, `secret_at`, `secret_by`, `secret_mark`, `previous_by`, `previous_mark` and
`previous_expires_at`.

`token_hash` and `previous_hash` are not part of it. `resource_id` is the canonical text of the id (a `Uuid`
without hyphens, in lower case), and `tenant_id` is empty without a tenant. The table has no row-level
security: filter by tenant and resource.

## Commands

```bash
rwfw api-tokens list                                    # the ones not revoked
rwfw api-tokens list --kind project --resource 7 --all  # the revoked ones too
rwfw api-tokens list --user ana@example.com --tenant acme
rwfw api-tokens revoke <id> --reason "leaked in a log"
```

For support. They run inside the app's binary (`__rwfw api-tokens:list` and `api-tokens:revoke`), which builds
the app to know its types, so `main.rs` uses `rwfw_core::process::run`. Both fail with `api_tokens` off.

- `list` shows each token's state and the start of its value, up to 200 of them. `--user` takes an email or an
  id and keeps that account's personal tokens.
- `revoke` takes the token's id. With `env: production` it needs `--force`.
- Nobody is told of what is done from the command line.

## Taking a person out

A token does not follow by itself what the app does to an account. In the transaction that takes the person
out:

```rust
// The whole app, by a block (docs/AUTH.md, "Blocking an account"): it does what the next three do, and more.
mod_auth::accounts::block(&state, &tx, user_id, Block::by(&operator.email, "left the company")).await?;

// The whole app, by a rule of the app's own: their sessions end, their personal tokens stop, the ones they saw go to review.
rwfw_core::auth::revoke_sessions(&tx, user_id, None).await?;
rwfw_core::auth::mark_credentials_changed(&tx, user_id).await?;
mod_auth::accounts::credentials_changed(&state, &tx, user_id).await?;

// One resource: end their personal tokens there for good, so a role given back does not revive them.
rwfw_core::api_tokens::revoke_for(&tx, &Target::of(&project), user_id, "left the team").await?;
```

Without `revoke_for`, a personal token stops when the role goes and serves again when it comes back. Call it
after what takes the role, in the same transaction, and after `mark_credentials_changed` when both run.

When a resource is deleted, revoke its tokens in the same transaction, or another resource that takes the id
would open to them. `authz.forget(&tx, &project)` does it for a type whose memberships are the framework's.
The others call `rwfw_core::api_tokens::forget(&tx, &Target::of(&project))`. Delete the row first and call it
after: the other way around, a token that is writing there and the deletion wait for each other, and Postgres
ends one of them. For the same reason, a request that creates, rotates or revokes a token and then writes a row
with a foreign key to the resource locks the resource's row first (`FOR KEY SHARE`).

A resource that moves to another tenant calls `forget` too, with the old target.

The demo has the whole page to copy, with an MCP server (`crates/modules/demo/src/keys.rs`).

## Secret scanning

The values the framework makes are the prefix, `_` and 52 characters of base32 (`a` to `z`, `2` to `7`). A
GitHub secret scanning custom pattern for the prefix `cs`:

```text
cs_[a-z2-7]{52}
```

Values copied from a table of the app's own may use other digits: then the pattern is `cs_[a-z0-9]{52}`.

## Testing

With the `testing` feature, and `api_tokens.enabled` and `api_tokens.prefix` in the test's config:

```rust
let token = app.token(&project, ProjectRole::Author).await;          // of the resource
let mine = app.my_token(ana.id, &project, ProjectRole::Author).await; // ana needs the role
app.post("/api/projects/1/versions").json(&body).bearer(&token).await.assert_ok();

// An app without Policy.
let target = Target::new("project", project_id);
let token = app.token_on(&target, "author").await;
let mine = app.my_token_on(ana.id, &target, "author").await;

// The filter and the check agree for a token too.
rwfw_core::authz::testing::assert_filter_matches_token::<Project>(&app, &token, ProjectAction::Publish).await;
```

- These helpers ask none of the rules of who creates a token.
- `.bearer(..)` sends neither the jar's cookies nor a CSRF token, as a program does not.
- The page that manages tokens needs a real session: `app.sign_in(..)`. A user the test builds is refused.

## What this does not do

- OAuth, for MCP or for any client.
- The live pages, `streams::Data` and `streams::Socket` refuse a token (403). A raw WebSocket of the app on a
  marked route becomes a 500.
- A job runs with nobody: pass the id of the token in its arguments.
- A stream of server-sent events of the app's own is not closed when its token is revoked.
- A signed link to a file, once given, does not end with the revocation. To a token, serve the file with
  `state.storage`'s `respond` ([STORAGE.md](STORAGE.md)).
- One token over several resources or a whole organization.
- A limit per token that differs from one to another, a record of each call, a mail before the end and a
  restriction by address.
